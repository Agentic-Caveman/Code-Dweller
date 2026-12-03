import { loadSession } from "../ipc/sessions";
import type { SessionTranscriptDeltaMeta } from "../ipc/sessions";
import {
  hydrateSessionImageAttachments,
  isModeSwitchNotice,
  resolveSameIdProvisionalConflict,
  restoreSessionMessage,
  workspaceSelectionFromSession,
  type ChatHistoryStoreHook,
  type ChatTimelineMessage,
} from "../stores/chatHistoryStore";
import { useInferenceStreamStore } from "../stores/inferenceStreamStore";
import { workerTranscriptDeltaClient } from "./workerTranscriptDelta";

/**
 * ID-stable reconciliation between a worker surface's transcript and the
 * backend's durable one.
 *
 * A delegated worker's transcript is written by the backend while the renderer
 * only observes it. The old completion path polled the roster and then poured
 * the whole session file through `loadSessionById`, which hard-replaces
 * `messages` — discarding the locally settled answer, the reasoning rows, the
 * tool-timeline presentation state and the live metrics the stream had just
 * finished building, and briefly showing an OLDER transcript whenever
 * InferenceDone arrived before the backend commit.
 *
 * The replacement is bounded and keyed by stable message id. The backend's
 * transcript delta command returns only the messages that are new or changed
 * relative to the renderer's fingerprint manifest, page-bounded by bytes —
 * never the whole transcript — each tagged with its durable transcript index.
 * Each changed record is then folded in:
 *
 *  - a message only the backend has is WOVEN at its durable index (a missed
 *    Human steer must not render after the answer it caused, and a changed
 *    tail must never be moved to the front);
 *  - a message only this renderer holds is kept where it is (an in-flight
 *    bubble, a rolled segment the backend rolled back — never deleted from
 *    underneath a view);
 *  - a same-id record is decided by the placeholder rule first (a recovery
 *    claim about a turn loses to real content for that turn), then by these
 *    worker-specific rules:
 *      - a LIVE stream's message is never touched — the stream owns it;
 *      - an orphaned streaming shell (a view detached mid-turn left a partial
 *        bubble with nothing still feeding it) yields to the durable record,
 *        which is what the turn actually produced;
 *      - a settled record adopts only what the durable record STRICTLY extends
 *        (a missed tail) plus backend-owned fields this renderer lacks, and
 *        keeps every field of local presentation state otherwise;
 *      - a tool timeline merges by item/tool stable id: a newer terminal tool
 *        status wins, appended reasoning/progress rows land, and the held
 *        presentation is never replaced wholesale.
 *
 * A full read (the fallback when the delta command is unavailable) merges in
 * the array's own durable order instead — exact, because nothing is missing.
 */

export interface WorkerTranscriptMergeInput {
  /** The transcript the surface currently holds. */
  held: readonly ChatTimelineMessage[];
  /**
   * The backend's records for the same session, already passed through
   * `restoreSessionMessage` (status normalized, timelines pruned). A delta
   * page carries only the changed subset; a fallback full read carries all.
   */
  durable: readonly ChatTimelineMessage[];
  /**
   * Message ids a live stream currently owns. Their content is still being
   * written and must never be replaced from disk.
   */
  liveMessageIds?: ReadonlySet<string>;
  /**
   * Parallel to `durable`: each record's position in the FULL durable
   * transcript. Present only for delta pages; a full read omits it and the
   * merge uses the array's own order.
   */
  durableIndexes?: readonly number[];
  /**
   * Durable indexes the renderer already knows for HELD messages (the
   * per-session registry, including this delta's entries). Drives
   * index-anchored insertion of new records in weave mode.
   */
  knownIndexes?: ReadonlyMap<string, number>;
}

/** Adopt the durable text only when it strictly extends the held one. */
function adoptDurableExtension(held: string, durable: string): string {
  if (durable.length <= held.length) return held;
  return durable.startsWith(held) ? durable : held;
}

type ToolTimelineValue = NonNullable<ChatTimelineMessage["toolTimeline"]>;
type ToolTimelineItemValue = ToolTimelineValue["items"][number];
type ToolCallValue = Extract<
  ToolTimelineItemValue,
  { kind: "toolGroup" }
>["tools"][number];

/** Statuses after which a tool row's outcome is settled. A terminal row is
 * never regressed by a live record, and a live row yields to a terminal one. */
const TERMINAL_TOOL_STATUSES = new Set([
  "success",
  "failed",
  "denied",
  "blocked",
  "cancelled",
  "repaired",
  "lost",
  "review",
  "redirect",
]);

function mergeToolCall(held: ToolCallValue, incoming: ToolCallValue): ToolCallValue {
  const heldTerminal = TERMINAL_TOOL_STATUSES.has(held.status);
  const incomingTerminal = TERMINAL_TOOL_STATUSES.has(incoming.status);
  if (heldTerminal && !incomingTerminal) return held;
  if (!heldTerminal && incomingTerminal) return incoming;
  // Same terminality: the row with the later backend timestamp is newer.
  const heldAt = Date.parse(held.updatedAt ?? "");
  const incomingAt = Date.parse(incoming.updatedAt ?? "");
  if (Number.isFinite(incomingAt)) {
    if (!Number.isFinite(heldAt) || incomingAt > heldAt) return incoming;
  }
  // Otherwise keep the held presentation and adopt only what it lacks.
  const output = held.output ?? incoming.output;
  const error = held.error ?? incoming.error;
  if (output === held.output && error === held.error) return held;
  return {
    ...held,
    ...(output !== held.output ? { output } : {}),
    ...(error !== held.error ? { error } : {}),
  };
}

function mergeTimelineItem(
  held: ToolTimelineItemValue,
  incoming: ToolTimelineItemValue,
): ToolTimelineItemValue {
  if (held.kind === "toolGroup" && incoming.kind === "toolGroup") {
    const heldToolIds = new Set(held.tools.map((tool) => tool.toolCallId));
    const mergedTools = held.tools.map((tool) => {
      const next = incoming.tools.find((candidate) => candidate.toolCallId === tool.toolCallId);
      return next ? mergeToolCall(tool, next) : tool;
    });
    const appended = incoming.tools.filter((tool) => !heldToolIds.has(tool.toolCallId));
    if (appended.length === 0 && mergedTools.every((tool, index) => tool === held.tools[index])) {
      return held;
    }
    return { ...held, tools: appended.length > 0 ? [...mergedTools, ...appended] : mergedTools };
  }
  if ((held.kind === "progress" || held.kind === "reasoning") && held.kind === incoming.kind) {
    // Appended narration/thinking: adopt a strictly longer durable text, keep
    // the held row (and its id/position) otherwise.
    const content = adoptDurableExtension(held.content, incoming.content);
    return content === held.content ? held : { ...held, content };
  }
  if (held.kind === "anchor" && incoming.kind === "anchor") {
    // A terminal anchor status (recorded/rejected) outranks a running one.
    if (held.anchor.status !== "running" || incoming.anchor.status === "running") return held;
    return {
      ...held,
      anchor: {
        ...held.anchor,
        ...incoming.anchor,
        anchorId: held.anchor.anchorId ?? incoming.anchor.anchorId,
      },
    };
  }
  if (held.kind === "imageCard" && incoming.kind === "imageCard") {
    // The durable copy never carries inline image bytes (stripped on persist);
    // keep the held presentation cache under the durable lifecycle.
    return { ...incoming, imageBase64: held.imageBase64 ?? incoming.imageBase64 };
  }
  // Other rows are backend-owned lifecycle records: the durable copy wins.
  return incoming;
}

/**
 * Merge two timelines of the same turn by stable item/tool id. Held order and
 * presentation are preserved; unseen durable items append in durable order; a
 * newer terminal status or an appended reasoning/progress row is adopted.
 * Returns the held timeline itself when nothing changed.
 */
export function mergeToolTimelines(
  held: ToolTimelineValue | undefined,
  durable: ToolTimelineValue | undefined,
): ToolTimelineValue | undefined {
  if (!held) return durable;
  if (!durable) return held;
  if (held === durable) return held;
  const durableById = new Map(durable.items.map((item) => [item.id, item]));
  const heldIds = new Set(held.items.map((item) => item.id));
  let changed = false;
  const mergedItems = held.items.map((item) => {
    const incoming = durableById.get(item.id);
    if (!incoming) return item;
    const next = mergeTimelineItem(item, incoming);
    if (next !== item) changed = true;
    return next;
  });
  const appended = durable.items.filter((item) => !heldIds.has(item.id));
  if (appended.length > 0) changed = true;
  if (!changed) return held;
  return { ...held, items: [...mergedItems, ...appended] };
}

/** Backend-owned fields a settled record adopts when it lacks them itself.
 * `toolTimeline` is deliberately absent: it merges by stable id above. */
const ADOPTABLE_FIELDS = [
  "previousResponse",
  "error",
  "attachments",
  "producedArtifactPaths",
  "nativeToolTranscript",
  "workflowArtifact",
  "planRecovery",
  "recordKind",
  "recordNote",
  "turnPerformance",
  "generationElapsedMs",
  "outputTokens",
  "tokensPerSecond",
] as const;

function hasAdoptableFields(
  held: ChatTimelineMessage,
  onDisk: ChatTimelineMessage,
): boolean {
  return ADOPTABLE_FIELDS.some(
    (field) => onDisk[field] !== undefined && held[field] === undefined,
  );
}

/** TS2352-safe keyed adoption: ChatTimelineMessage has no index signature, so
 * each field is adopted through its own typed spread instead of a cast. */
function withAdoptedFields(
  held: ChatTimelineMessage,
  onDisk: ChatTimelineMessage,
): ChatTimelineMessage {
  return {
    ...held,
    ...(held.previousResponse === undefined && onDisk.previousResponse !== undefined
      ? { previousResponse: onDisk.previousResponse }
      : {}),
    ...(held.error === undefined && onDisk.error !== undefined
      ? { error: onDisk.error }
      : {}),
    ...(held.attachments === undefined && onDisk.attachments !== undefined
      ? { attachments: onDisk.attachments }
      : {}),
    ...(held.producedArtifactPaths === undefined && onDisk.producedArtifactPaths !== undefined
      ? { producedArtifactPaths: onDisk.producedArtifactPaths }
      : {}),
    ...(held.nativeToolTranscript === undefined && onDisk.nativeToolTranscript !== undefined
      ? { nativeToolTranscript: onDisk.nativeToolTranscript }
      : {}),
    ...(held.workflowArtifact === undefined && onDisk.workflowArtifact !== undefined
      ? { workflowArtifact: onDisk.workflowArtifact }
      : {}),
    ...(held.planRecovery === undefined && onDisk.planRecovery !== undefined
      ? { planRecovery: onDisk.planRecovery }
      : {}),
    ...(held.recordKind === undefined && onDisk.recordKind !== undefined
      ? { recordKind: onDisk.recordKind }
      : {}),
    ...(held.recordNote === undefined && onDisk.recordNote !== undefined
      ? { recordNote: onDisk.recordNote }
      : {}),
    ...(held.turnPerformance === undefined && onDisk.turnPerformance !== undefined
      ? { turnPerformance: onDisk.turnPerformance }
      : {}),
    ...(held.generationElapsedMs === undefined && onDisk.generationElapsedMs !== undefined
      ? { generationElapsedMs: onDisk.generationElapsedMs }
      : {}),
    ...(held.outputTokens === undefined && onDisk.outputTokens !== undefined
      ? { outputTokens: onDisk.outputTokens }
      : {}),
    ...(held.tokensPerSecond === undefined && onDisk.tokensPerSecond !== undefined
      ? { tokensPerSecond: onDisk.tokensPerSecond }
      : {}),
  };
}

function adoptDurableTurnRecord(
  held: ChatTimelineMessage,
  onDisk: ChatTimelineMessage,
  isLive: boolean,
): ChatTimelineMessage {
  if (isLive) return held;
  // An orphaned shell is the one held record the durable transcript outranks
  // outright: nothing is feeding it anymore, and the backend committed what the
  // turn actually produced. Its partial text is a prefix of that at best.
  if (held.status === "streaming") return onDisk;
  const content = adoptDurableExtension(held.content, onDisk.content);
  const heldReasoning = held.reasoningContent;
  const adoptedReasoning = adoptDurableExtension(heldReasoning ?? "", onDisk.reasoningContent ?? "");
  const reasoningChanged = adoptedReasoning !== (heldReasoning ?? "");
  const contentChanged = content !== held.content;
  // Preserve "absent" as absent: a both-falsy answerStarted must not become a
  // written `false` and turn a no-op merge into a rewrite.
  const answerStarted = held.answerStarted === true || onDisk.answerStarted === true
    ? true
    : held.answerStarted;
  const answerStartedChanged = answerStarted !== held.answerStarted;
  const toolTimeline = held.toolTimeline || onDisk.toolTimeline
    ? mergeToolTimelines(held.toolTimeline, onDisk.toolTimeline)
    : undefined;
  const timelineChanged = toolTimeline !== held.toolTimeline;
  const stoppedChanged = onDisk.status === "stopped" && held.status !== "stopped";
  if (
    !contentChanged
    && !reasoningChanged
    && !answerStartedChanged
    && !timelineChanged
    && !stoppedChanged
    && !hasAdoptableFields(held, onDisk)
  ) {
    return held;
  }
  return withAdoptedFields(
    {
      ...held,
      content,
      reasoningContent: reasoningChanged ? adoptedReasoning : heldReasoning,
      answerStarted,
      ...(stoppedChanged ? { status: onDisk.status } : {}),
      ...(timelineChanged ? { toolTimeline } : {}),
    },
    onDisk,
  );
}

/**
 * Weave a delta SUBSET into the held transcript by durable index.
 *
 * Pass 1 replaces same-id records IN PLACE — a changed tail must never move
 * to the front of the transcript. Pass 2 inserts new records at their durable
 * index, anchored by the first held record whose known index is greater; with
 * no indexed successor, the record lands right after the last indexed held
 * record (before the trailing unknown-index run, which belongs to the live
 * tail), or at the end when nothing is indexed yet.
 */
function weaveDeltaIntoHeld(
  held: readonly ChatTimelineMessage[],
  durable: readonly ChatTimelineMessage[],
  durableIndexes: readonly number[],
  knownIndexes: ReadonlyMap<string, number> | undefined,
  live: ReadonlySet<string>,
): ChatTimelineMessage[] {
  const result = [...held];
  const heldPositionById = new Map<string, number>();
  result.forEach((message, position) => heldPositionById.set(message.id, position));
  let changed = false;
  durable.forEach((onDisk) => {
    const position = heldPositionById.get(onDisk.id);
    if (position === undefined) return;
    const heldMessage = result[position];
    const decided = resolveSameIdProvisionalConflict(heldMessage, onDisk);
    if (decided) {
      if (decided !== heldMessage) changed = true;
      result[position] = decided;
      return;
    }
    const adopted = adoptDurableTurnRecord(heldMessage, onDisk, live.has(onDisk.id));
    if (adopted !== heldMessage) changed = true;
    result[position] = adopted;
  });
  const knownIndexOf = (id: string): number | undefined => knownIndexes?.get(id);
  const newEntries = durable
    .map((message, i) => ({ message, index: durableIndexes[i] ?? -1 }))
    .filter((entry) => entry.index >= 0 && !heldPositionById.has(entry.message.id))
    .sort((a, b) => a.index - b.index);
  for (const { message, index } of newEntries) {
    let insertAt = -1;
    for (let position = 0; position < result.length; position += 1) {
      const known = knownIndexOf(result[position].id);
      if (known !== undefined && known > index) {
        insertAt = position;
        break;
      }
    }
    if (insertAt === -1) {
      let lastKnown = -1;
      for (let position = 0; position < result.length; position += 1) {
        if (knownIndexOf(result[position].id) !== undefined) lastKnown = position;
      }
      insertAt = lastKnown >= 0 ? lastKnown + 1 : result.length;
    }
    result.splice(insertAt, 0, message);
    changed = true;
  }
  if (!changed) return held as ChatTimelineMessage[];
  return result;
}

/**
 * Fold the durable worker records into the held one. Returns the held array
 * itself when nothing changed, so callers can skip a state write by identity.
 */
export function mergeWorkerTranscriptIncrementally({
  held,
  durable,
  liveMessageIds,
  durableIndexes,
  knownIndexes,
}: WorkerTranscriptMergeInput): ChatTimelineMessage[] {
  const live = liveMessageIds ?? new Set<string>();
  const weave = durableIndexes !== undefined && durableIndexes.length === durable.length;
  if (weave) {
    return weaveDeltaIntoHeld(held, durable, durableIndexes, knownIndexes, live);
  }
  const heldById = new Map(held.map((message) => [message.id, message]));
  let changed = false;
  const mergedDurable = durable.map((onDisk) => {
    const heldMessage = heldById.get(onDisk.id);
    if (!heldMessage) {
      changed = true;
      return onDisk;
    }
    const decided = resolveSameIdProvisionalConflict(heldMessage, onDisk);
    if (decided) {
      if (decided !== heldMessage) changed = true;
      return decided;
    }
    const adopted = adoptDurableTurnRecord(heldMessage, onDisk, live.has(onDisk.id));
    if (adopted !== heldMessage) changed = true;
    return adopted;
  });
  const durableIds = new Set(durable.map((message) => message.id));
  const heldOnly = held.filter((message) => !durableIds.has(message.id));
  if (heldOnly.length !== held.length) changed = true;
  if (!changed) return held as ChatTimelineMessage[];
  const next = [...mergedDurable, ...heldOnly];
  // A rebuild that lands on the same records in the same order is a no-op.
  if (next.length === held.length && next.every((message, index) => message === held[index])) {
    return held as ChatTimelineMessage[];
  }
  return next;
}

/**
 * The message ids a live attached stream is currently writing for this session.
 *
 * Keyed on the session's ATTACHED stream request, not on a stream record's
 * existence: a record outlives the view that fed it, so "a record exists" would
 * protect abandoned shells forever. A message qualifies only when it is still
 * marked streaming AND belongs to the request this surface is attached to.
 */
export function liveWorkerStreamMessageIds(
  store: ChatHistoryStoreHook,
  sessionId: string,
): Set<string> {
  const ids = new Set<string>();
  const attached = useInferenceStreamStore.getState().runsBySession[sessionId];
  if (!attached) return ids;
  for (const message of store.getState().messages) {
    if (message.status === "streaming" && message.requestId === attached.requestId) {
      ids.add(message.id);
    }
  }
  return ids;
}

/**
 * Per-session registry of message id -> durable transcript index, maintained
 * by convergence (delta entries) and rebuilt by every full read. Drives
 * index-anchored weaving of delta subsets.
 */
const durableIndexesBySession = new Map<string, Map<string, number>>();

/**
 * Sessions whose unavailable-fallback full read already succeeded. A backend
 * without the delta command is permanent for the process, so after the ONE
 * bootstrap read, repeated roster events must not re-read a 100k-reasoning
 * transcript forever; reopen and attach still read through their own paths.
 */
const fallbackFullReadDoneBySession = new Set<string>();

/** Test seam: drop the durable-index registry AND the fallback-full-read
 * latch, so each test starts from an unconverged state. */
export function resetWorkerTranscriptConvergenceForTests(): void {
  durableIndexesBySession.clear();
  fallbackFullReadDoneBySession.clear();
}

/**
 * Rebuild the registry from a FULL durable transcript (the attach-time seeding
 * read or a fallback read). Positions match the backend's own message array.
 */
export function registerWorkerDurableIndexes(
  sessionId: string,
  messages: readonly ChatTimelineMessage[],
): void {
  const registry = new Map<string, number>();
  messages.forEach((message, index) => registry.set(message.id, index));
  durableIndexesBySession.set(sessionId, registry);
}

/**
 * Converge a worker surface's transcript on the backend's durable one WITHOUT
 * re-reading the whole session.
 *
 * The backend transcript delta command returns only new or changed messages,
 * page-bounded by bytes, against this renderer's fingerprint manifest — so an
 * ordinary completion costs one small page, not a 100k-reasoning transcript.
 * When the backend predates the command (or the walk fails), the fallback is
 * exactly ONE full `load_session` read — the previous behavior, not a loop.
 *
 * The round trip feeds everything: the ID-stable weave, image hydration for
 * adopted records, and the backend-owned session metadata (revision, workspace
 * custody) that `reconcileSession` would have carried.
 */
export async function convergeWorkerTranscript(
  store: ChatHistoryStoreHook,
  sessionId: string,
): Promise<void> {
  const outcome = await workerTranscriptDeltaClient.converge(sessionId).catch((error) => {
    console.error(
      "[worker-transcript] delta convergence failed; falling back to one full session read",
      error,
    );
    return null;
  });
  let durableRaw: unknown[];
  let pageIndexes: number[] | undefined;
  let revision: number;
  let meta: SessionTranscriptDeltaMeta;
  if (outcome && outcome.kind === "delta") {
    durableRaw = outcome.entries.map((entry) => entry.message);
    pageIndexes = outcome.entries.map((entry) => entry.index);
    revision = outcome.revision;
    meta = outcome.meta;
  } else {
    // The backend predates the delta command (latched in the client).
    // Bootstrap with exactly ONE full read, then stop: repeated roster events
    // must not re-read a 100k-reasoning transcript forever. Reopen and attach
    // still read through their own paths.
    if (fallbackFullReadDoneBySession.has(sessionId)) return;
    const durableSession = await loadSession(sessionId).catch(() => null);
    if (!durableSession) return;
    fallbackFullReadDoneBySession.add(sessionId);
    if (store.getState().sessionId !== sessionId) return;
    durableRaw = durableSession.messages ?? [];
    revision = durableSession.revision;
    meta = {
      updatedAt: durableSession.updatedAt,
      workspaceRoot: durableSession.workspaceRoot ?? null,
      workspaceSelection: durableSession.workspaceSelection ?? null,
      activeTakeoverRunId: durableSession.activeTakeoverRunId ?? null,
    };
  }
  if (store.getState().sessionId !== sessionId || (store.getState().sessionRevision ?? 0) > revision) return;
  const restoredRaw = (durableRaw as ChatTimelineMessage[]).map(restoreSessionMessage);
  // The registry must match the backend's own positions, so it is seeded from
  // the UNFILTERED restored array (restoreSessionMessage is 1:1). A delta
  // merges into the existing registry; a full read rebuilds it.
  if (pageIndexes) {
    const registry = durableIndexesBySession.get(sessionId) ?? new Map<string, number>();
    // Register the DURABLE position (pageIndexes), not the position within
    // this delta subset — a subset's local positions would corrupt every
    // later weave anchor.
    restoredRaw.forEach((message, index) => registry.set(message.id, pageIndexes[index]));
    durableIndexesBySession.set(sessionId, registry);
  } else {
    registerWorkerDurableIndexes(sessionId, restoredRaw);
  }
  // The notice filter removes records, so the indexes must be filtered in
  // parallel to stay aligned with the array handed to the merge.
  const restored: ChatTimelineMessage[] = [];
  const restoredIndexes: number[] = [];
  restoredRaw.forEach((message, index) => {
    if (isModeSwitchNotice(message)) return;
    restored.push(message);
    if (pageIndexes) restoredIndexes.push(pageIndexes[index]);
  });
  const durable = restored.length > 0
    ? await hydrateSessionImageAttachments(sessionId, restored)
    : restored;
  if (store.getState().sessionId !== sessionId || (store.getState().sessionRevision ?? 0) > revision) return;
  const merged = mergeWorkerTranscriptIncrementally({
    held: store.getState().messages,
    durable,
    liveMessageIds: liveWorkerStreamMessageIds(store, sessionId),
    ...(pageIndexes ? { durableIndexes: restoredIndexes } : {}),
    ...(pageIndexes
      ? { knownIndexes: durableIndexesBySession.get(sessionId) }
      : {}),
  });
  const current = store.getState();
  const workspaceRoot = meta.workspaceRoot ?? null;
  const workspaceSelection = workspaceSelectionFromSession({
    workspaceSelection: meta.workspaceSelection,
    workspaceRoot: meta.workspaceRoot,
  });
  const activeTakeoverRunId = meta.activeTakeoverRunId ?? null;
  // A no-op convergence must not churn subscribers: skip the write when the
  // merge returned the held array and every metadata field already matches.
  if (
    merged === current.messages
    && current.sessionRevision === revision
    && current.workspaceRoot === workspaceRoot
    && current.workspaceSelection === workspaceSelection
    && current.activeTakeoverRunId === activeTakeoverRunId
  ) {
    return;
  }
  store.setState((state) => state.sessionId === sessionId
    ? {
        messages: merged,
        sessionRevision: revision,
        sessionUpdatedAt: meta.updatedAt,
        // Backend-owned workspace custody can change outside this renderer
        // store (takeover/complete/discard); adopt it with the transcript.
        workspaceRoot,
        workspaceSelection,
        activeTakeoverRunId,
      }
    : state);
}
