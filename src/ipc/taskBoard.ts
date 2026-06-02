import { invoke } from "@tauri-apps/api/core";

export const TASK_BOARD_COMMANDS = {
  snapshot: "task_board_snapshot",
  createTask: "task_board_create_task",
  setStatus: "task_board_set_status",
  issueBinding: "task_board_issue_binding",
  removeTask: "task_board_remove_task",
  runProbe: "task_board_run_probe",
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
  stateHistory: TaskStateTransition[];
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

export function taskBoardSnapshot(): Promise<TaskBoardSnapshot> {
  return invoke<TaskBoardSnapshot>(TASK_BOARD_COMMANDS.snapshot);
}

export function taskBoardCreateTask(request: CreateTaskRequest): Promise<TaskBoardTask> {
  return invoke<TaskBoardTask>(TASK_BOARD_COMMANDS.createTask, { request });
}

export function taskBoardSetStatus(taskId: string, status: TaskStatus, by?: string): Promise<TaskBoardTask> {
  return invoke<TaskBoardTask>(TASK_BOARD_COMMANDS.setStatus, { taskId, status, by });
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
