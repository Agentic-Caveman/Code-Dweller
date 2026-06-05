import { invoke } from "../diagnostics/transitionInstrumentation";

export const TASK_EXECUTOR_COMMANDS = {
  wake: "task_executor_wake",
  runProbe: "task_executor_run_probe",
} as const;

export type QueueWakeTrigger =
  | "taskQueued"
  | "taskStateChanged"
  | "bindingReleased"
  | "inferenceIdle"
  | "modelLoaded"
  | "compactFired"
  | "phaseComplete"
  | "user-start"
  | "sessionRestore"
  | "task-run-finished";

export interface TaskExecutorWakeRequest {
  trigger: QueueWakeTrigger;
  reason?: string;
  modelLoaded?: boolean;
  inferenceBusy?: boolean;
  taskIdScope?: string[];
  allowProbeTasks?: boolean;
  probeOutcome?: "review" | "failed";
}

export interface TaskExecutorDecision {
  started: boolean;
  reason: string;
  trigger: QueueWakeTrigger;
  taskId: string | null;
  promptMessageCount: number;
  systemPromptInjected: boolean;
  taskContextInjected: boolean;
  soulPromptInjected: boolean;
  bindingAcquired: boolean;
  bindingReleased: boolean;
}

export interface TaskExecutorProbeSummary {
  chunk: "T-20b";
  dataRoot: string;
  nextEligibleTaskPicksQueuedCaveman: boolean;
  manualPolicyBlocksWake: boolean;
  bindingAcquired: boolean;
  bindingReleased: boolean;
  queuedToActive: boolean;
  activeToPendingUserReview: boolean;
  activeToFailed: boolean;
  wakeTriggersVerified: boolean;
  wakeTriggerCount: number;
  internalFinishWakeRecognized: boolean;
  startupSessionRestoreWake: boolean;
  modelLoadedGate: boolean;
  inferenceBusyGate: boolean;
  bindingHeldGate: boolean;
  systemPromptInjected: boolean;
  taskContextInjected: boolean;
  soulPromptFromBoot: boolean;
  browserDomConfirmed: boolean;
  reviewTaskId: string;
  failedTaskId: string;
  timestamp: string;
}

function hasTauriRuntime() {
  return Boolean((globalThis as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__);
}

async function fetchJson<T>(path: string): Promise<T> {
  const response = await fetch(path, { cache: "no-store" });
  if (!response.ok) throw new Error(`${path} returned HTTP ${response.status}`);
  return response.json() as Promise<T>;
}

export async function taskExecutorWake(
  request: TaskExecutorWakeRequest,
): Promise<TaskExecutorDecision> {
  if (hasTauriRuntime()) {
    return invoke<TaskExecutorDecision>(TASK_EXECUTOR_COMMANDS.wake, { request });
  }
  throw new Error("task executor wake is only available in Tauri");
}

export async function runTaskExecutorProbe(): Promise<TaskExecutorProbeSummary> {
  if (hasTauriRuntime()) {
    return invoke<TaskExecutorProbeSummary>(TASK_EXECUTOR_COMMANDS.runProbe);
  }
  return fetchJson<TaskExecutorProbeSummary>("/__codedweller/task-executor-verification-state");
}
