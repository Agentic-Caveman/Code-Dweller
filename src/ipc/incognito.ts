import { invoke } from "../diagnostics/transitionInstrumentation";

export const INCOGNITO_COMMANDS = {
  attemptKnowledgeWrite: "incognito_attempt_knowledge_write",
} as const;

export interface KnowledgeWriteResult {
  wrote: boolean;
  path: string;
}

export interface IncognitoTaskCompletionResult {
  taskId: string;
  activePath: string;
  archivePath: string;
  activeExistsAfterCompletion: boolean;
  archivedAfterCompletion: boolean;
  permanentlyDeleted: boolean;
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


