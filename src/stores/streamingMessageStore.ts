import { create } from "zustand";

type StreamingListener = () => void;
type ReasoningProgressListener = (messageId: string, snippets: string[]) => void;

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

interface StreamingMessageStore {
  activeMessageId: string | null;
  content: string;
  reasoningContent: string;
  status: "idle" | "streaming" | "stopped";
  // High-water mark of `content` already moved into tool-timeline `progress`
  // items. Everything before it is display/session narration and must NOT enter
  // model-facing history; everything after it is the curated final answer.
  flushedContentLength: number;
  flushedReasoningLength: number;
  startStream: (messageId: string) => void;
  appendContent: (token: string) => void;
  appendReasoning: (token: string) => void;
  notify: (messageId: string, content: string, reasoningContent?: string) => void;
  getProvider: (messageId: string) => StreamingMessageProvider;
  // Move all not-yet-flushed prose into a returned segment (for a progress
  // item) and advance the watermark. Returns "" when there is nothing new.
  commitProgressFlush: () => string;
  commitReasoningProgressFlush: () => string[];
  // Content after the last flush = the model-facing curated answer.
  modelFacingContent: () => string;
  stopStream: () => void;
  clearStream: () => void;
}

let activeContent = "";
let activeReasoningContent = "";
let displayedContent = "";
let displayedReasoningContent = "";
let stableContent = "";
let tailContent = "";
let tailChunks: StreamTailChunk[] = [];
let nextChunkId = 0;
let visualFramePending = false;
let visualFrameHandle: number | null = null;
const listenersByMessage = new Map<string, Set<StreamingListener>>();
const reasoningProgressListeners = new Set<ReasoningProgressListener>();
const MAX_RECENT_TAIL_CHUNKS = 8;
const MAX_REASONING_PROGRESS_ROWS = 24;
let reasoningProgressSeen = new Set<string>();
let reasoningProgressRowCount = 0;

function unflushedContent(): string {
  const { flushedContentLength } = useStreamingMessageStore.getState();
  return activeContent.slice(flushedContentLength);
}

function unflushedReasoning(): string {
  const { flushedReasoningLength } = useStreamingMessageStore.getState();
  return activeReasoningContent.slice(flushedReasoningLength);
}

function normalizeReasoningProgress(line: string): string {
  return line.toLowerCase().replace(/[^\p{L}\p{N}]+/gu, " ").trim();
}

export function safeReasoningProgressSnippets(reasoning: string): string[] {
  const lines = reasoning
    .replace(/<\/?think>/gi, "\n")
    .split(/\r?\n/)
    .map((line) => line.trim())
    .filter(Boolean)
    .filter((line) => !/^<\/?think>$/i.test(line))
    .filter((line) => !/^(thinking|reasoning)\s*:?\s*$/i.test(line));
  return lines
    .filter((line) => {
      if (line.length > 180) return false;
      if (line.split(/\s+/).length > 18) return false;
      if (!/[.!?]$/.test(line)) return false;
      if (/\b(private|hidden|chain[-\s]?of[-\s]?thought|internal reasoning)\b/i.test(line)) return false;
      return /^(need|inspect|read|search|check|verify|run|look|open|list|find|use)\b/i.test(line);
    })
    .map((line) => line.replace(/\s+/g, " ").trim());
}

export function interToolProgressFromReasoning(reasoning: string): string {
  return safeReasoningProgressSnippets(reasoning).slice(-3).join("\n");
}

function consumeReasoningProgressSnippets(): string[] {
  const segment = unflushedReasoning();
  if (!segment) return [];
  const snippets: string[] = [];
  for (const snippet of safeReasoningProgressSnippets(segment)) {
    if (reasoningProgressRowCount >= MAX_REASONING_PROGRESS_ROWS) break;
    const normalized = normalizeReasoningProgress(snippet);
    if (!normalized || reasoningProgressSeen.has(normalized)) continue;
    reasoningProgressSeen.add(normalized);
    reasoningProgressRowCount += 1;
    snippets.push(snippet);
  }
  if (snippets.length > 0 || segment.includes("\n")) {
    useStreamingMessageStore.setState({ flushedReasoningLength: activeReasoningContent.length });
  }
  return snippets;
}

function emitReasoningProgress(messageId: string): void {
  if (reasoningProgressListeners.size === 0) return;
  const snippets = useStreamingMessageStore.getState().commitReasoningProgressFlush();
  if (snippets.length === 0) return;
  for (const listener of [...reasoningProgressListeners]) listener(messageId, snippets);
}

export function subscribeReasoningProgress(listener: ReasoningProgressListener): () => void {
  reasoningProgressListeners.add(listener);
  return () => reasoningProgressListeners.delete(listener);
}

function emitMessage(messageId: string): void {
  const listeners = listenersByMessage.get(messageId);
  if (!listeners) return;
  for (const listener of [...listeners]) listener();
}

function cancelVisualFrame(): void {
  if (
    visualFramePending &&
    visualFrameHandle !== null &&
    typeof globalThis.cancelAnimationFrame === "function"
  ) {
    globalThis.cancelAnimationFrame(visualFrameHandle);
  }
  visualFramePending = false;
  visualFrameHandle = null;
}

function rebuildVisualContent(nextContent: string, animate: boolean): void {
  const appended = nextContent.startsWith(displayedContent)
    ? nextContent.slice(displayedContent.length)
    : null;

  if (appended === null) {
    stableContent = "";
    tailContent = nextContent;
    tailChunks = nextContent
      ? [{ id: ++nextChunkId, text: nextContent, enter: false }]
      : [];
    displayedContent = nextContent;
    return;
  }
  if (!appended) return;

  tailContent += appended;
  tailChunks = [
    ...tailChunks,
    { id: ++nextChunkId, text: appended, enter: animate },
  ];
  const boundaryIndex = tailContent.lastIndexOf("\n\n");
  if (boundaryIndex !== -1) {
    stableContent += tailContent.slice(0, boundaryIndex + 2);
    const remainder = tailContent.slice(boundaryIndex + 2);
    tailContent = remainder;
    tailChunks = remainder
      ? [{ id: ++nextChunkId, text: remainder, enter: false }]
      : [];
  } else if (tailChunks.length > MAX_RECENT_TAIL_CHUNKS + 1) {
    const recent = tailChunks.slice(-MAX_RECENT_TAIL_CHUNKS);
    const settled = tailChunks
      .slice(0, -MAX_RECENT_TAIL_CHUNKS)
      .map((chunk) => chunk.text)
      .join("");
    tailChunks = [
      { id: -1, text: settled, enter: false },
      ...recent,
    ];
  }
  displayedContent = nextContent;
}

function flushVisualState(animate = true): void {
  const activeMessageId = useStreamingMessageStore.getState().activeMessageId;
  if (!activeMessageId) return;
  const nextContent = unflushedContent();
  const contentChanged = nextContent !== displayedContent;
  const reasoningChanged = activeReasoningContent !== displayedReasoningContent;
  if (!contentChanged && !reasoningChanged) return;

  if (contentChanged) rebuildVisualContent(nextContent, animate);
  displayedReasoningContent = activeReasoningContent;
  emitMessage(activeMessageId);
}

function scheduleVisualFlush(): void {
  if (visualFramePending) return;
  if (typeof globalThis.requestAnimationFrame !== "function") {
    flushVisualState();
    return;
  }

  visualFramePending = true;
  visualFrameHandle = globalThis.requestAnimationFrame(() => {
    visualFramePending = false;
    visualFrameHandle = null;
    flushVisualState();
  });
}

function resetVisualState(): void {
  displayedContent = "";
  displayedReasoningContent = "";
  stableContent = "";
  tailContent = "";
  tailChunks = [];
  nextChunkId = 0;
}

export function notifyStreamingMessage(
  messageId: string,
  content: string,
  reasoningContent = activeReasoningContent,
): void {
  const activeMessageId = useStreamingMessageStore.getState().activeMessageId;
  if (activeMessageId !== messageId) return;
  const previousReasoningContent = activeReasoningContent;
  activeContent = content;
  activeReasoningContent = reasoningContent;
  scheduleVisualFlush();
  if (activeReasoningContent !== previousReasoningContent) emitReasoningProgress(messageId);
}

export function getStreamingMessageProvider(messageId: string): StreamingMessageProvider {
  return {
    getContent: () =>
      useStreamingMessageStore.getState().activeMessageId === messageId ? displayedContent : "",
    getStableContent: () =>
      useStreamingMessageStore.getState().activeMessageId === messageId ? stableContent : "",
    getTailChunks: () =>
      useStreamingMessageStore.getState().activeMessageId === messageId ? tailChunks : [],
    // Reasoning is read live (not via the RAF-lagged display copy): it is plain
    // text in a collapsible, so it needs no content-animation batching, and the
    // display copy goes stale whenever the visual frame is cancelled (tool call
    // with prose) or never scheduled (idle between tool calls). Mirrors the
    // Electron build, which reads reasoning straight from a ref.
    getReasoningContent: () =>
      useStreamingMessageStore.getState().activeMessageId === messageId ? activeReasoningContent : "",
    getSnapshot: () =>
      useStreamingMessageStore.getState().activeMessageId === messageId ? displayedContent : "",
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
    cancelVisualFrame();
    activeContent = "";
    activeReasoningContent = "";
    reasoningProgressSeen = new Set<string>();
    reasoningProgressRowCount = 0;
    resetVisualState();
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
  appendContent: (token) => {
    const activeMessageId = get().activeMessageId;
    if (!activeMessageId) return;
    notifyStreamingMessage(activeMessageId, activeContent + token);
  },
  appendReasoning: (token) => {
    const activeMessageId = get().activeMessageId;
    if (!activeMessageId) return;
    notifyStreamingMessage(activeMessageId, activeContent, activeReasoningContent + token);
  },
  notify: notifyStreamingMessage,
  getProvider: getStreamingMessageProvider,
  commitProgressFlush: () => {
    const { activeMessageId, flushedContentLength } = get();
    const visibleProse = activeContent.slice(flushedContentLength);
    const reasoningProse = interToolProgressFromReasoning(unflushedReasoning());
    if (!visibleProse && !reasoningProse) return "";
    const prose = visibleProse || reasoningProse;
    set({
      flushedContentLength: activeContent.length,
      flushedReasoningLength: activeReasoningContent.length,
    });
    cancelVisualFrame();
    displayedContent = "";
    stableContent = "";
    tailContent = "";
    tailChunks = [];
    if (activeMessageId) emitMessage(activeMessageId);
    return prose;
  },
  commitReasoningProgressFlush: consumeReasoningProgressSnippets,
  modelFacingContent: () => {
    return unflushedContent();
  },
  stopStream: () => {
    cancelVisualFrame();
    flushVisualState();
    set({
      content: unflushedContent(),
      reasoningContent: activeReasoningContent,
      status: "stopped",
    });
  },
  clearStream: () => {
    const messageId = get().activeMessageId;
    cancelVisualFrame();
    activeContent = "";
    activeReasoningContent = "";
    reasoningProgressSeen = new Set<string>();
    reasoningProgressRowCount = 0;
    resetVisualState();
    set({
      activeMessageId: null,
      content: "",
      reasoningContent: "",
      status: "idle",
      flushedContentLength: 0,
      flushedReasoningLength: 0,
    });
    if (messageId) emitMessage(messageId);
  },
}));

/**
 * Decide the final, model-facing assistant content at stream end.
 *
 * When prose was flushed into the timeline (`hadFlush`), the curated answer is
 * the post-flush slice only — pre-tool narration lives in `progress` items and
 * must never re-enter model history, even if the post-flush answer is empty.
 * When nothing was flushed, fall back to the run content as before.
 */
export function finalAssistantContent(
  modelFacingContent: string,
  hadFlush: boolean,
  runContent: string,
): string {
  return hadFlush ? modelFacingContent : modelFacingContent || runContent;
}
