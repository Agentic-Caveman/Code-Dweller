import { invoke } from "../diagnostics/transitionInstrumentation";

export const TASK_EXECUTOR_COMMANDS = {
  wake: "task_executor_wake",} as const;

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



function hasTauriRuntime() {
  return Boolean((globalThis as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__);
}


export async function taskExecutorWake(
  request: TaskExecutorWakeRequest,
): Promise<TaskExecutorDecision> {
  if (hasTauriRuntime()) {
    return invoke<TaskExecutorDecision>(TASK_EXECUTOR_COMMANDS.wake, { request });
  }
  throw new Error("task executor wake is only available in Tauri");
}

