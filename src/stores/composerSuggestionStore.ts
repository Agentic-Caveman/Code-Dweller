import { create } from "zustand";

interface ComposerSuggestion {
  text: string;
  messageId: string;
}
interface ComposerSuggestionState {
  bySession: Record<string, ComposerSuggestion>;
  publish: (sessionId: string, messageId: string, text: string) => void;
  dismiss: (sessionId: string) => void;
}

/** Display-only, session-owned ephemeral state; never becomes model context. */
export const useComposerSuggestionStore = create<ComposerSuggestionState>((set) => ({
  bySession: {},
  publish: (sessionId, messageId, text) => set((state) => ({
    bySession: { ...state.bySession, [sessionId]: { text, messageId } },
  })),
  dismiss: (sessionId) => set((state) => {
    if (!state.bySession[sessionId]) return state;
    const bySession = { ...state.bySession };
    delete bySession[sessionId];
    return { bySession };
  }),
}));
