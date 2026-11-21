import { act, create, type ReactTestRenderer } from "react-test-renderer";
import { afterEach, beforeEach, describe, expect, test, vi } from "vitest";
import { AskUserPrompt } from "./AskUserPrompt";

const mocks = vi.hoisted(() => ({
  respond: vi.fn(),
  resolve: vi.fn(),
}));

vi.mock("../ipc/askUser", () => ({ respondAskUser: mocks.respond }));
vi.mock("../stores/askUserStore", () => ({
  useAskUserStore: (selector: (state: { resolve: typeof mocks.resolve }) => unknown) =>
    selector({ resolve: mocks.resolve }),
  activeAskUserQuestionForSession: () => ({
    questionId: "question-scroll-review",
    question: "Which action?",
    choices: ["Continue", "Cancel"],
  }),
  ensureAskUserSubscription: vi.fn().mockResolvedValue(undefined),
  hydratePendingAskUserQuestions: vi.fn().mockResolvedValue(undefined),
}));
vi.mock("../stores/chatHistoryContext", () => ({
  useChatHistoryStoreForSurface: () =>
    (selector: (state: { sessionId: string }) => unknown) => selector({ sessionId: "session-scroll-review" }),
}));

let renderer: ReactTestRenderer | undefined;
let blur: ReturnType<typeof vi.fn>;

describe("agent question does not steal chat scroll", () => {
  beforeEach(async () => {
    vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
    mocks.respond.mockReset();
    mocks.resolve.mockReset();
    blur = vi.fn();
    class FocusedQuestionButton {
      blur = blur;
      closest(selector: string) { return selector === "[data-ask-user-question-id]" ? this : null; }
    }
    vi.stubGlobal("HTMLElement", FocusedQuestionButton);
    vi.stubGlobal("document", { activeElement: new FocusedQuestionButton() });
    mocks.respond.mockImplementation(async () => { expect(blur).toHaveBeenCalledTimes(1); });
    await act(async () => { renderer = create(<AskUserPrompt />); });
  });

  afterEach(async () => {
    await act(async () => renderer?.unmount());
    vi.unstubAllGlobals();
  });

  test("a choice releases focus before disabling and resolving the question", async () => {
    await act(async () => {
      renderer!.root.findAllByType("button")[0].props.onClick();
    });
    expect(mocks.respond).toHaveBeenCalledWith({
      questionId: "question-scroll-review",
      answer: "Continue",
      choiceIndex: 0,
    });
    expect(mocks.resolve).toHaveBeenCalledWith("question-scroll-review");
  });
});
