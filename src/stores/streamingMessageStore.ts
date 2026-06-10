import { create } from "zustand";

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
  // Move all not-yet-flushed prose into a returned segment (for a progress
  // item) and advance the watermark. Returns "" when there is nothing new.
  commitProgressFlush: () => string;
  // Content after the last flush = the model-facing curated answer.
  modelFacingContent: () => string;
  stopStream: () => void;
  clearStream: () => void;
}

export const useStreamingMessageStore = create<StreamingMessageStore>((set, get) => ({
  activeMessageId: null,
  content: "",
  reasoningContent: "",
  status: "idle",
  flushedContentLength: 0,
  startStream: (messageId) =>
    set({
      activeMessageId: messageId,
      content: "",
      reasoningContent: "",
      status: "streaming",
      flushedContentLength: 0,
    }),
  appendContent: (token) => set((state) => ({ content: state.content + token })),
  appendReasoning: (token) => set((state) => ({ reasoningContent: state.reasoningContent + token })),
  commitProgressFlush: () => {
    const { content, flushedContentLength } = get();
    if (content.length <= flushedContentLength) return "";
    const prose = content.slice(flushedContentLength);
    set({ flushedContentLength: content.length });
    return prose;
  },
  modelFacingContent: () => {
    const { content, flushedContentLength } = get();
    return content.slice(flushedContentLength);
  },
  stopStream: () => set({ status: "stopped" }),
  clearStream: () =>
    set({
      activeMessageId: null,
      content: "",
      reasoningContent: "",
      status: "idle",
      flushedContentLength: 0,
    }),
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
