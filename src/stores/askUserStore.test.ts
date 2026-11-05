import { describe, expect, it } from "bun:test";
import { askUserModalOptions } from "../ipc/askUser";
import {
  activeAskUserQuestionForSession,
  useAskUserStore,
} from "../stores/askUserStore";

describe("ask_user UI contract", () => {
  it("always appends the app-owned Other option", () => {
    // 2 model choices -> 3 total options.
    expect(askUserModalOptions(["a", "b"])).toEqual(["a", "b", "Other"]);
    // 3 model choices -> 4 total options.
    expect(askUserModalOptions(["a", "b", "c"])).toEqual(["a", "b", "c", "Other"]);
    // The model can never remove or rename it: Other is appended by the app
    // regardless of the model's choices.
    expect(askUserModalOptions(["Other", "b"])).toEqual(["Other", "b", "Other"]);
  });

  it("routes questions to their own session only", () => {
    const store = useAskUserStore.getState();
    store.enqueue({
      kind: "requested",
      questionId: "q-1",
      sessionId: "sess-1",
      question: "Which database should I modify?",
      choices: ["postgres", "sqlite"],
    });
    const state = useAskUserStore.getState();
    const active = activeAskUserQuestionForSession(state, "sess-1");
    expect(active?.questionId).toBe("q-1");
    // The prompt subscribes with this selector; a new reference per read
    // loops React ("Maximum update depth exceeded").
    expect(activeAskUserQuestionForSession(state, "sess-1")).toBe(active);
    expect(activeAskUserQuestionForSession(state, "sess-2")).toBeNull();
    expect(activeAskUserQuestionForSession(state, null)).toBeNull();

    store.resolve("q-1");
    expect(useAskUserStore.getState().questions).toHaveLength(0);
  });

  it("never enqueues the same question twice", () => {
    const store = useAskUserStore.getState();
    const question = {
      kind: "requested",
      questionId: "q-dup",
      sessionId: "sess-1",
      question: "q",
      choices: ["a", "b"],
    };
    store.enqueue(question);
    store.enqueue(question);
    expect(useAskUserStore.getState().questions).toHaveLength(1);
    store.resolve("q-dup");
  });
});
