import { create } from "zustand";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import {
  ASK_USER_EVENT,
  type AskUserQuestionEvent,
} from "../ipc/askUser";

interface AskUserStore {
  /** Pending questions, oldest first, across sessions; the prompt filters. */
  questions: AskUserQuestionEvent[];
  enqueue: (question: AskUserQuestionEvent) => void;
  /** Remove a question after it was answered or dismissed. */
  resolve: (questionId: string) => void;
}

export const useAskUserStore = create<AskUserStore>((set) => ({
  questions: [],
  enqueue: (question) =>
    set((state) =>
      state.questions.some((existing) => existing.questionId === question.questionId)
        ? state
        : { questions: [...state.questions, question] },
    ),
  resolve: (questionId) =>
    set((state) => ({
      questions: state.questions.filter(
        (question) => question.questionId !== questionId,
      ),
    })),
}));

let unlisten: UnlistenFn | null = null;
let subscription: Promise<void> | null = null;

/** Idempotently subscribe to backend ask-user requests. */
export function ensureAskUserSubscription(): Promise<void> {
  if (unlisten) return Promise.resolve();
  subscription ??= listen<AskUserQuestionEvent>(ASK_USER_EVENT, (event) => {
    const payload = event.payload;
    if (
      payload &&
      typeof payload.questionId === "string" &&
      typeof payload.question === "string" &&
      Array.isArray(payload.choices)
    ) {
      useAskUserStore.getState().enqueue(payload);
    }
  }).then((fn) => {
    unlisten = fn;
  });
  return subscription;
}

/**
 * The session's oldest pending question. Returns the stored object, never a
 * derived array: zustand 5 compares selector results with Object.is, so a
 * fresh array per read re-renders the subscriber forever.
 */
export function activeAskUserQuestionForSession(
  state: AskUserStore,
  sessionId: string | null | undefined,
): AskUserQuestionEvent | null {
  if (!sessionId) return null;
  return state.questions.find((question) => question.sessionId === sessionId) ?? null;
}
