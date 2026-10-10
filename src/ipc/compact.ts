import { invoke } from "../diagnostics/transitionInstrumentation";

export const COMPACT_COMMANDS = {
  run: "compact_run",
} as const;

export interface CompactRunMessage {
  id?: string;
  role: string;
  content: string;
  timestamp?: string | null;
}

export interface CompactRunRequest {
  sessionId: string;
  trigger: "manual" | "auto";
  directive?: string | null;
  messages: CompactRunMessage[];
  contextBefore: number;
  contextMax: number;
  cumulativeInferredTokens: number;
  forceValidationFailures?: number | null;
}

export interface CompactRunResult {
  chunk: "T-13";
  dataRoot: string;
  sessionId: string;
  trigger: string;
  autoTriggerThresholdReached: boolean;
  manualCompact: boolean;
  filesWritten: boolean;
  statePath: string;
  tailPath: string;
  metaPath: string;
  memoryCandidatesPath: string;
  compactMarkdownPath: string;
  validationPassed: boolean;
  retryUsed: boolean;
  fallbackInstalled: boolean;
  continuationPayload: string;
  continuationInjectionOrderCorrect: boolean;
  rawTailStartMessageId?: string | null;
  systemNotice: string;
  estimatedContextAfter: number;
  cumulativeInferredTokensBefore: number;
  cumulativeInferredTokensAfter: number;
  compactBoundaryMessageCount: number;
  boundedTailApplied: boolean;
  mostRecentAssistantPreserved: boolean;
  compactCheckpointObservationAppended: boolean;
  memoryCandidatesPendingReflection: boolean;
  timestamp: string;
}





export function compactRun(request: CompactRunRequest): Promise<CompactRunResult> {
  return invoke<CompactRunResult>(COMPACT_COMMANDS.run, { request });
}
