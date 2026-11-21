import { create } from "zustand";
import {
  clearUiStreamActivity,
  recordUiStreamActivity,
  recordUiStreamStarted,
  recordUiStreamStopped,
} from "../diagnostics/uiLagFlightRecorder";

type StreamingListener = () => void;

export interface StreamTailChunk {
  id: number;
  text: string;
  enter: boolean;
}

export interface StreamingMessageProvider {
  getContent: () => string;
  getStableContent: () => string;
  getTailChunks: () => StreamTailChunk[];
  getReasoningContent: () => string;
  getSnapshot: () => string;
  subscribe: (listener: StreamingListener) => () => void;
}

interface StreamRecord {
  activeContent: string;
  activeReasoningContent: string;
  /** UI-only boundaries; recovery commits are independent. */
  presentedContentLength: number;
  presentedReasoningLength: number;
  tokenPhase: "content" | "reasoning" | null;
  displayedContent: string;
  displayedReasoningContent: string;
  stableContent: string;
  tailContent: string;
  tailChunks: StreamTailChunk[];
  nextChunkId: number;
  visualFramePending: boolean;
  visualFrameHandle: number | null;
  flushedContentLength: number;
  flushedReasoningLength: number;
  /**
   * Transport-recovery commit boundary for reasoning. Unlike
   * `flushedReasoningLength` — which the live reasoning-progress subscriber
   * advances on every emitted snippet or newline, i.e. presentation-level
   * consumption of the CURRENT pass — this advances only in
   * `commitProgressFlush`, the tool-boundary commit of a completed prior
   * round. Recovery rewinds reasoning to this, never to the presentation
   * watermark, so reasoning emitted by an abandoned pass cannot survive as
   * committed state.
   */
  committedReasoningLength: number;
  status: "idle" | "streaming" | "stopped";
}

interface StreamingMessageStore {
  /** The stream currently attached to the visible chat view. */
  activeMessageId: string | null;
  /** Mirrors the active record for existing consumers and diagnostics. */
  content: string;
  reasoningContent: string;
  status: "idle" | "streaming" | "stopped";
  flushedContentLength: number;
  flushedReasoningLength: number;
  startStream: (messageId: string) => void;
  /** Attach the visible view to an existing stream without resetting it. */
  activateStream: (messageId: string) => boolean;
  hasStream: (messageId: string) => boolean;
  getStreamSnapshot: (messageId: string) => {
    content: string;
    reasoningContent: string;
    flushedContentLength: number;
    flushedReasoningLength: number;
    committedReasoningLength: number;
    presentedContentLength: number;
  } | null;
  appendContent: (token: string) => void;
  appendReasoning: (token: string) => void;
  notify: (messageId: string, content: string, reasoningContent?: string) => void;
  getProvider: (messageId: string) => StreamingMessageProvider;
  commitProgressFlush: (messageId?: string) => string;
  modelFacingContent: (messageId?: string) => string;
  /** Unpinned visible tail, while modelFacingContent retains the full round. */
  presentationContent: (messageId?: string) => string;
  /**
   * Mid-stream transport recovery: rewind the stream to the last committed
   * progress boundary. Everything streamed after the most recent
   * `commitProgressFlush` belonged to a pass the backend abandoned, so the
   * uncommitted suffix (content and reasoning) is discarded — but the
   * committed pre-tool prose, the flush watermarks, and the reasoning-progress
   * dedup state are all preserved. The regenerated pass then streams into the
   * rewound record, so `modelFacingContent` contains exactly that answer.
   */
  resetToCommittedBoundary: (messageId?: string) => void;
  stopStream: (messageId?: string) => void;
  clearStream: (messageId?: string) => void;
}

const streams = new Map<string, StreamRecord>();
const listenersByMessage = new Map<string, Set<StreamingListener>>();
export type StreamPresentationEvent =
  | { kind: "narration"; messageId: string; content: string }
  | { kind: "commit" | "reset"; messageId: string };
const presentationListeners = new Set<(event: StreamPresentationEvent) => void>();

export function subscribeStreamPresentation(listener: (event: StreamPresentationEvent) => void): () => void {
  presentationListeners.add(listener);
  return () => presentationListeners.delete(listener);
}

function emitPresentation(event: StreamPresentationEvent): void {
  for (const listener of [...presentationListeners]) listener(event);
}
const MAX_RECENT_TAIL_CHUNKS = 8;

function createRecord(): StreamRecord {
  return {
    activeContent: "",
    activeReasoningContent: "",
    presentedContentLength: 0,
    presentedReasoningLength: 0,
    tokenPhase: null,
    displayedContent: "",
    displayedReasoningContent: "",
    stableContent: "",
    tailContent: "",
    tailChunks: [],
    nextChunkId: 0,
    visualFramePending: false,
    visualFrameHandle: null,
    flushedContentLength: 0,
    flushedReasoningLength: 0,
    committedReasoningLength: 0,
    status: "idle",
  };
}

function recordFor(messageId: string): StreamRecord | undefined {
  return streams.get(messageId);
}

function activeRecord(): [string, StreamRecord] | null {
  const messageId = useStreamingMessageStore.getState().activeMessageId;
  if (!messageId) return null;
  const record = recordFor(messageId);
  return record ? [messageId, record] : null;
}

function syncActiveState(messageId: string): void {
  const record = recordFor(messageId);
  if (!record || useStreamingMessageStore.getState().activeMessageId !== messageId) return;
  useStreamingMessageStore.setState({
    content: record.activeContent,
    reasoningContent: record.activeReasoningContent,
    status: record.status,
    flushedContentLength: record.flushedContentLength,
    flushedReasoningLength: record.flushedReasoningLength,
  });
}

function cancelVisualFrame(record: StreamRecord): void {
  if (
    record.visualFramePending &&
    record.visualFrameHandle !== null &&
    typeof globalThis.cancelAnimationFrame === "function"
  ) {
    globalThis.cancelAnimationFrame(record.visualFrameHandle);
  }
  record.visualFramePending = false;
  record.visualFrameHandle = null;
}

function emitMessage(messageId: string): void {
  const listeners = listenersByMessage.get(messageId);
  if (!listeners) return;
  for (const listener of [...listeners]) listener();
}

/**
 * Receives the whole of the current round's reasoning every time it changes,
 * never a delta. The timeline rewrites its open row from it, so a transport
 * rewind that shortens the round shortens the row by the same act — there is no
 * ledger of what was already shown to keep in step.
 *
 * `closed` separates the two ways a round can empty. Ending it keeps the row
 * and stops writing to it; rewinding it takes the row away, because that
 * thinking never happened as far as the turn is concerned.
 */
type ReasoningStreamListener = (
  messageId: string,
  roundReasoning: string,
  closed: boolean,
) => void;

const reasoningStreamListeners = new Set<ReasoningStreamListener>();

export function subscribeReasoningStream(listener: ReasoningStreamListener): () => void {
  reasoningStreamListeners.add(listener);
  return () => reasoningStreamListeners.delete(listener);
}

function emitReasoningStream(messageId: string, closed = false): void {
  if (reasoningStreamListeners.size === 0) return;
  const record = recordFor(messageId);
  if (!record) return;
  const round = record.activeReasoningContent.slice(
    Math.max(record.committedReasoningLength, record.presentedReasoningLength),
  );
  for (const listener of [...reasoningStreamListeners]) listener(messageId, round, closed);
}

function rebuildVisualContent(record: StreamRecord, nextContent: string, animate: boolean): void {
  const appended = nextContent.startsWith(record.displayedContent)
    ? nextContent.slice(record.displayedContent.length)
    : null;

  if (appended === null) {
    record.stableContent = "";
    record.tailContent = nextContent;
    record.tailChunks = nextContent
      ? [{ id: ++record.nextChunkId, text: nextContent, enter: false }]
      : [];
    record.displayedContent = nextContent;
    return;
  }
  if (!appended) return;

  record.tailContent += appended;
  record.tailChunks = [
    ...record.tailChunks,
    { id: ++record.nextChunkId, text: appended, enter: animate },
  ];
  const boundaryIndex = record.tailContent.lastIndexOf("\n\n");
  if (boundaryIndex !== -1) {
    record.stableContent += record.tailContent.slice(0, boundaryIndex + 2);
    const remainder = record.tailContent.slice(boundaryIndex + 2);
    record.tailContent = remainder;
    record.tailChunks = remainder
      ? [{ id: ++record.nextChunkId, text: remainder, enter: false }]
      : [];
  } else if (record.tailChunks.length > MAX_RECENT_TAIL_CHUNKS + 1) {
    const recent = record.tailChunks.slice(-MAX_RECENT_TAIL_CHUNKS);
    const settled = record.tailChunks
      .slice(0, -MAX_RECENT_TAIL_CHUNKS)
      .map((chunk) => chunk.text)
      .join("");
    record.tailChunks = [{ id: -1, text: settled, enter: false }, ...recent];
  }
  record.displayedContent = nextContent;
}

function flushVisualState(messageId: string, animate = true): void {
  const record = recordFor(messageId);
  if (!record) return;
  const nextContent = record.activeContent.slice(
    Math.max(record.flushedContentLength, record.presentedContentLength),
  );
  const contentChanged = nextContent !== record.displayedContent;
  const reasoningChanged = record.activeReasoningContent !== record.displayedReasoningContent;
  if (!contentChanged && !reasoningChanged) return;
  recordUiStreamActivity("visualFlush");

  if (contentChanged) rebuildVisualContent(record, nextContent, animate);
  record.displayedReasoningContent = record.activeReasoningContent;
  syncActiveState(messageId);
  emitMessage(messageId);
}

function scheduleVisualFlush(messageId: string): void {
  const record = recordFor(messageId);
  if (!record || record.visualFramePending) return;
  if (typeof globalThis.requestAnimationFrame !== "function") {
    flushVisualState(messageId);
    return;
  }

  record.visualFramePending = true;
  record.visualFrameHandle = globalThis.requestAnimationFrame(() => {
    record.visualFramePending = false;
    record.visualFrameHandle = null;
    flushVisualState(messageId);
  });
}

export function notifyStreamingMessage(
  messageId: string,
  content: string,
  reasoningContent?: string,
  incomingPhase?: "content" | "reasoning",
): void {
  const record = recordFor(messageId);
  if (!record) return;
  // A model can alternate prose and reasoning within one tool round. Pin the
  // preceding visible segment in arrival order *before* accepting this token,
  // but do not advance the transport-recovery commit boundary.
  if (incomingPhase && record.tokenPhase && incomingPhase !== record.tokenPhase) {
    if (record.tokenPhase === "reasoning") {
      record.presentedReasoningLength = record.activeReasoningContent.length;
      emitReasoningStream(messageId, true);
    } else {
      const prose = record.activeContent.slice(
        Math.max(record.flushedContentLength, record.presentedContentLength),
      );
      record.presentedContentLength = record.activeContent.length;
      if (prose) {
        emitPresentation({ kind: "narration", messageId, content: prose });
        cancelVisualFrame(record);
        flushVisualState(messageId, false);
      }
    }
  }
  if (incomingPhase) record.tokenPhase = incomingPhase;
  const previousReasoning = record.activeReasoningContent;
  record.activeContent = content;
  record.activeReasoningContent = reasoningContent ?? record.activeReasoningContent;
  record.status = "streaming";
  recordUiStreamActivity("notify");
  // Straight through to the timeline, not batched with the visual frame: the
  // row is where this reasoning lives, so it has to grow as the tokens land.
  if (record.activeReasoningContent !== previousReasoning) {
    recordUiStreamActivity("reasoningEmit");
    emitReasoningStream(messageId);
  }
  // The mirrored store fields are write-only for rendering: nothing subscribes to
  // this store with a selector, and every getState() consumer reads the record
  // through recordFor() instead. So the mirror only has to be correct when
  // someone looks, not on every token -- let the rAF-batched flush carry it, the
  // same tick that publishes the visual state. commitProgressFlush and stopStream
  // sync it directly, so the watermark and terminal states stay exact.
  scheduleVisualFlush(messageId);
}

export function getStreamingMessageProvider(messageId: string): StreamingMessageProvider {
  return {
    getContent: () => recordFor(messageId)?.displayedContent ?? "",
    getStableContent: () => recordFor(messageId)?.stableContent ?? "",
    getTailChunks: () => recordFor(messageId)?.tailChunks ?? [],
    getReasoningContent: () => recordFor(messageId)?.activeReasoningContent ?? "",
    getSnapshot: () => recordFor(messageId)?.displayedContent ?? "",
    subscribe: (listener) => {
      const listeners = listenersByMessage.get(messageId) ?? new Set<StreamingListener>();
      listeners.add(listener);
      listenersByMessage.set(messageId, listeners);
      return () => {
        listeners.delete(listener);
        if (listeners.size === 0) listenersByMessage.delete(messageId);
      };
    },
  };
}

export const useStreamingMessageStore = create<StreamingMessageStore>((set, get) => ({
  activeMessageId: null,
  content: "",
  reasoningContent: "",
  status: "idle",
  flushedContentLength: 0,
  flushedReasoningLength: 0,
  startStream: (messageId) => {
    const previous = recordFor(messageId);
    if (previous) {
      cancelVisualFrame(previous);
      emitPresentation({ kind: "commit", messageId });
    }
    const record = createRecord();
    record.status = "streaming";
    streams.set(messageId, record);
    recordUiStreamStarted(messageId);
    set({
      activeMessageId: messageId,
      content: "",
      reasoningContent: "",
      status: "streaming",
      flushedContentLength: 0,
      flushedReasoningLength: 0,
    });
    emitMessage(messageId);
  },
  activateStream: (messageId) => {
    const record = recordFor(messageId);
    if (!record) return false;
    set({
      activeMessageId: messageId,
      content: record.activeContent,
      reasoningContent: record.activeReasoningContent,
      status: record.status,
      flushedContentLength: record.flushedContentLength,
      flushedReasoningLength: record.flushedReasoningLength,
    });
    emitMessage(messageId);
    return true;
  },
  hasStream: (messageId) => streams.has(messageId),
  getStreamSnapshot: (messageId) => {
    const record = recordFor(messageId);
    if (!record) return null;
    return {
      content: record.activeContent,
      reasoningContent: record.activeReasoningContent,
      flushedContentLength: record.flushedContentLength,
      flushedReasoningLength: record.flushedReasoningLength,
      committedReasoningLength: record.committedReasoningLength,
      presentedContentLength: record.presentedContentLength,
    };
  },
  appendContent: (token) => {
    const active = activeRecord();
    if (!active) return;
    const [messageId, record] = active;
    notifyStreamingMessage(messageId, record.activeContent + token, record.activeReasoningContent, "content");
  },
  appendReasoning: (token) => {
    const active = activeRecord();
    if (!active) return;
    const [messageId, record] = active;
    notifyStreamingMessage(messageId, record.activeContent, record.activeReasoningContent + token, "reasoning");
  },
  notify: notifyStreamingMessage,
  getProvider: getStreamingMessageProvider,
  commitProgressFlush: (messageId = get().activeMessageId ?? "") => {
    const record = recordFor(messageId);
    if (!record) return "";
    const visibleProse = record.activeContent.slice(
      Math.max(record.flushedContentLength, record.presentedContentLength),
    );
    // The tool boundary ends the round. Its reasoning is already on the
    // timeline — it was written there as it streamed — so nothing is carried
    // across here; the watermark simply moves past it, and the next token
    // begins the next round's row.
    const hadRoundReasoning =
      record.activeReasoningContent.length > record.committedReasoningLength;
    record.flushedContentLength = record.activeContent.length;
    record.flushedReasoningLength = record.activeReasoningContent.length;
    record.committedReasoningLength = record.activeReasoningContent.length;
    record.presentedContentLength = record.flushedContentLength;
    record.presentedReasoningLength = record.committedReasoningLength;
    // The round is over. Its row stays exactly as it was written; the next
    // token starts a new one.
    emitReasoningStream(messageId, true);
    emitPresentation({ kind: "commit", messageId });
    if (!visibleProse && !hadRoundReasoning) return "";
    const prose = visibleProse;
    cancelVisualFrame(record);
    record.displayedContent = "";
    record.displayedReasoningContent = "";
    record.stableContent = "";
    record.tailContent = "";
    record.tailChunks = [];
    syncActiveState(messageId);
    emitMessage(messageId);
    return prose;
  },
  modelFacingContent: (messageId = get().activeMessageId ?? "") => {
    const record = recordFor(messageId);
    return record ? record.activeContent.slice(record.flushedContentLength) : "";
  },
  presentationContent: (messageId = get().activeMessageId ?? "") => {
    const record = recordFor(messageId);
    return record ? record.activeContent.slice(
      Math.max(record.flushedContentLength, record.presentedContentLength),
    ) : "";
  },
  resetToCommittedBoundary: (messageId = get().activeMessageId ?? "") => {
    const record = recordFor(messageId);
    if (!record) return;
    cancelVisualFrame(record);
    // Content: the flushed watermark IS the commit boundary (only
    // commitProgressFlush advances it), so the committed prefix is exactly
    // [0, flushedContentLength).
    record.activeContent = record.activeContent.slice(0, record.flushedContentLength);
    // Reasoning: flushedReasoningLength is a PRESENTATION watermark — the live
    // reasoning-progress subscriber advances it on every emitted snippet or
    // newline from the CURRENT pass. Rewinding to it would preserve abandoned
    // reasoning as if committed. The true commit boundary is
    // committedReasoningLength, advanced only at completed tool rounds.
    record.activeReasoningContent = record.activeReasoningContent.slice(
      0,
      record.committedReasoningLength,
    );
    record.flushedReasoningLength = Math.min(
      record.flushedReasoningLength,
      record.committedReasoningLength,
    );
    record.presentedContentLength = record.flushedContentLength;
    record.presentedReasoningLength = record.committedReasoningLength;
    record.tokenPhase = null;
    // Retract all provisional rows created after the last genuine tool
    // boundary, even if earlier phase switches had already closed them.
    emitPresentation({ kind: "reset", messageId });
    // The presentation subscriber retracts provisional rows from this pass.
    // The reasoning subscriber separately shrinks any currently open row.
    // Older committed rounds remain intact, and the abandoned reasoning is
    // retained only in the backend's interrupted-pass recovery evidence.
    // Same visual contract as commitProgressFlush: the surface renders only
    // the unflushed current-pass segment, which is now empty.
    record.displayedContent = "";
    record.displayedReasoningContent = "";
    record.stableContent = "";
    record.tailContent = "";
    record.tailChunks = [];
    record.status = "streaming";
    syncActiveState(messageId);
    emitMessage(messageId);
    emitReasoningStream(messageId);
  },
  stopStream: (messageId = get().activeMessageId ?? "") => {
    const record = recordFor(messageId);
    if (!record) return;
    cancelVisualFrame(record);
    flushVisualState(messageId, false);
    record.status = "stopped";
    emitPresentation({ kind: "commit", messageId });
    recordUiStreamStopped(messageId);
    syncActiveState(messageId);
  },
  clearStream: (messageId) => {
    if (messageId) {
      const record = recordFor(messageId);
      if (record) cancelVisualFrame(record);
      emitPresentation({ kind: "commit", messageId });
      streams.delete(messageId);
      recordUiStreamStopped(messageId);
      if (get().activeMessageId === messageId) {
        set({
          activeMessageId: null,
          content: "",
          reasoningContent: "",
          status: "idle",
          flushedContentLength: 0,
          flushedReasoningLength: 0,
        });
      }
      emitMessage(messageId);
      return;
    }
    for (const [id, record] of streams) {
      cancelVisualFrame(record);
      emitPresentation({ kind: "commit", messageId: id });
    }
    streams.clear();
    clearUiStreamActivity();
    set({
      activeMessageId: null,
      content: "",
      reasoningContent: "",
      status: "idle",
      flushedContentLength: 0,
      flushedReasoningLength: 0,
    });
  },
}));

/**
 * Decide the final, model-facing assistant content at stream end.
 *
 * When prose was flushed into the timeline (`hadFlush`), the curated answer is
 * the post-flush slice only — pre-tool narration lives in `progress` items and
 * must not re-enter model history, even if the post-flush answer is empty.
 * When nothing was flushed, fall back to the run content as before.
 */
export function finalAssistantContent(
  modelFacingContent: string,
  hadFlush: boolean,
  runContent: string,
): string {
  return hadFlush ? modelFacingContent : modelFacingContent || runContent;
}
