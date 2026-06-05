import { invoke } from "../diagnostics/transitionInstrumentation";

export const INCOGNITO_COMMANDS = {
  attemptKnowledgeWrite: "incognito_attempt_knowledge_write",
  completeTaskProbe: "incognito_complete_task_probe",
  recordProbe: "incognito_record_probe",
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

export interface IncognitoProbeSummary {
  chunk: "T-09b";
  dataRoot?: string | null;
  noSessionFileWritten: boolean;
  knowledgeWriteBlocked: boolean;
  rendererMemoryBlocked: boolean;
  rustMemoryRejected: boolean;
  taskDeletedNotArchived: boolean;
  visualIndicatorRendered: boolean;
  systemMessageInjected: boolean;
  sessionFilesBefore: number;
  sessionFilesAfter: number;
  zeroWindowBridgeCalls: boolean;
  typedCommandsOnly: boolean;
  timestamp?: string | null;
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

export async function incognitoCompleteTaskProbe(
  incognito: boolean,
): Promise<IncognitoTaskCompletionResult> {
  return invoke<IncognitoTaskCompletionResult>(INCOGNITO_COMMANDS.completeTaskProbe, { incognito });
}

export async function recordIncognitoProbeSummary(
  summary: IncognitoProbeSummary,
): Promise<IncognitoProbeSummary> {
  return invoke<IncognitoProbeSummary>(INCOGNITO_COMMANDS.recordProbe, { summary });
}
