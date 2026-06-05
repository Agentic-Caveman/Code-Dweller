import { invoke } from "../diagnostics/transitionInstrumentation";

export const TASK_BOARD_COMMANDS = {
  snapshot: "task_board_snapshot",
  getObservations: "task_board_get_observations",
  createTask: "task_board_create_task",
  setStatus: "task_board_set_status",
  verifyTask: "task_board_verify_task",
  rejectTask: "task_board_reject_task",
  issueBinding: "task_board_issue_binding",
  removeTask: "task_board_remove_task",
  runProbe: "task_board_run_probe",
  runPatchProbe: "task_board_run_patch_probe",
} as const;

export type TaskStatus =
  | "queued"
  | "active"
  | "delegated"
  | "needs_planning_review"
  | "pending_agent_review"
  | "failed_pending_review"
  | "pending_user_review"
  | "completed"
  | "failed"
  | "cancelled";

export interface TaskStateTransition {
  at: string;
  from: TaskStatus;
  to: TaskStatus;
  by?: string | null;
}

export interface TaskBoardTask {
  id: string;
  taskId: string;
  description: string;
  status: TaskStatus;
  created: string;
  source: string;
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
}

export interface CreateTaskRequest {
  description: string;
  status?: TaskStatus;
  source?: string;
  priority?: string;
}

export interface TaskArchiveResult {
  taskId: string;
  archivePath: string;
  archived: boolean;
}

export interface TaskBoardProbeSummary {
  chunk: "T-12";
  dataRoot: string;
  allTaskStatesRender: boolean;
  renderedStates: TaskStatus[];
  rejectsTwoAgentsSameTask: boolean;
  rejectsOneAgentTwoTasks: boolean;
  archiveWritesCorrectly: boolean;
  reactiveEventsEmitted: boolean;
  eventCount: number;
  archivedTaskId: string;
  archivePath: string;
  timestamp: string;
}

export interface TaskBoardPatchProbeSummary {
  chunk: "T-12b";
  dataRoot: string;
  observationsGroupReasoning: boolean;
  toolCallsPaired: boolean;
  taskTitlesUseDescription: boolean;
  pendingAgentUserSplit: boolean;
  activeDotVisible: boolean;
  cardReviewActionsAccessible: boolean;
  acceptedArchiveReflectedFalse: boolean;
  rejectedArchiveReflectedFalse: boolean;
  failedArchiveReflectedFalse: boolean;
  pendingReviewHasNoReflectedFlag: boolean;
  reflectedPersistsAcrossRestart: boolean;
  displayTasks: TaskBoardTask[];
  probeObservations: Record<string, unknown[]>;
  observationTaskId: string;
  activeTaskId: string;
  pendingAgentTaskId: string;
  pendingUserTaskId: string;
  acceptedArchivePath: string;
  rejectedArchivePath: string;
  failedArchivePath: string;
  timestamp: string;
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

export function taskBoardSetStatus(taskId: string, status: TaskStatus, by?: string): Promise<TaskBoardTask> {
  return invoke<TaskBoardTask>(TASK_BOARD_COMMANDS.setStatus, { taskId, status, by });
}

export function taskBoardVerifyTask(taskId: string): Promise<TaskBoardTask> {
  return invoke<TaskBoardTask>(TASK_BOARD_COMMANDS.verifyTask, { taskId });
}

export function taskBoardRejectTask(taskId: string, reason: string): Promise<TaskBoardTask> {
  return invoke<TaskBoardTask>(TASK_BOARD_COMMANDS.rejectTask, { taskId, reason });
}

export function taskBoardIssueBinding(agentId: string, taskId: string): Promise<BindingSnapshot> {
  return invoke<BindingSnapshot>(TASK_BOARD_COMMANDS.issueBinding, { agentId, taskId });
}

export function taskBoardRemoveTask(taskId: string): Promise<TaskArchiveResult> {
  return invoke<TaskArchiveResult>(TASK_BOARD_COMMANDS.removeTask, { taskId });
}

export function taskBoardRunProbe(): Promise<TaskBoardProbeSummary> {
  return invoke<TaskBoardProbeSummary>(TASK_BOARD_COMMANDS.runProbe);
}

export function taskBoardRunPatchProbe(): Promise<TaskBoardPatchProbeSummary> {
  return invoke<TaskBoardPatchProbeSummary>(TASK_BOARD_COMMANDS.runPatchProbe);
}
