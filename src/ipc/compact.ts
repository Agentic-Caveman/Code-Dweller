import { invoke } from "../diagnostics/transitionInstrumentation";

export const COMPACT_COMMANDS = {
  run: "compact_run",
  runProbe: "compact_run_probe",
  runRedesignProbe: "compact_run_redesign_probe",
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
  activeTaskId?: string | null;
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

export interface CompactProbeSummary {
  chunk: "T-13";
  dataRoot: string;
  autoCompactFiresAt75: boolean;
  manualCompactWorks: boolean;
  allCheckpointFilesWritten: boolean;
  validationPassesClean: boolean;
  retryFiresOnValidationFailure: boolean;
  fallbackInstallsOnSecondFailure: boolean;
  continuationInjectionVerified: boolean;
  compactResultIsSystemNotice: boolean;
  cumulativeInferredTokensPreserved: boolean;
  clean: CompactRunResult;
  retry: CompactRunResult;
  fallback: CompactRunResult;
  timestamp: string;
}

export interface CompactRedesignProbeSummary {
  chunk: "T-13c";
  dataRoot: string;
  boundedTailEscapeFires: boolean;
  mostRecentAssistantStaysRaw: boolean;
  midStreamSingleAssistantMessage: boolean;
  memoryCandidatesPendingReflection: boolean;
  compactCheckpointObservationAppended: boolean;
  result: CompactRunResult;
  timestamp: string;
}

export function compactRun(request: CompactRunRequest): Promise<CompactRunResult> {
  return invoke<CompactRunResult>(COMPACT_COMMANDS.run, { request });
}

export function compactRunProbe(): Promise<CompactProbeSummary> {
  return invoke<CompactProbeSummary>(COMPACT_COMMANDS.runProbe);
}

export function compactRunRedesignProbe(): Promise<CompactRedesignProbeSummary> {
  return invoke<CompactRedesignProbeSummary>(COMPACT_COMMANDS.runRedesignProbe);
}
