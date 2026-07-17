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
// `hostMessageId`. `requestId`/`taskId`/`toolCallId` are used only as lookup
// keys (e.g. to recover the host for a resolution event that carries only the
// toolCallId). The host is never inferred from last task/request UI state.
// ---------------------------------------------------------------------------

import type { UnlistenFn } from "@tauri-apps/api/event";
import { listenExecutionEvents, type ExecutionEvent } from "../ipc/executionStream";
import { useChatHistoryStore } from "./chatHistoryStore";
import { subscribeReasoningProgress, useStreamingMessageStore } from "./streamingMessageStore";
import { submitOrdered } from "../lib/timelineSequencer";
import {
  appendArtifactLink,
  applyDiffCardEvent,
  applyToolEvent,
  ensureTimeline,
  findToolCall,
  flushProgress,
  eventSequence,
  normalizeDiffCardEvent,
  normalizeExecutionEvent,
  proseMatchesArtifact,
  pruneTimelineForRetention,
  type DiffCardEvent,
  type NormalizedToolEvent,
  type ToolTimelineHost,
  type ToolTimelineSource,
} from "../lib/toolTimeline";
import { useCodeModeStore } from "./codeModeStore";
import { usePlanArtifactStore } from "./planArtifactStore";

let unlisten: UnlistenFn | null = null;
let unlistenReasoningProgress: (() => void) | null = null;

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

function markAnswerStarted(event: ExecutionEvent): boolean {
  const status = runStatusFrom(event);
  if (status?.status !== "answer_started") return false;
  const state = useChatHistoryStore.getState();
  const hostMessageId =
    str(event.hostMessageId) ??
    (status.requestId && status.requestId === state.activeRequestId ? state.activeAssistantMessageId : null);
  if (!hostMessageId) return true;
  useChatHistoryStore.setState((state) => {
    const index = state.messages.findIndex((message) => message.id === hostMessageId);
    if (index < 0) return {};
    const message = state.messages[index];
    if (message.answerStarted === true) return {};
    const messages = state.messages.slice();
    messages[index] = { ...message, answerStarted: true };
    return { messages };
  });
  return true;
}

function resolveHostMessageId(event: NormalizedToolEvent): string | null {
  const fromEvent = event.correlation.hostMessageId;
  if (fromEvent) {
    if (event.kind !== "checkpoint") hostByToolCall.set(event.toolCallId, fromEvent);
    return fromEvent;
  }
  if (event.kind === "checkpoint") {
    const state = useChatHistoryStore.getState();
    if (event.correlation.requestId && event.correlation.requestId === state.activeRequestId) {
      return state.activeAssistantMessageId ?? null;
    }
    return null;
  }
  return hostByToolCall.get(event.toolCallId) ?? null;
}

function hostFor(messageId: string, event: NormalizedToolEvent): ToolTimelineHost {
  const { requestId, taskId } = event.correlation;
  const source: ToolTimelineSource = requestId
    ? "chat"
    : useChatHistoryStore.getState().interactionMode === "code"
      ? "code"
      : "agentic";
  return { messageId, source, requestId, taskId };
}

// Prose accumulated before a tool call (chat only). Sourced from the streaming
// store, which moves it OUT of the model-facing content (advancing its flush
// watermark) so the same prose can never be both timeline narration and
// next-turn model context. Tool I/O never flows through here.
function pendingProseFor(hostMessageId: string, isNewRow: boolean): { prose: string; modelFacingContent: string | null } {
  if (!isNewRow) return { prose: "", modelFacingContent: null };
  const streaming = useStreamingMessageStore.getState();
  if (streaming.activeMessageId !== hostMessageId) return { prose: "", modelFacingContent: null };
  const prose = streaming.commitProgressFlush();
  return {
    prose,
    modelFacingContent: prose ? streaming.modelFacingContent() : null,
  };
}

// If the prose about to be flushed IS the current implementation plan markdown
// (already captured in the plan artifact store), return a compact artifact-link
// descriptor to insert instead of the verbatim blob; otherwise null.
function planArtifactLinkFor(
  prose: string,
): { artifactType: "implementation_plan"; label: string; planId?: string } | null {
  const plan = usePlanArtifactStore.getState().current;
  if (!plan || !plan.markdown) return null;
  if (!proseMatchesArtifact(prose, plan.markdown)) return null;
  return { artifactType: "implementation_plan", label: "Implementation plan", planId: plan.planId };
}

function applyEvent(event: NormalizedToolEvent): void {
  const hostMessageId = resolveHostMessageId(event);
  if (!hostMessageId) return; // no backend-owned host -> cannot correlate; drop.
  useChatHistoryStore.setState((state) => {
    const index = state.messages.findIndex((message) => message.id === hostMessageId);
    if (index < 0) return {};
    const message = state.messages[index];
    const existing = message.toolTimeline;
    const isNewRow = event.kind === "checkpoint" ? true : !existing || !findToolCall(existing, event.toolCallId);
    const flush = pendingProseFor(hostMessageId, isNewRow);
    let base = ensureTimeline(existing, hostFor(hostMessageId, event));
    // PLAN-GATE-001: once the accepted plan has been captured as an artifact
    // (Viewport → Artifacts), do not dump its full markdown into Task Work as a
    // progress blob. Replace that one flush with a compact clickable link; all
    // other pre-tool narration flushes normally.
    const planLink = flush.prose ? planArtifactLinkFor(flush.prose) : null;
    const proseToFlush = planLink ? "" : flush.prose;
    if (planLink) base = appendArtifactLink(base, planLink);
    // Retention bound: full payloads live only in the recent window; older
    // terminal rows collapse to summaries (details re-fetchable from the
    // backend execution log). Keeps a multi-thousand-tool run from growing
    // the webview heap without bound.
    const nextTimeline = pruneTimelineForRetention(applyToolEvent(base, event, proseToFlush));
    const messages = state.messages.slice();
    messages[index] = {
      ...message,
      ...(flush.modelFacingContent !== null ? { content: flush.modelFacingContent } : {}),
      toolTimeline: nextTimeline,
    };
    return { messages };
  });
}

// Inline diff cards are correlated to the assistant turn that produced the
// edit. The backend now threads the originating turn id onto the diff events
// (hostMessageId); the active assistant message is only a fallback for events
// with no provenance (e.g. manual/frontend-registered diffs). This keeps a card
// attached to its turn even if it arrives after streaming state has moved on.
function applyDiffCard(event: DiffCardEvent): void {
  const hostMessageId = event.hostMessageId ?? useChatHistoryStore.getState().activeAssistantMessageId;
  if (!hostMessageId) return;
  useChatHistoryStore.setState((state) => {
    const index = state.messages.findIndex((message) => message.id === hostMessageId);
    if (index < 0) return {};
    const message = state.messages[index];
    const base = ensureTimeline(message.toolTimeline, {
      messageId: hostMessageId,
      source: state.interactionMode === "code" ? "code" : "chat",
      requestId: state.activeRequestId ?? undefined,
    });
    const messages = state.messages.slice();
    messages[index] = { ...message, toolTimeline: applyDiffCardEvent(base, event) };
    return { messages };
  });
}

function applyReasoningProgress(hostMessageId: string, snippets: string[]): void {
  if (snippets.length === 0) return;
  useChatHistoryStore.setState((state) => {
    const index = state.messages.findIndex((message) => message.id === hostMessageId);
    if (index < 0) return {};
    const message = state.messages[index];
    let timeline = ensureTimeline(message.toolTimeline, {
      messageId: hostMessageId,
      source: state.interactionMode === "code" ? "code" : "chat",
      requestId: state.activeRequestId ?? undefined,
    });
    for (const snippet of snippets) timeline = flushProgress(timeline, snippet);
    const messages = state.messages.slice();
    messages[index] = { ...message, toolTimeline: timeline };
    return { messages };
  });
}

function ensureReasoningProgressSubscription(): void {
  if (unlistenReasoningProgress) return;
  unlistenReasoningProgress = subscribeReasoningProgress(applyReasoningProgress);
}

// PLAN-GATE-001: when the plan artifact is created, collapse the plan markdown
// already sitting on the host chat message into a compact artifact link, right
// away — not only at the first tool event (which never arrives while the run is
// parked at the acceptance gate). Compares against the event's own markdown so
// there is no ordering dependency on the plan artifact store's listener.
function applyPlanArtifactCollapse(event: ExecutionEvent): boolean {
  const eventType = str(event.eventType) ?? str(event.event_type) ?? str(event.type);
  if (eventType !== "planArtifactCreated") return false;
  const payload = event.payload && typeof event.payload === "object" ? (event.payload as Record<string, unknown>) : event;
  const markdown = str(payload.markdown);
  const planId = str(payload.planId);
  const requestId = str(payload.requestId) ?? str(event.requestId);
  if (!markdown) return true;
  const chat = useChatHistoryStore.getState();
  const hostMessageId =
    requestId && requestId === chat.activeRequestId ? chat.activeAssistantMessageId : null;
  if (!hostMessageId) return true;
  useChatHistoryStore.setState((state) => {
    const index = state.messages.findIndex((message) => message.id === hostMessageId);
    if (index < 0) return {};
    const message = state.messages[index];
    const streaming = useStreamingMessageStore.getState();
    let contentUpdate: { content: string } | null = null;
    let matched = false;
    if (streaming.activeMessageId === hostMessageId) {
      // Streaming path: move the prose out of the model-facing content via the
      // watermark, exactly like a pre-tool flush.
      const prose = streaming.commitProgressFlush();
      if (!prose) return {};
      matched = proseMatchesArtifact(prose, markdown);
      let timeline = ensureTimeline(message.toolTimeline, hostForPlanCollapse(hostMessageId, requestId));
      timeline = matched
        ? appendArtifactLink(timeline, { artifactType: "implementation_plan", label: "Implementation plan", planId })
        : flushProgress(timeline, prose);
      contentUpdate = { content: streaming.modelFacingContent() };
      const messages = state.messages.slice();
      messages[index] = { ...message, ...contentUpdate, toolTimeline: timeline };
      return { messages };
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
    const messages = state.messages.slice();
    messages[index] = { ...message, content: "", toolTimeline: timeline };
    return { messages };
  });
  return true;
}

function hostForPlanCollapse(messageId: string, requestId: string | undefined): ToolTimelineHost {
  return { messageId, source: "chat", requestId };
}

/** Single ingestion path: decode a raw execution event and apply it. Used by
 *  the live subscription and exercised directly by tests. */
export function ingestExecutionEvent(event: ExecutionEvent): void {
  useCodeModeStore.getState().recordObservedRead(event);
  const diffCardEvent = normalizeDiffCardEvent(event);
  if (diffCardEvent) applyDiffCard(diffCardEvent);
  if (markAnswerStarted(event)) return;
  if (applyPlanArtifactCollapse(event)) return;
  const normalized = normalizeExecutionEvent(event);
  if (normalized) applyEvent(normalized);
}

export async function ensureToolTimelineSubscription(): Promise<void> {
  ensureReasoningProgressSubscription();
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
    const activeChatRequest = useChatHistoryStore.getState().activeRequestId;
    if (!runId || seq === undefined || runId !== activeChatRequest) {
      ingestExecutionEvent(event);
      return;
    }
    submitOrdered(runId, seq, () => ingestExecutionEvent(event));
  });
}

// Test/maintenance hook: clear the cross-event correlation cache.
export function resetToolTimelineAssemblerState(): void {
  hostByToolCall.clear();
}

ensureReasoningProgressSubscription();

if (import.meta.hot) {
  import.meta.hot.dispose(() => {
    unlisten?.();
    unlisten = null;
    unlistenReasoningProgress?.();
    unlistenReasoningProgress = null;
  });
}
