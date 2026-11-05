import { invoke } from "../diagnostics/transitionInstrumentation";

/**
 * The generic `ask_user` tool surface. The model asks a question with 2-3
 * choices; the app appends the app-owned free-text "Other" option itself (the
 * model can never remove or rename it). Answering resolves the question and
 * grants no authority by itself — only the permission broker grants.
 */
export const ASK_USER_COMMANDS = {
  listPending: "list_pending_ask_user",
  respond: "respond_ask_user",
} as const;

export const ASK_USER_EVENT = "ask-user-requested";

export interface AskUserQuestionEvent {
  kind: "requested" | string;
  questionId: string;
  sessionId?: string | null;
  question: string;
  choices: string[];
}

export interface AskUserAnswerInput {
  questionId: string;
  /** The selected choice text, or the user's free-text Other answer. */
  answer: string;
  /** Index into the MODEL's choices; null/undefined when answered via Other. */
  choiceIndex?: number | null;
}

export async function listPendingAskUser(sessionId: string): Promise<AskUserQuestionEvent[]> {
  return invoke<AskUserQuestionEvent[]>(ASK_USER_COMMANDS.listPending, { sessionId });
}

export async function respondAskUser(input: AskUserAnswerInput): Promise<boolean> {
  return invoke<boolean>(ASK_USER_COMMANDS.respond, {
    questionId: input.questionId,
    answer: input.answer,
    choiceIndex: input.choiceIndex ?? null,
  });
}

/**
 * The options a prompt shows: the model's choices plus the always-present,
 * app-owned "Other" free-text option. 2 model choices -> 3 total options,
 * 3 model choices -> 4 total options. Pure; unit-tested.
 */
export function askUserModalOptions(choices: string[]): string[] {
  return [...choices, "Other"];
}
