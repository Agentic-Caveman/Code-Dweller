import { invoke } from "../diagnostics/transitionInstrumentation";

export const LOGS_COMMANDS = {
  listFiles: "logs_list_files",
  rebuildIndex: "logs_rebuild_index",
  queryEvents: "logs_query_events",
  listFacets: "logs_list_facets",
  getEventDetail: "logs_get_event_detail",
  queryRelated: "logs_query_related",
  listSessionActivity: "logs_list_session_activity",
  getActivityDetail: "logs_get_activity_detail",
  runtimeDoctor: "tool_loop_runtime_doctor",
} as const;

export interface ToolLoopEfficiencyMetrics {
  modelRounds: number;
  toolCalls: number;
  toolAttempts: number;
  toolBatches: number;
  repeatedInputTokens?: number | null;
  uniqueInputTokensEstimate?: number | null;
  cacheHits: number;
  duplicateRequestsCoalesced: number;
  failedAttempts: number;
  repairedAttempts: number;
  repairDepthMax: number;
  editFailureRecoveryDepthMax: number;
  validationRuns: number;
  duplicateValidationRuns: number;
  planReopenCount: number;
  toolCallsAfterDisplayedCompletion: number;
  modelWaitMs: number;
  toolExecutionMs: number;
  permissionWaitMs: number;
}

export interface RuntimeDoctorReport {
  toolLoopEfficiency: ToolLoopEfficiencyMetrics;
  metricStatus: Record<string, "measured" | "unavailable">;
  metricCoverage: Record<string, "observed" | "missing" | "corrupt" | "unavailable" | "partial">;
  overallStatus: "complete" | "incomplete";
  findings: string[];
  meanings: {
    authoritativeContextUsed: string;
    sessionProcessedTokens: string;
    toolLoopEfficiency: string;
  };
}

export interface LogsQuery {
  sessionId?: string | null;
  category?: string | null;
  requestId?: string | null;
  runId?: string | null;
  toolCallId?: string | null;
  candidateId?: string | null;
  permissionDecisionId?: string | null;
  provenanceId?: string | null;
  eventType?: string | null;
  status?: string | null;
  cause?: string | null;
  text?: string | null;
  date?: string | null;
  logFile?: string | null;
  limit?: number | null;
}

export interface LogsActivityQuery {
  sessionId?: string | null;
  category?: string | null;
  text?: string | null;
  logFile?: string | null;
  limit?: number | null;
  cursor?: string | null;
  status?: string | null;
}

export interface LogSourceRef {
  logFileRef: string;
  lineNumber: number;
  byteOffset: number;
}

export interface LogCorrelationIds {
  requestId?: string | null;
  runId?: string | null;
  toolCallId?: string | null;
  candidateId?: string | null;
  permissionDecisionId?: string | null;
  provenanceId?: string | null;
}

export interface LogIndexWarning {
  warningId: string;
  message: string;
  logFileRef?: string | null;
  lineNumber?: number | null;
}

export interface LogEventRecord {
  eventId: string;
  eventType: string;
  timestamp?: string | null;
  sessionId?: string | null;
  requestId?: string | null;
  runId?: string | null;
  sequence?: number | null;
  source?: string | null;
  visibility?: string | null;
  toolCallId?: string | null;
  candidateId?: string | null;
  permissionDecisionId?: string | null;
  provenanceId?: string | null;
  status?: string | null;
  cause?: string | null;
  summary: string;
  rawPreview: string;
  logRef: LogSourceRef;
  hasDetail: boolean;
  redactionState: string;
  correlationIds: LogCorrelationIds;
  warnings: string[];
}

export interface LogsQueryResult {
  events: LogEventRecord[];
  warnings: LogIndexWarning[];
  stale: boolean;
  indexPath: string;
}

export interface LogsFacetResult {
  categories: string[];
  eventTypes: string[];
  statuses: string[];
  causes: string[];
  logFiles: string[];
  warnings: LogIndexWarning[];
  indexPath: string;
}

export interface LogsRebuildReport {
  indexPath: string;
  indexedRecords: number;
  sourceFiles: string[];
  warningCount: number;
  warnings: LogIndexWarning[];
}

export interface LogEventDetail {
  event: LogEventRecord;
  safeEventFields: unknown;
  payloadPreview: string;
  provenance: unknown;
  correlationIds: LogCorrelationIds;
  sourceLogRef: LogSourceRef;
  redactionState: string;
  warnings: string[];
}

export interface LogsFileList {
  days: string[];
  files: string[];
  indexPath: string;
}

export type RuntimeActivityKind =
  | "toolExecution"
  | "permissionDecision"
  | "error"
  | "modelRun"
  | "finalAnswer"
  | "requestFinalization"
  | "rawEvent";

export interface EvidenceCoverage {
  complete: boolean;
  from?: string | null;
  through?: string | null;
  eventCount: number;
  truncated: boolean;
  missingSources: string[];
}

export interface RuntimeRelatedAttempt {
  attemptId?: string | null;
  toolCallId?: string | null;
  relationship: string;
  outcome?: string | null;
}

export interface RuntimeNavigationTarget {
  kind: string;
  target: string;
}

export interface RuntimeRawEventRef {
  eventId?: string | null;
  logFile?: string | null;
  lineNumber?: number | null;
  byteOffset?: number | null;
}

export interface RuntimeActivityItem {
  id: string;
  kind: RuntimeActivityKind;
  category: string;
  sessionId?: string | null;
  runId?: string | null;
  requestId?: string | null;
  toolCallId?: string | null;
  runtime?: string | null;
  title: string;
  summary: string;
  status?: string | null;
  severity?: string | null;
  eventSeverity?: string | null;
  recoveryOutcome?: string | null;
  taskOutcome?: string | null;
  attentionState?: string | null;
  actor?: string | null;
  action?: string | null;
  target?: string | null;
  knownCause?: string | null;
  consequence?: string | null;
  relatedAttempts: RuntimeRelatedAttempt[];
  navigationTargets: RuntimeNavigationTarget[];
  technicalEvidence: RuntimeRawEventRef[];
  startedAt?: string | null;
  finishedAt?: string | null;
  durationMs?: number | null;
  primaryLabel?: string | null;
  primaryValue?: string | null;
  rawEventRefs: RuntimeRawEventRef[];
}

export interface LogsActivityFacets {
  categories: string[];
  statuses: string[];
  kinds: RuntimeActivityKind[];
  categoryCounts?: Record<string, number>;
}

export interface LogsActivityResponse {
  items: RuntimeActivityItem[];
  count: number;
  limit: number;
  hasMore: boolean;
  nextCursor?: string | null;
  facets: LogsActivityFacets;
  warnings: LogIndexWarning[];
  indexPath: string;
  coverage: EvidenceCoverage;
  summary?: SessionTaskSummary | null;
}

export interface SessionTaskSummary {
  state: string;
  reason?: string | null;
  taskResult?: string | null;
  unresolvedIncidents: string[];
  recoveredIncidents: string[];
  validationSummary?: unknown;
  attentionState: string;
  currentAttention: unknown[];
  finalTurnId?: string | null;
  terminalEventId?: string | null;
  recordedFrom?: string | null;
  recordedThrough?: string | null;
  coverage: EvidenceCoverage;
}

export interface RuntimeActivityDetail {
  activity: RuntimeActivityItem;
  whatHappened: string;
  whereItHappened: string[];
  timelineSummary: string[];
  technicalDetails: string[];
  rawEvents: LogEventDetail[];
}

export function logsListFiles(): Promise<LogsFileList> {
  return invoke<LogsFileList>(LOGS_COMMANDS.listFiles);
}

export function logsRebuildIndex(): Promise<LogsRebuildReport> {
  return invoke<LogsRebuildReport>(LOGS_COMMANDS.rebuildIndex);
}

export function logsQueryEvents(query: LogsQuery): Promise<LogsQueryResult> {
  return invoke<LogsQueryResult>(LOGS_COMMANDS.queryEvents, { query });
}

export function logsListFacets(query: LogsQuery): Promise<LogsFacetResult> {
  return invoke<LogsFacetResult>(LOGS_COMMANDS.listFacets, { query });
}

export function logsGetEventDetail(eventId: string): Promise<LogEventDetail | null> {
  return invoke<LogEventDetail | null>(LOGS_COMMANDS.getEventDetail, { eventId });
}

export function logsQueryRelated(eventId: string): Promise<LogsQueryResult> {
  return invoke<LogsQueryResult>(LOGS_COMMANDS.queryRelated, { query: { eventId } });
}

export function logsListSessionActivity(query: LogsActivityQuery): Promise<LogsActivityResponse> {
  return invoke<LogsActivityResponse>(LOGS_COMMANDS.listSessionActivity, { query });
}

export function logsGetActivityDetail(activityId: string): Promise<RuntimeActivityDetail | null> {
  return invoke<RuntimeActivityDetail | null>(LOGS_COMMANDS.getActivityDetail, { activityId });
}

export function logsGetRuntimeDoctor(sessionId?: string | null): Promise<RuntimeDoctorReport> {
  return invoke<RuntimeDoctorReport>(LOGS_COMMANDS.runtimeDoctor, { sessionId: sessionId ?? null });
}
