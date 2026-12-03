// ---------------------------------------------------------------------------
// toolTimelineStore — live glue between the backend execution-event stream and
// the per-message `toolTimeline` on the chat store. All assembly logic lives in
// the pure `lib/toolTimeline` module; this file only:
//   - subscribes to the execution-event stream,
//   - correlates each event to its backend-owned host message,
//   - sources the prose to flush from the streaming buffer,
//   - writes the updated timeline back onto the host chat message.
//
// Correlation rule: the host message is taken from the backend-provided
// `hostMessageId`. `requestId`/`toolCallId` are used only as lookup
// keys (e.g. to recover the host for a resolution event that carries only the
// toolCallId). The host is never inferred from last task/request UI state.
// ---------------------------------------------------------------------------

import type { UnlistenFn } from "@tauri-apps/api/event";
import { listenExecutionEvents, type ExecutionEvent } from "../ipc/executionStream";
import {
  routeAssistantRenderSegmentRollover,
} from "../lib/assistantRenderSegments";
import {
  reconcileProvisionalContent,
  uiModelActionSessionId,
  updateAssistantMessageForSession,
  type ChatHistoryStore,
  type ChatHistoryStoreHook,
} from "./chatHistoryStore";
import { allLiveChatHistoryStores, findLiveChatHistoryStore } from "./surfaceFocusStore";
import {
  subscribeReasoningStream,
  subscribeStreamPresentation,
  useStreamingMessageStore,
  type StreamPresentationEvent,
} from "./streamingMessageStore";
import { submitOrdered } from "../lib/timelineSequencer";
import {
  appendArtifactLink,
  applyDiffCardEvent,
  applyImageCardEvent,
  applyToolEvent,
  ensureTimeline,
  findToolCall,
  flushProgress,
  upsertOpenReasoning,
  eventSequence,
  normalizeDiffCardEvent,
  normalizeImageCardEvent,
  normalizeExecutionEvent,
  proseMatchesArtifact,
  pruneTimelineForRetention,
  removeProgressItemsById,
  type DiffCardEvent,
  type ImageCardEvent,
  type NormalizedToolEvent,
  type ToolTimelineHost,
  type ToolTimelineSource,
} from "../lib/toolTimeline";
import { findCodeModeStore } from "./codeModeStore";
import { planProjectionForSession, usePlanArtifactStore } from "./planArtifactStore";
import { useSessionRuntimeStore, type SessionRuntimeProjection } from "./sessionRuntimeStore";

let unlisten: UnlistenFn | null = null;
let unlistenReasoningStream: (() => void) | null = null;
let unlistenStreamPresentation: (() => void) | null = null;

// The reasoning row each host message is currently writing into. A tool call
// ends the round, so the pointer is dropped there and the next reasoning token
// opens a fresh row — which is what keeps one round's thinking from growing
// into the next one's.
const openReasoningRowByHost = new Map<string, string>();
// Phase rows are presentation-only until a real tool/turn boundary. Transport
// recovery must retract all of them, including reasoning rows already closed
// by a content token, without retracting any previously committed round.
const uncommittedPhaseRowsByHost = new Map<string, Set<string>>();
let reasoningRowOrdinal = 0;

function rememberPhaseRow(messageId: string, rowId: string): void {
  const ids = uncommittedPhaseRowsByHost.get(messageId) ?? new Set<string>();
  ids.add(rowId);
  uncommittedPhaseRowsByHost.set(messageId, ids);
}

// toolCallId -> hostMessageId, populated from events that carry the backend
// hostMessageId (started/permissionRequested/executed) so later resolution
// events that carry only the toolCallId can recover their host.
const hostByToolCall = new Map<string, string>();

function str(value: unknown): string | undefined {
  return typeof value === "string" && value.length > 0 ? value : undefined;
}

function runStatusFrom(event: ExecutionEvent): { requestId?: string; status?: string } | null {
  const eventType = str(event.eventType) ?? str(event.event_type) ?? str(event.type);
  if (eventType !== "runStatusChanged") return null;
  const payload = event.payload && typeof event.payload === "object" ? event.payload as Record<string, unknown> : event;
  return {
    requestId: str(event.requestId) ?? str(event.hostRequestId) ?? str(payload.requestId) ?? str(payload.hostRequestId),
    status: str(payload.status),
  };
}

function liveRunFor(
  state: ChatHistoryStore,
  hostMessageId?: string,
  requestId?: string,
  sessionId?: string,
) {
  if (sessionId) {
    const run = state.liveRuns[sessionId];
    return run && (
      (hostMessageId && run.assistantMessageId === hostMessageId) ||
      (requestId && run.requestId === requestId)
    ) ? run : undefined;
  }
  if (hostMessageId) {
    return Object.values(state.liveRuns).find((run) => run.assistantMessageId === hostMessageId);
  }
  const ownerSessionId = runtimeSessionForRequest(requestId);
  return ownerSessionId ? state.liveRuns[ownerSessionId] : undefined;
}

function runtimeSessionForRequest(requestId?: string): string | null {
  if (!requestId) return null;
  const runtime = useSessionRuntimeStore.getState();
  for (const [sessionId, projection] of Object.entries(runtime.bySession)) {
    if (projection.foregroundRequestId === requestId) return sessionId;
  }
  return null;
}

function runtimeForEvent(sessionId?: string, requestId?: string): SessionRuntimeProjection | undefined {
  const runtime = useSessionRuntimeStore.getState();
  if (sessionId) return runtime.bySession[sessionId];
  const ownerSessionId = runtimeSessionForRequest(requestId);
  return ownerSessionId ? runtime.bySession[ownerSessionId] : undefined;
}

/**
 * The store owning this event, or null when nothing mounted owns it.
 *
 * Null is a real answer: a lifecycle event can arrive for a session no surface
 * is currently showing. The previous shape ended in the module-scope store, so
 * an unowned event was written into whichever session happened to be there.
 */
export function chatStoreForEvent(
  eventSessionId?: string,
  hostMessageId?: string,
  requestId?: string,
): ChatHistoryStoreHook | null {
  const owns = (store: ChatHistoryStoreHook) => {
    const state = store.getState();
    const ownsSession = Boolean(
      eventSessionId && (
        uiModelActionSessionId(state) === eventSessionId ||
        state.liveRuns[eventSessionId] ||
        state.detachedMessages[eventSessionId] ||
        state.detachedSessionMetadata[eventSessionId]
      ),
    );
    const ownsHost = Boolean(
      hostMessageId && (
        state.messages.some((message) => message.id === hostMessageId) ||
        Object.values(state.detachedMessages).some((messages) =>
          messages.some((message) => message.id === hostMessageId),
        )
      ),
    );
    const ownsRequest = Boolean(
      requestId && Object.values(state.liveRuns).some((run) => run.requestId === requestId),
    );
    return { ownsSession, ownsHost, ownsRequest };
  };
  const satisfied = ({ ownsSession, ownsHost, ownsRequest }: ReturnType<typeof owns>) =>
    eventSessionId
      ? ownsSession && (ownsHost || ownsRequest || (!hostMessageId && !requestId))
      : ownsHost || ownsRequest;

  // The backend session id is authoritative. Resolve the registered store
  // directly instead of scanning every mounted transcript for each event.
  if (eventSessionId) {
    const direct = findLiveChatHistoryStore(eventSessionId);
    if (direct && satisfied(owns(direct))) return direct;
  }

  // Fallback scan for legacy events that predate session stamping.
  for (const store of allLiveChatHistoryStores()) {
    if (satisfied(owns(store))) return store;
  }
  return eventSessionId ? findLiveChatHistoryStore(eventSessionId) : null;
}
function ownerSessionForMessage(
  store: ChatHistoryStoreHook,
  messageId: string,
  eventSessionId?: string,
): string | null {
  const state = store.getState();
  if (eventSessionId) return eventSessionId;
  const live = liveRunFor(state, messageId);
  if (live) return live.sessionId;
  for (const [sessionId, messages] of Object.entries(state.detachedMessages)) {
    if (messages.some((message) => message.id === messageId)) return sessionId;
  }
  return state.messages.some((message) => message.id === messageId) ? state.sessionId : null;
}

function markAnswerStarted(event: ExecutionEvent): boolean {
  const status = runStatusFrom(event);
  if (status?.status !== "answer_started") return false;
  const eventSessionId = str(event.sessionId) ?? str(event.session_id);
  const store = chatStoreForEvent(eventSessionId, undefined, status.requestId);
  // Nothing mounted owns this session: the run belongs to a surface that is not
  // open. Report it handled rather than writing it into an unrelated session.
  if (!store) return true;
  const state = store.getState();
  const runtime = runtimeForEvent(eventSessionId, status.requestId);
  const live = liveRunFor(state, undefined, status.requestId, eventSessionId ?? runtimeSessionForRequest(status.requestId) ?? undefined);
  const hostMessageId =
    str(event.hostMessageId) ??
    live?.assistantMessageId ??
    (runtime && runtime.foregroundRequestId === status.requestId ? runtime.streamingMessageId : null);
  if (!hostMessageId) return true;
  const ownerSessionId = ownerSessionForMessage(store, hostMessageId, eventSessionId);
  store.setState((state) => {
    const source = ownerSessionId !== null && state.sessionId !== ownerSessionId
      ? state.detachedMessages[ownerSessionId] ?? []
      : state.messages;
    const message = source.find((entry) => entry.id === hostMessageId);
    // Duplicate events are refused here, BEFORE any reconciliation: a repeated
    // answer_started is a lifecycle echo of a turn already marked started, not
    // evidence that it resumed.
    if (!message || message.answerStarted === true) return {};
    return updateAssistantMessageForSession(
      state,
      ownerSessionId,
      hostMessageId,
      (entry) => reconcileProvisionalContent(
        { ...entry, answerStarted: true },
        { messageId: hostMessageId, requestId: status.requestId },
      ),
    );
  });
  return true;
}

function resolveHostMessageId(
  event: NormalizedToolEvent,
  eventSessionId: string | undefined,
  store: ChatHistoryStoreHook,
): string | null {
  const fromEvent = event.correlation.hostMessageId;
  if (fromEvent) {
    if (
      event.kind !== "checkpoint" &&
      event.kind !== "compactionRequired" &&
      event.kind !== "anchor"
    ) {
      hostByToolCall.set(event.toolCallId, fromEvent);
    }
    return fromEvent;
  }
  // Standalone rows: no tool call to correlate through, so they bind to the
  // assistant message of the run that is currently streaming.
  if (
    event.kind === "checkpoint" ||
    event.kind === "compactionRequired" ||
    event.kind === "anchor"
  ) {
    const state = store.getState();
    if (event.correlation.requestId) {
      const runtime = runtimeForEvent(eventSessionId, event.correlation.requestId);
      const live = liveRunFor(
        state,
        undefined,
        event.correlation.requestId,
        eventSessionId ?? runtimeSessionForRequest(event.correlation.requestId) ?? undefined,
      );
      if (live?.assistantMessageId) return live.assistantMessageId;
      if (runtime?.foregroundRequestId === event.correlation.requestId) {
        return runtime.streamingMessageId ?? null;
      }
    }
    return null;
  }
  return hostByToolCall.get(event.toolCallId) ?? null;
}

function hostFor(messageId: string, event: NormalizedToolEvent, store: ChatHistoryStoreHook): ToolTimelineHost {
  const { requestId } = event.correlation;
  const source: ToolTimelineSource = requestId
    ? "chat"
    : store.getState().interactionMode === "code"
      ? "code"
      : "agentic";
  return { messageId, source, requestId };
}

// Prose accumulated before a tool call (chat only). Sourced from the streaming
// store, which moves it OUT of the model-facing content (advancing its flush
// watermark) so the same prose can never be both timeline narration and
// next-turn model context. Tool I/O never flows through here.
function pendingProseFor(
  hostMessageId: string,
  isNewRow: boolean,
): { prose: string; modelFacingContent: string | null } {
  const empty = { prose: "", modelFacingContent: null };
  if (!isNewRow) return empty;
  const streaming = useStreamingMessageStore.getState();
  if (!streaming.hasStream(hostMessageId)) return empty;
  const prose = streaming.commitProgressFlush(hostMessageId);
  return {
    prose,
    modelFacingContent: prose ? streaming.modelFacingContent(hostMessageId) : null,
  };
}

// If the prose about to be flushed IS the current implementation plan markdown
// (already captured in the plan artifact store), return a compact artifact-link
// descriptor to insert instead of the verbatim blob; otherwise null.
function planArtifactLinkFor(
  prose: string,
  sessionId: string | null,
): { artifactType: "implementation_plan"; label: string; planId?: string } | null {
  // The plan this prose might be quoting is the one belonging to the session
  // that produced it, not whichever plan was last projected.
  const plan = planProjectionForSession(usePlanArtifactStore.getState(), sessionId).current;
  if (!plan || !plan.markdown) return null;
  if (!proseMatchesArtifact(prose, plan.markdown)) return null;
  return { artifactType: "implementation_plan", label: "Implementation plan", planId: plan.planId };
}

function applyEvent(event: NormalizedToolEvent, eventSessionId?: string): void {
  const initialStore = chatStoreForEvent(eventSessionId, event.correlation.hostMessageId, event.correlation.requestId);
  if (!initialStore) return; // no mounted owner -> drop rather than misattribute.
  const hostMessageId = resolveHostMessageId(event, eventSessionId, initialStore);
  if (!hostMessageId) return; // no backend-owned host -> cannot correlate; drop.
  const store = chatStoreForEvent(eventSessionId, hostMessageId, event.correlation.requestId);
  if (!store) return;
  const ownerSessionId = ownerSessionForMessage(store, hostMessageId, eventSessionId);
  store.setState((state) => {
    const source = ownerSessionId !== null && state.sessionId !== ownerSessionId
      ? state.detachedMessages[ownerSessionId] ?? []
      : state.messages;
    const message = source.find((entry) => entry.id === hostMessageId);
    if (!message) return {};
    const existing = message.toolTimeline;
    const isNewRow =
      event.kind === "checkpoint" ||
      event.kind === "compactionRequired" ||
      event.kind === "anchor"
        ? true
        : !existing || !findToolCall(existing, event.toolCallId);
    const flush = pendingProseFor(hostMessageId, isNewRow);
    let base = ensureTimeline(existing, hostFor(hostMessageId, event, store));
    // PLAN-GATE-001: once the accepted plan has been captured as an artifact
    // (Viewport → Artifacts), do not dump its full markdown into Task Work as a
    // progress blob. Replace that one flush with a compact clickable link; all
    // other pre-tool narration flushes normally.
    const planLink = flush.prose ? planArtifactLinkFor(flush.prose, ownerSessionId) : null;
    const proseToFlush = planLink ? "" : flush.prose;
    if (planLink) base = appendArtifactLink(base, planLink);
    // Retention bound: full payloads live only in the recent window; older
    // terminal rows collapse to summaries (details re-fetchable from the
    // backend execution log). Keeps a multi-thousand-tool run from growing
    // the webview heap without bound.
    const nextTimeline = pruneTimelineForRetention(
      applyToolEvent(base, event, proseToFlush),
    );
    if (nextTimeline === existing && flush.modelFacingContent === null) return {};
    return updateAssistantMessageForSession(
      state,
      ownerSessionId,
      hostMessageId,
      (entry) => {
        const nextContent = flush.modelFacingContent !== null ? flush.modelFacingContent : entry.content;
        // A GENUINELY NEW row for the same host turn is a resume: the turn is
        // still executing, so a recovery placeholder restored from an earlier
        // interruption must stop claiming it died. Duplicate lifecycle and
        // resolution events take the `isNewRow === false` path and change
        // nothing, so an echo can never reconcile a turn that stayed abandoned.
        const resumed = isNewRow
          ? reconcileProvisionalContent(entry, {
              messageId: hostMessageId,
              requestId: event.correlation.requestId,
            }, nextContent)
          : entry;
        return {
          ...resumed,
          ...(flush.modelFacingContent !== null ? { content: flush.modelFacingContent } : {}),
          toolTimeline: nextTimeline,
        };
      },
    );
  });
}

// Inline diff cards are correlated to the assistant turn that produced the
// edit. The backend now threads the originating turn id onto the diff events
// (hostMessageId); when provenance is absent, the session runtime projection is
// the only fallback. A different session's active assistant is never borrowed.
function applyDiffCard(event: DiffCardEvent, eventSessionId?: string): void {
  // The edit already told us whose workspace changed, so that session's Code
  // Mode state refreshes its undo ledger now instead of waiting for the
  // filesystem watcher to notice a write the app itself made. The card's
  // Keep/Undo state is read from `appliedDiffs`, so the wait was the bug.
  //
  // It re-fetches rather than inserting `event`: the backend collapses repeat
  // edits of one file to the earliest snapshot, so undo returns to the
  // session's original version. The event describes a single write and knows
  // nothing about that collapse.
  if (event.lifecycle === "applied" || event.lifecycle === "undone") {
    void findCodeModeStore(eventSessionId ?? null)?.getState().refreshAppliedDiffs();
  }
  const runtime = runtimeForEvent(eventSessionId);
  const hostMessageId = event.hostMessageId ?? runtime?.streamingMessageId;
  if (!hostMessageId) return;
  const store = chatStoreForEvent(eventSessionId, hostMessageId, runtime?.foregroundRequestId ?? undefined);
  if (!store) return; // unowned by any mounted surface -> drop.
  const ownerSessionId = ownerSessionForMessage(store, hostMessageId, eventSessionId);
  store.setState((state) => {
    const source = ownerSessionId !== null && state.sessionId !== ownerSessionId
      ? state.detachedMessages[ownerSessionId] ?? []
      : state.messages;
    const message = source.find((entry) => entry.id === hostMessageId);
    if (!message) return {};
    const base = ensureTimeline(message.toolTimeline, {
      messageId: hostMessageId,
      source: state.interactionMode === "code" ? "code" : "chat",
      requestId: runtime?.foregroundRequestId ?? undefined,
    });
    return updateAssistantMessageForSession(
      state,
      ownerSessionId,
      hostMessageId,
      (entry) => ({ ...entry, toolTimeline: applyDiffCardEvent(base, event) }),
    );
  });
}

/** Generated-image cards ride the same host-message upsert as diff cards. The
 *  backend stamps `hostMessageId` on every image event; an owning session's
 *  runtime projection is the fallback for a turn that has not threaded it. */
function applyImageCard(event: ImageCardEvent, eventSessionId?: string): void {
  const runtime = runtimeForEvent(eventSessionId);
  const hostMessageId = event.hostMessageId ?? runtime?.streamingMessageId;
  if (!hostMessageId) return;
  const store = chatStoreForEvent(eventSessionId, hostMessageId, runtime?.foregroundRequestId ?? undefined);
  if (!store) return; // unowned by any mounted surface -> drop.
  const ownerSessionId = ownerSessionForMessage(store, hostMessageId, eventSessionId);
  store.setState((state) => {
    const source = ownerSessionId !== null && state.sessionId !== ownerSessionId
      ? state.detachedMessages[ownerSessionId] ?? []
      : state.messages;
    const message = source.find((entry) => entry.id === hostMessageId);
    if (!message) return {};
    const base = ensureTimeline(message.toolTimeline, {
      messageId: hostMessageId,
      source: state.interactionMode === "code" ? "code" : "chat",
      requestId: runtime?.foregroundRequestId ?? undefined,
    });
    return updateAssistantMessageForSession(
      state,
      ownerSessionId,
      hostMessageId,
      (entry) => ({ ...entry, toolTimeline: applyImageCardEvent(base, event) }),
    );
  });
}

// PLAN-GATE-001: when the plan artifact is created, collapse the plan markdown
// already sitting on the host chat message into a compact artifact link, right
// away — not only at the first tool event (which never arrives while the run is
// parked at the acceptance gate). Compares against the event's own markdown so
// there is no ordering dependency on the plan artifact store's listener.
/**
 * Write the round's thinking into its row on the timeline, as it arrives.
 *
 * `roundReasoning` is the whole of the current round every time, so this is a
 * rewrite rather than an append — which is what lets a transport rewind shorten
 * the row, or empty it away, without this side keeping any record of what it
 * already drew.
 */
function applyReasoningStream(
  hostMessageId: string,
  roundReasoning: string,
  closed: boolean,
): void {
  if (closed) {
    // The round ended. Leave its row alone and let the next token open another.
    openReasoningRowByHost.delete(hostMessageId);
    return;
  }
  const store = chatStoreForEvent(undefined, hostMessageId);
  if (!store) return; // host message belongs to no mounted transcript.
  if (!roundReasoning.trim() && !openReasoningRowByHost.has(hostMessageId)) return;
  const ownerSessionId = ownerSessionForMessage(store, hostMessageId);
  const rowId = openReasoningRowByHost.get(hostMessageId)
    ?? `reasoning-${hostMessageId}-${++reasoningRowOrdinal}`;
  openReasoningRowByHost.set(hostMessageId, rowId);
  rememberPhaseRow(hostMessageId, rowId);
  store.setState((state) => {
    const source = ownerSessionId !== null && state.sessionId !== ownerSessionId
      ? state.detachedMessages[ownerSessionId] ?? []
      : state.messages;
    const message = source.find((entry) => entry.id === hostMessageId);
    if (!message) return {};
    const base = ensureTimeline(message.toolTimeline, {
      messageId: hostMessageId,
      source: state.interactionMode === "code" ? "code" : "chat",
      requestId: ownerSessionId
        ? useSessionRuntimeStore.getState().bySession[ownerSessionId]?.foregroundRequestId ?? undefined
        : undefined,
    });
    const timeline = upsertOpenReasoning(base, rowId, roundReasoning);
    if (timeline === message.toolTimeline) return {};
    return updateAssistantMessageForSession(
      state,
      ownerSessionId,
      hostMessageId,
      (entry) => ({ ...entry, toolTimeline: timeline }),
    );
  });
}

function applyStreamPresentation(event: StreamPresentationEvent): void {
  const { messageId } = event;
  if (event.kind === "commit") {
    uncommittedPhaseRowsByHost.delete(messageId);
    return;
  }
  const ids = uncommittedPhaseRowsByHost.get(messageId);
  if (event.kind === "reset") {
    uncommittedPhaseRowsByHost.delete(messageId);
    openReasoningRowByHost.delete(messageId);
  }
  const narrationContent = event.kind === "narration" ? event.content : "";
  const store = chatStoreForEvent(undefined, messageId);
  if (!store) return;
  const ownerSessionId = ownerSessionForMessage(store, messageId);
  store.setState((state) => updateAssistantMessageForSession(
    state,
    ownerSessionId,
    messageId,
    (entry) => {
      if (event.kind === "reset") {
        if (!entry.toolTimeline || !ids?.size) return entry;
        return { ...entry, toolTimeline: removeProgressItemsById(entry.toolTimeline, [...ids]) };
      }
      const base = ensureTimeline(entry.toolTimeline, {
        messageId,
        source: state.interactionMode === "code" ? "code" : "chat",
      });
      const timeline = flushProgress(base, narrationContent);
      const appended = timeline.items[timeline.items.length - 1];
      if (appended) rememberPhaseRow(messageId, appended.id);
      return { ...entry, toolTimeline: timeline };
    },
  ));
}

// A zero-tool pass can continue too (goal review, repair, or another nudge).
// Commit its displayed answer before the next pass writes any reasoning. The
// existing stream watermark also keeps recovery from retracting this answer.
function applyContinuationBoundary(event: ExecutionEvent): boolean {
  const eventType = str(event.eventType) ?? str(event.event_type) ?? str(event.type);
  if (eventType !== "toolLoopIntervention") return false;
  const payload = event.payload && typeof event.payload === "object"
    ? event.payload as Record<string, unknown> : event;
  if (!["tool_loop_continuation", "tool_repair_nudge", "no_progress_nudge"].includes(String(payload.interventionKind))) return false;
  const hostMessageId = str(payload.hostMessageId) ?? str(event.hostMessageId);
  if (!hostMessageId) return true;
  const requestId = str(payload.requestId) ?? str(event.requestId);
  const sessionId = str(event.sessionId) ?? str(event.session_id);
  const store = chatStoreForEvent(sessionId, hostMessageId, requestId);
  const streaming = useStreamingMessageStore.getState();
  if (!store || !streaming.hasStream(hostMessageId)) return true;
  const ownerSessionId = ownerSessionForMessage(store, hostMessageId, sessionId);
  const prose = streaming.commitProgressFlush(hostMessageId);
  const content = streaming.modelFacingContent(hostMessageId);
  store.setState((state) => updateAssistantMessageForSession(
    state, ownerSessionId, hostMessageId,
    (entry) => ({
      ...entry,
      content,
      toolTimeline: flushProgress(ensureTimeline(entry.toolTimeline, {
        messageId: hostMessageId,
        source: state.interactionMode === "code" ? "code" : "chat",
        requestId,
      }), prose),
    }),
  ));
  return true;
}

/** Visible and durable runtime decisions. No synthetic user messages or
 * fake assistant narration: these belong to the assistant's task timeline. */
function applyRuntimeIntervention(event: ExecutionEvent): boolean {
  const eventType = str(event.eventType) ?? str(event.event_type) ?? str(event.type);
  const isNudge = eventType === "toolRetrievalRedundancyNudge";
  const isLoop = eventType === "toolLoopIntervention";
  if (!isNudge && !isLoop) return false;
  const payload = event.payload && typeof event.payload === "object"
    ? event.payload as Record<string, unknown> : event;
  const interventionKind = str(payload.interventionKind) ?? str(payload.kind);
  const category = isNudge ? "nudge" : interventionKind === "terminal_tool_loop" ? "stop" :
    interventionKind === "reasoning_or_output_loop" ? "reasoning" : null;
  if (!category) return false;
  const requestId = str(payload.requestId) ?? str(event.requestId);
  const sessionId = str(event.sessionId) ?? str(event.session_id);
  const store = chatStoreForEvent(sessionId, undefined, requestId);
  if (!store) return true;
  const state = store.getState();
  const runtime = runtimeForEvent(sessionId, requestId);
  const run = liveRunFor(state, undefined, requestId, sessionId ?? runtimeSessionForRequest(requestId) ?? undefined);
  const hostMessageId = str(event.hostMessageId) ?? run?.assistantMessageId ??
    (runtime && runtime.foregroundRequestId === requestId ? runtime.streamingMessageId : undefined);
  if (!hostMessageId) return true;
  const eventId = str((event as unknown as Record<string, unknown>).eventId);
  const rowId = eventId ? `runtime:${eventId}` : `runtime:${requestId}:${category}:${str(payload.reason) ?? str(payload.detector) ?? "nudge"}:${String(payload.streakLength ?? "")}`;
  const reason = str(payload.reason) ?? str(payload.detector);
  const message = str(payload.message) ?? "Code Dweller intervened in an unproductive model run.";
  const title = category === "nudge" ? "Redundancy detected · Nudge sent" :
    category === "stop" ? "Code Dweller stopped this turn" : "Reasoning loop detected";
  const toolNames = Array.isArray(payload.toolNames)
    ? payload.toolNames.filter((name): name is string => typeof name === "string") : undefined;
  const triggers = Array.isArray(payload.triggers) ? payload.triggers.flatMap((value: unknown) => {
    if (!value || typeof value !== "object") return [];
    const entry = value as Record<string, unknown>;
    const toolCallId = str(entry.toolCallId);
    const toolName = str(entry.toolName);
    if (!toolCallId || !toolName) return [];
    const ranges = Array.isArray(entry.ranges) ? entry.ranges.flatMap((value: unknown) => {
      if (!value || typeof value !== "object") return [];
      const range = value as Record<string, unknown>;
      const path = str(range.path);
      if (!path) return [];
      const number = (value: unknown) => typeof value === "number" && Number.isSafeInteger(value) && value >= 0 ? value : undefined;
      return [{ path, startLine: number(range.startLine), endLine: number(range.endLine), startByte: number(range.startByte), endByte: number(range.endByte) }];
    }) : [];
    return [{ toolCallId, toolName, ranges }];
  }) : undefined;
  const owner = ownerSessionForMessage(store, hostMessageId, sessionId);
  store.setState((current) => updateAssistantMessageForSession(current, owner, hostMessageId, (entry) => {
    const timeline = ensureTimeline(entry.toolTimeline, {
      messageId: hostMessageId,
      source: current.interactionMode === "code" ? "code" : "chat",
      requestId,
    });
    if (timeline.items.some((item) => item.id === rowId)) return entry;
    return { ...entry, toolTimeline: pruneTimelineForRetention({ ...timeline, items: [
      ...timeline.items, { kind: "runtimeIntervention", id: rowId, category, title, message, reason, toolNames, triggers },
    ] }) };
  }));
  return true;
}

function applyBrowserCapture(event: ExecutionEvent): boolean {
  const kind = str(event.eventType) ?? str(event.event_type) ?? str(event.type);
  if (kind !== "browserScreenshotCaptured") return false;
  const payload = event.payload && typeof event.payload === "object" ? event.payload as Record<string, unknown> : event;
  const sessionId = str(payload.sessionId) ?? str(event.sessionId);
  const requestId = str(payload.requestId) ?? str(event.requestId);
  const assetId = str(payload.assetId);
  const sha256 = str(payload.sha256);
  if (!sessionId || !requestId || !assetId || !sha256) return true;
  const store = chatStoreForEvent(sessionId, undefined, requestId);
  if (!store) return true;
  const state = store.getState();
  const runtime = runtimeForEvent(sessionId, requestId);
  const run = liveRunFor(state, undefined, requestId, sessionId);
  const messageId = str(payload.hostMessageId) ?? run?.assistantMessageId ??
    (runtime?.foregroundRequestId === requestId ? runtime.streamingMessageId : undefined);
  if (!messageId) return true;
  const owner = ownerSessionForMessage(store, messageId, sessionId);
  store.setState((current) => updateAssistantMessageForSession(current, owner, messageId, (message) => {
    const base = ensureTimeline(message.toolTimeline, {
      messageId, source: current.interactionMode === "code" ? "code" : "chat", requestId,
    });
    const id = `browser-capture:${assetId}`;
    if (base.items.some((item) => item.id === id)) return message;
    const entry = {
      kind: "browserCapture" as const, id, sessionId, assetId, sha256,
      width: Number(payload.width) || 0, height: Number(payload.height) || 0,
      capturedAt: str(payload.timestamp) ?? "",
      toolName: str(payload.toolName), url: str(payload.url),
    };
    return { ...message, toolTimeline: pruneTimelineForRetention({ ...base, items: [...base.items, entry] }) };
  }));
  return true;
}

function applyPlanArtifactCollapse(event: ExecutionEvent): boolean {
  const eventType = str(event.eventType) ?? str(event.event_type) ?? str(event.type);
  if (eventType !== "planArtifactCreated") return false;
  const payload = event.payload && typeof event.payload === "object" ? (event.payload as Record<string, unknown>) : event;
  const markdown = str(payload.markdown);
  const planId = str(payload.planId);
  const requestId = str(payload.requestId) ?? str(event.requestId);
  if (!markdown) return true;
  const eventSessionId = str(event.sessionId) ?? str(event.session_id);
  const store = chatStoreForEvent(eventSessionId, undefined, requestId);
  if (!store) return true; // handled: no mounted surface owns this session.
  const chat = store.getState();
  const runtime = runtimeForEvent(eventSessionId, requestId);
  const live = liveRunFor(
    chat,
    undefined,
    requestId,
    eventSessionId ?? runtimeSessionForRequest(requestId) ?? undefined,
  );
  const hostMessageId =
    str(event.hostMessageId) ??
    live?.assistantMessageId ??
    (runtime && runtime.foregroundRequestId === requestId ? runtime.streamingMessageId : null);
  if (!hostMessageId) return true;
  const ownerSessionId = ownerSessionForMessage(store, hostMessageId, eventSessionId);
  store.setState((state) => {
    const source = ownerSessionId !== null && state.sessionId !== ownerSessionId
      ? state.detachedMessages[ownerSessionId] ?? []
      : state.messages;
    const message = source.find((entry) => entry.id === hostMessageId);
    if (!message) return {};
    const streaming = useStreamingMessageStore.getState();
    let contentUpdate: { content: string } | null = null;
    let matched = false;
    if (streaming.hasStream(hostMessageId)) {
      // Streaming path: move the prose out of the model-facing content via the
      // watermark, exactly like a pre-tool flush.
      const prose = streaming.commitProgressFlush(hostMessageId);
      if (!prose) return {};
      matched = proseMatchesArtifact(prose, markdown);
      let timeline = ensureTimeline(message.toolTimeline, hostForPlanCollapse(hostMessageId, requestId));
      timeline = matched
        ? appendArtifactLink(timeline, { artifactType: "implementation_plan", label: "Implementation plan", planId })
        : flushProgress(timeline, prose);
      contentUpdate = { content: streaming.modelFacingContent(hostMessageId) };
      return updateAssistantMessageForSession(
        state,
        ownerSessionId,
        hostMessageId,
        (entry) => ({ ...entry, ...contentUpdate, toolTimeline: timeline }),
      );
    }
    // Finalized path: the pass already committed its content to the message
    // (assistantFinalized precedes planArtifactCreated). Swap the verbatim plan
    // blob for the link directly on the message.
    matched = proseMatchesArtifact(message.content ?? "", markdown);
    if (!matched) return {};
    const timeline = appendArtifactLink(
      ensureTimeline(message.toolTimeline, hostForPlanCollapse(hostMessageId, requestId)),
      { artifactType: "implementation_plan", label: "Implementation plan", planId },
    );
    return updateAssistantMessageForSession(
      state,
      ownerSessionId,
      hostMessageId,
      (entry) => ({ ...entry, content: "", toolTimeline: timeline }),
    );
  });
  return true;
}

function hostForPlanCollapse(messageId: string, requestId: string | undefined): ToolTimelineHost {
  return { messageId, source: "chat", requestId };
}

/** Single ingestion path: decode a raw execution event and apply it. Used by
 *  the live subscription and exercised directly by tests. */
export function ingestExecutionEvent(event: ExecutionEvent): void {
  // Render-segment rollover is a chronology signal, not a workspace event: it
  // says the request's Assistant render identity changed at a PostToolBatch
  // Human-steer boundary. Route it before any session-scoped handling so the
  // chat surface can rebind its live segment exactly once per roll.
  if (routeAssistantRenderSegmentRollover(event)) return;
  if (applyContinuationBoundary(event)) return;
  if (applyRuntimeIntervention(event)) return;
  if (applyBrowserCapture(event)) return;
  const eventSessionId = str(event.sessionId) ?? str(event.session_id);
  findCodeModeStore(eventSessionId ?? null)?.getState().recordObservedRead(event);
  const diffCardEvent = normalizeDiffCardEvent(event);
  if (diffCardEvent) applyDiffCard(diffCardEvent, eventSessionId);
  const imageCardEvent = normalizeImageCardEvent(event);
  if (imageCardEvent) {
    applyImageCard(imageCardEvent, eventSessionId);
    return;
  }
  if (markAnswerStarted(event)) return;
  if (applyPlanArtifactCollapse(event)) return;
  const normalized = normalizeExecutionEvent(event);
  if (normalized) applyEvent(normalized, eventSessionId);
}

export async function ensureToolTimelineSubscription(): Promise<void> {
  if (unlisten) return;
  unlisten = await listenExecutionEvents((event: ExecutionEvent) => {
    // Order tool events against the assistant token stream per run
    // (TIMELINE-ORDER-001), but ONLY for the active chat run — that is the only
    // run whose tokens are submitted to the sequencer, so it is the only one
    // whose seq space is complete. Task-bound runs (whose worker tokens are not
    // displayed in chat) have FIFO-correct execution events already, so they are
    // ingested directly to avoid waiting on token seqs that never arrive.
    const runId =
      (typeof event.hostRequestId === "string" && event.hostRequestId) ||
      (typeof event.requestId === "string" && event.requestId) ||
      undefined;
    const seq = eventSequence(event);
    const eventSessionId = str(event.sessionId) ?? str(event.session_id);
    const runtime = runtimeForEvent(eventSessionId, runId);
    const foregroundRequestId = runtime?.foregroundRequestId;
    if (!runId || seq === undefined || runId !== foregroundRequestId) {
      ingestExecutionEvent(event);
      return;
    }
    submitOrdered(runId, seq, () => ingestExecutionEvent(event));
  });
}

// Test/maintenance hook: clear the cross-event correlation cache.
export function resetToolTimelineAssemblerState(): void {
  hostByToolCall.clear();
  openReasoningRowByHost.clear();
  uncommittedPhaseRowsByHost.clear();
  reasoningRowOrdinal = 0;
}


// Reasoning is written where it is read: the row opens on the first token of a
// round and grows with it, rather than being staged elsewhere and moved once a
// tool call ends the round.
function ensureReasoningStreamSubscription(): void {
  if (unlistenReasoningStream) return;
  unlistenReasoningStream = subscribeReasoningStream(applyReasoningStream);
  unlistenStreamPresentation = subscribeStreamPresentation(applyStreamPresentation);
}

ensureReasoningStreamSubscription();

if (import.meta.hot) {
  import.meta.hot.dispose(() => {
    unlisten?.();
    unlisten = null;
    unlistenReasoningStream?.();
    unlistenReasoningStream = null;
    unlistenStreamPresentation?.();
    unlistenStreamPresentation = null;
  });
}
