import { create } from "zustand";

type StreamingListener = () => void;

export interface StreamingMessageProvider {
  getContent: () => string;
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
  startStream: (messageId: string) => void;
  appendContent: (token: string) => void;
  appendReasoning: (token: string) => void;
  notify: (messageId: string, content: string, reasoningContent?: string) => void;
  getProvider: (messageId: string) => StreamingMessageProvider;
  // Move all not-yet-flushed prose into a returned segment (for a progress
  // item) and advance the watermark. Returns "" when there is nothing new.
  commitProgressFlush: () => string;
  // Content after the last flush = the model-facing curated answer.
  modelFacingContent: () => string;
  stopStream: () => void;
  clearStream: () => void;
}

let activeContent = "";
let activeReasoningContent = "";
const listenersByMessage = new Map<string, Set<StreamingListener>>();

function unflushedContent(): string {
  const { flushedContentLength } = useStreamingMessageStore.getState();
  return activeContent.slice(flushedContentLength);
}

function emitMessage(messageId: string): void {
  const listeners = listenersByMessage.get(messageId);
  if (!listeners) return;
  for (const listener of [...listeners]) listener();
}

export function notifyStreamingMessage(
  messageId: string,
  content: string,
  reasoningContent = activeReasoningContent,
): void {
  const activeMessageId = useStreamingMessageStore.getState().activeMessageId;
  if (activeMessageId !== messageId) return;
  activeContent = content;
  activeReasoningContent = reasoningContent;
  emitMessage(messageId);
}

export function getStreamingMessageProvider(messageId: string): StreamingMessageProvider {
  return {
    getContent: () =>
      useStreamingMessageStore.getState().activeMessageId === messageId ? unflushedContent() : "",
    getReasoningContent: () =>
      useStreamingMessageStore.getState().activeMessageId === messageId ? activeReasoningContent : "",
    getSnapshot: () =>
      useStreamingMessageStore.getState().activeMessageId === messageId ? unflushedContent() : "",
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
  startStream: (messageId) => {
    activeContent = "";
    activeReasoningContent = "";
    set({
      activeMessageId: messageId,
      content: "",
      reasoningContent: "",
      status: "streaming",
      flushedContentLength: 0,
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
    if (activeContent.length <= flushedContentLength) return "";
    const prose = activeContent.slice(flushedContentLength);
    set({ flushedContentLength: activeContent.length });
    if (activeMessageId) emitMessage(activeMessageId);
    return prose;
  },
  modelFacingContent: () => {
    return unflushedContent();
  },
  stopStream: () =>
    set({
      content: unflushedContent(),
      reasoningContent: activeReasoningContent,
      status: "stopped",
    }),
  clearStream: () => {
    const messageId = get().activeMessageId;
    activeContent = "";
    activeReasoningContent = "";
    set({
      activeMessageId: null,
      content: "",
      reasoningContent: "",
      status: "idle",
      flushedContentLength: 0,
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
