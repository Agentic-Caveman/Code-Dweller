import { invoke } from "../diagnostics/transitionInstrumentation";

export const TASK_BOARD_COMMANDS = {
  snapshot: "task_board_snapshot",
  getObservations: "task_board_get_observations",
  createTask: "task_board_create_task",
  startTask: "task_board_start_task",
  setStatus: "task_board_set_status",
  cancel: "task_board_cancel",
  retryInterrupted: "task_board_retry_interrupted",
  submitInterruptedResult: "task_board_submit_interrupted_result",
  verifyTask: "task_board_verify_task",
  rejectTask: "task_board_reject_task",
  failureDecision: "task_board_failure_decision",
  grantExternalRead: "task_board_grant_external_read",
  denyExternalRead: "task_board_deny_external_read",
  externalReadGrantHistory: "task_board_external_read_grant_history",
  issueBinding: "task_board_issue_binding",
  removeTask: "task_board_remove_task",} as const;

export type TaskStatus =
  | "queued"
  | "active"
  | "interrupted"
  | "needs_planning_review"
  | "pending_agent_review"
  | "failed_pending_review"
  | "awaiting_user_review"
  | "pending_user_review"
  | "blocked_pending_external_read_grant"
  | "completed"
  | "failed"
  | "cancelled";

export interface TaskStateTransition {
  at: string;
  from: TaskStatus;
  to: TaskStatus;
  by?: string | null;
}

export interface ExpectedDeliverable {
  id: string;
  kind: "file" | "directory" | "inline_summary";
  path: string;
  description: string;
}

export interface EvidenceCheck {
  id: string;
  description: string;
  severity: "hard_blocker" | "soft_finding" | "review_note";
  satisfied: boolean;
}

export interface ReviewerVerdict {
  decision: string;
  scope?: string | null;
  findings?: string[];
  summary: string;
  preserve?: string[];
  changeOnly?: string[];
  forbidden?: string[];
  blockerType?: string | null;
  missingEvidence?: string[];
  rejectionClass?: string | null;
  targetedFiles?: string[];
  requiredAction?: string | null;
  correctionPacket?: CorrectionPacket | null;
}

export interface CorrectionPacket {
  status: string;
  severity: string;
  acceptedWork: string[];
  requiredDelta: string[];
  doNotRedo: string[];
  nextWorkerInstruction: string;
}

export interface RetryConstraints {
  attempt: number;
  scope?: string | null;
  preserve: string[];
  changeOnly: string[];
  forbidden: string[];
  requiredTools: string[];
  reason: string;
}

export interface AttemptLedgerEntry {
  at: string;
  actor: string;
  decision: string;
  summary: string;
  modelCalled: boolean;
  retryConstraints?: RetryConstraints | null;
  correctionPacket?: CorrectionPacket | null;
  rejectionClass?: string | null;
  targetedFiles?: string[];
  requiredAction?: string | null;
  deltaFingerprint?: string | null;
}

export interface PlanningRepairContext {
  originalUserRequest: string;
  rawResponse: string;
  parseError: string;
  failedFieldPath?: string | null;
  actionableSchemaCorrection: string;
}

/** Agentic plan metadata mirrored from `agentic_types::AgenticTaskMetadata`.
 *  Fields are read-only display data — controls never mutate these. */
export interface AgenticTaskMetadata {
  workspaceRoot?: string | null;
  title?: string | null;
  planNodeId?: string | null;
  derivedFromTaskId?: string | null;
  parentTaskId?: string | null;
  phaseId?: string | null;
  soulId?: string | null;
  executable?: boolean | null;
  expectedDeliverables?: ExpectedDeliverable[];
  evidenceChecks?: EvidenceCheck[];
  retryConstraints?: RetryConstraints | null;
  attemptLedger?: AttemptLedgerEntry[];
  reviewerVerdict?: ReviewerVerdict | null;
  blockedReason?: string | null;
  /** When the current blocker was first stamped (RFC3339). */
  blockedSince?: string | null;
  /** Consecutive worker-pump passes that observed the same blocker. */
  blockedPumpCount?: number | null;
  /** True once the same blocker persisted past the stall threshold. */
  stalled?: boolean | null;
  /** WS5 — external roots a held external_read task is requesting grant for. */
  externalReadRequests?: string[];
  scopedTools?: string[];
  planningRepairContext?: PlanningRepairContext | null;
  /** Repair lineage: the failed planning-review card this plan replaced. */
  repairedFromTaskId?: string | null;
}

export interface PhaseRecord {
  id: string;
  description: string;
  dependsOn: string[];
  tasks: string[];
  state: "waiting" | "active" | "completed" | "skipped" | "blocked";
}

export interface TaskBoardTask {
  id: string;
  taskId: string;
  description: string;
  status: TaskStatus;
  created: string;
  source: string;
  hostMessageId?: string | null;
  lockedAt?: string | null;
  assignedAgent?: string | null;
  priority?: string | null;
  error?: string | null;
  taskType?: string | null;
  intakeStatus?: "not_required" | "needed" | "complete" | "failed" | null;
  activationPolicy?: "manual" | "resume_when_free" | "autonomous" | null;
  completionCriteria?: string | null;
  contextInjections?: string[];
  hasUnreadActivity?: boolean | null;
  agentSummary?: string | null;
  reviewerNotes?: string | null;
  rejectionHistory?: TaskRejection[];
  phaseRegistry?: Record<string, PhaseRecord> | null;
  agentic?: AgenticTaskMetadata | null;
  waitingForPrerequisite?: string | null;
  lastEvidenceFingerprint?: string | null;
  blockerType?: string | null;
  stateHistory: TaskStateTransition[];
}

export interface TaskRejection {
  rejectedAt: string;
  rejectedBy: string;
  reason: string;
  summaryAtRejection: string;
}

export interface BindingSnapshot {
  byAgent: Record<string, string | null>;
}

export interface TaskBoardSnapshot {
  tasks: TaskBoardTask[];
  bindings: BindingSnapshot;
  currentAttempts: Record<string, TaskAttempt>;
}

export interface TaskAttempt {
  attemptId: string;
  taskId: string;
  attemptNumber: number;
  runId: string;
  requestId?: string | null;
  workerInstanceId: string;
  soulId: string;
  routeKind: string;
  runtimeSubstate: "starting" | "starting_inference" | "inferencing" | "running_tool" | "awaiting_permission" | "awaiting_plan_decision" | "retry_backoff" | "submitting_result" | "cancelling" | "finished";
  status: string;
  startedAt: string;
  inferenceExpectedAt?: string | null;
  requestRegisteredAt?: string | null;
  lastTokenAt?: string | null;
  endedAt?: string | null;
  cancelRequestedAt?: string | null;
  failureClass?: string | null;
  error?: string | null;
}

export interface CreateTaskRequest {
  description: string;
  status?: TaskStatus;
  source?: string;
  priority?: string;
  /** Backend-owned host bubble id for the chat message that launched this task. */
  hostMessageId?: string;
}

export type FailureLaneDecisionKind = "retry" | "accept_partial" | "abandon" | "insert_prerequisite";

export type BlockerType =
  | "quality_defect"
  | "missing_input"
  | "tool_limitation"
  | "dependency_missing"
  | "scope_mismatch";

/** Closed evidence-kind vocabulary (spec G3) — staffing derives from these. */
export type EvidenceKind =
  | "file_artifact"
  | "command_output"
  | "browser_observation"
  | "web_citation"
  | "inline_analysis";

export const EVIDENCE_KIND_OPTIONS: { value: EvidenceKind; label: string }[] = [
  { value: "file_artifact", label: "📄 file artifact" },
  { value: "command_output", label: "💻 command output" },
  { value: "browser_observation", label: "🌐 browser observation" },
  { value: "web_citation", label: "🔍 web citation" },
  { value: "inline_analysis", label: "📝 inline analysis" },
];

export interface PrerequisiteTaskRequest {
  blockedTaskId: string;
  reason: string;
  requiredEvidence?: string[];
  prerequisiteTitle: string;
  successCriteria?: string[];
  /** The prerequisite's worker soul + tools are derived from these (spec D3). */
  evidenceKinds?: EvidenceKind[];
}

/** The unmet half of a partially-accepted task (spec D4). */
export interface RemainderRequest {
  title: string;
  successCriteria?: string[];
  evidenceKinds?: EvidenceKind[];
}

export interface FailureLaneDecision {
  decision: FailureLaneDecisionKind;
  reason?: string;
  blockerType?: BlockerType | null;
  prerequisite?: PrerequisiteTaskRequest | null;
  remainder?: RemainderRequest | null;
}

export interface TaskArchiveResult {
  taskId: string;
  archivePath: string;
  archived: boolean;
}

export type TaskCancellationScope = "this_task" | "task_and_dependents" | "entire_workflow";

export interface CancelledTaskSet {
  taskIds: string[];
  requestIds: string[];
}





export function taskBoardSnapshot(): Promise<TaskBoardSnapshot> {
  return invoke<TaskBoardSnapshot>(TASK_BOARD_COMMANDS.snapshot);
}

export function taskBoardGetObservations(taskId: string): Promise<unknown[]> {
  return invoke<unknown[]>(TASK_BOARD_COMMANDS.getObservations, { taskId });
}

export function taskBoardCreateTask(request: CreateTaskRequest): Promise<TaskBoardTask> {
  return invoke<TaskBoardTask>(TASK_BOARD_COMMANDS.createTask, { request });
}

export function taskBoardStartTask(taskId: string): Promise<TaskBoardTask> {
  return invoke<TaskBoardTask>(TASK_BOARD_COMMANDS.startTask, { taskId });
}

export function taskBoardSetStatus(taskId: string, status: TaskStatus, by?: string): Promise<TaskBoardTask> {
  return invoke<TaskBoardTask>(TASK_BOARD_COMMANDS.setStatus, { taskId, status, by });
}

export function taskBoardCancel(
  taskId: string,
  scope: TaskCancellationScope,
  reason?: string,
): Promise<CancelledTaskSet> {
  return invoke<CancelledTaskSet>(TASK_BOARD_COMMANDS.cancel, { taskId, scope, reason });
}

export function taskBoardRetryInterrupted(taskId: string): Promise<TaskBoardTask> {
  return invoke<TaskBoardTask>(TASK_BOARD_COMMANDS.retryInterrupted, { taskId });
}

export function taskBoardSubmitInterruptedResult(
  taskId: string,
  summary: string,
): Promise<TaskBoardTask> {
  return invoke<TaskBoardTask>(TASK_BOARD_COMMANDS.submitInterruptedResult, { taskId, summary });
}

export function taskBoardVerifyTask(taskId: string): Promise<TaskBoardTask> {
  return invoke<TaskBoardTask>(TASK_BOARD_COMMANDS.verifyTask, { taskId });
}

export function taskBoardRejectTask(taskId: string, reason: string): Promise<TaskBoardTask> {
  return invoke<TaskBoardTask>(TASK_BOARD_COMMANDS.rejectTask, { taskId, reason });
}

export function taskBoardFailureDecision(taskId: string, decision: FailureLaneDecision): Promise<TaskBoardTask> {
  return invoke<TaskBoardTask>(TASK_BOARD_COMMANDS.failureDecision, { taskId, decision });
}

/** One row of the read-only external-read grant ledger (Spec §5.4 auditable). */
export interface ExternalReadGrantRecord {
  taskId: string;
  root: string;
  decision: "granted" | "denied";
  at: string;
  approvedThisSession: boolean;
}

export function taskBoardExternalReadGrantHistory(): Promise<ExternalReadGrantRecord[]> {
  return invoke<ExternalReadGrantRecord[]>(TASK_BOARD_COMMANDS.externalReadGrantHistory);
}

export function taskBoardGrantExternalRead(taskId: string): Promise<TaskBoardTask> {
  return invoke<TaskBoardTask>(TASK_BOARD_COMMANDS.grantExternalRead, { taskId });
}

export function taskBoardDenyExternalRead(taskId: string, reason: string): Promise<TaskBoardTask> {
  return invoke<TaskBoardTask>(TASK_BOARD_COMMANDS.denyExternalRead, { taskId, reason });
}

export function taskBoardIssueBinding(agentId: string, taskId: string): Promise<BindingSnapshot> {
  return invoke<BindingSnapshot>(TASK_BOARD_COMMANDS.issueBinding, { agentId, taskId });
}

export function taskBoardRemoveTask(taskId: string): Promise<TaskArchiveResult> {
  return invoke<TaskArchiveResult>(TASK_BOARD_COMMANDS.removeTask, { taskId });
}
