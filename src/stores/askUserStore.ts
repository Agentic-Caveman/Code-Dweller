import { create } from "zustand";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import {
  ASK_USER_EVENT,
  listPendingAskUser,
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

function isAskUserQuestionEvent(payload: unknown): payload is AskUserQuestionEvent {
  if (!payload || typeof payload !== "object") return false;
  const value = payload as Partial<AskUserQuestionEvent>;
  return (
    typeof value.questionId === "string"
    && typeof value.question === "string"
    && Array.isArray(value.choices)
  );
}

/** Idempotently subscribe to backend ask-user requests. */
export function ensureAskUserSubscription(): Promise<void> {
  if (unlisten) return Promise.resolve();
  subscription ??= listen<AskUserQuestionEvent>(ASK_USER_EVENT, (event) => {
    if (isAskUserQuestionEvent(event.payload)) {
      useAskUserStore.getState().enqueue(event.payload);
    }
  })
    .then((fn) => {
      unlisten = fn;
      subscription = null;
    })
    .catch((error) => {
      // A transient listener-startup failure must not poison ask_user for the
      // rest of the app lifetime. The mounted prompt retries this subscription.
      subscription = null;
      throw error;
    });
  return subscription;
}

/** Recover the backend source of truth after a missed event or renderer remount. */
export async function hydratePendingAskUserQuestions(sessionId: string): Promise<void> {
  const pending = await listPendingAskUser(sessionId);
  const store = useAskUserStore.getState();
  for (const question of pending) {
    if (isAskUserQuestionEvent(question)) store.enqueue(question);
  }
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
