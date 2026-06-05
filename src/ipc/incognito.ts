import { invoke } from "../diagnostics/transitionInstrumentation";

export const INCOGNITO_COMMANDS = {
  attemptKnowledgeWrite: "incognito_attempt_knowledge_write",
} as const;

export interface KnowledgeWriteResult {
  wrote: boolean;
  path: string;
}

export async function incognitoAttemptKnowledgeWrite(
  fact: string,
  incognito: boolean,
): Promise<KnowledgeWriteResult> {
  return invoke<KnowledgeWriteResult>(INCOGNITO_COMMANDS.attemptKnowledgeWrite, {
    fact,
    incognito,
  });
}


