import { create } from "zustand";

interface StreamingMessageStore {
  activeMessageId: string | null;
  content: string;
  reasoningContent: string;
  status: "idle" | "streaming" | "stopped";
  startStream: (messageId: string) => void;
  appendContent: (token: string) => void;
  appendReasoning: (token: string) => void;
  stopStream: () => void;
  clearStream: () => void;
}

export const useStreamingMessageStore = create<StreamingMessageStore>((set) => ({
  activeMessageId: null,
  content: "",
  reasoningContent: "",
  status: "idle",
  startStream: (messageId) => 
    set({ activeMessageId: messageId, content: "", reasoningContent: "", status: "streaming" }),
  appendContent: (token) => 
    set((state) => ({ content: state.content + token })),
  appendReasoning: (token) => 
    set((state) => ({ reasoningContent: state.reasoningContent + token })),
  stopStream: () => 
    set({ status: "stopped" }),
  clearStream: () => 
    set({ activeMessageId: null, content: "", reasoningContent: "", status: "idle" }),
}));
