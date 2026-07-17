import { create } from "zustand";
import { listenExecutionEvents, type ExecutionEvent } from "../ipc/executionStream";
import { subAgentSnapshot, type AgentLaneRecord, type SubAgentSnapshot } from "../ipc/subAgents";
import {
  taskBoardCreateTask,
  taskBoardCancel,
  taskBoardDenyExternalRead,
  taskBoardExternalReadGrantHistory,
  taskBoardFailureDecision,
  taskBoardGetObservations,
  taskBoardGrantExternalRead,
  taskBoardIssueBinding,
  taskBoardRejectTask,
  taskBoardRetryInterrupted,
  taskBoardRemoveTask,
  taskBoardSetStatus,
  taskBoardSnapshot,
  taskBoardStartTask,
  taskBoardSubmitInterruptedResult,
  taskBoardVerifyTask,
  type BindingSnapshot,
  type CreateTaskRequest,
  type FailureLaneDecision,
  type ExternalReadGrantRecord,
  type TaskArchiveResult,
  type TaskAttempt,
  type TaskBoardTask,
  type TaskCancellationScope,
  type TaskStatus,
} from "../ipc/taskBoard";

function browserTaskFixtures(): TaskBoardTask[] {
  return [
    browserTask("T-01", "Gate planning skill on send-path", "active", "3 steps - 1m elapsed"),
    browserTask("T-02", "Wire injector behind feature flag", "queued", "2 steps"),
    browserTask("T-03", "Verify cave path matches disk truth", "queued", "4 steps - blocks on T-01"),
    browserTask("T-04", "Pulse: nightly memory compaction", "interrupted", "interrupted - inspect or retry"),
    browserTask("T-00", "Trim FAFO bypass from inference", "completed", "5 steps - 4m 12s"),
  ];
}

function browserTask(taskId: string, description: string, status: TaskStatus, priority: string): TaskBoardTask {
  return {
    id: `browser-${taskId}`,
    taskId,
    description: `PLACEHOLDER: ${description}`,
    status,
    created: "2026-06-03T07:30:00.000Z",
    source: "browser-design-fixture",
    priority,
    stateHistory: [] };
}

const TASK_BOARD_EVENTS = new Set([
  "taskBoardUpdated",
  "taskQueued",
  "taskStateChanged",
  "taskStarted",
  "taskCompleted",
  "taskCancelled",
  "taskFailed",
  "lockAcquired",
  "lockReleased",
]);

interface TaskBoardStore {
  tasks: TaskBoardTask[];
  bindings: BindingSnapshot;
  currentAttempts: Record<string, TaskAttempt>;
  loading: boolean;
  lastError: string | null;
  eventRefreshCount: number;
  pollingDisabled: true;
  observationsByTask: Record<string, unknown[]>;
  subAgentLanes: AgentLaneRecord[];
  subAgentPhaseRegistry: unknown | null;
  subAgentParentTaskId: string | null;
  subAgentPlanSummary: string | null;
  subAgentLoaded: boolean;
  externalReadGrantHistory: ExternalReadGrantRecord[];
  loadSnapshot: () => Promise<void>;
  loadExternalReadGrantHistory: () => Promise<ExternalReadGrantRecord[]>;
  loadSubAgentSnapshot: () => Promise<SubAgentSnapshot>;
  loadObservations: (taskId: string) => Promise<unknown[]>;
  createTask: (request: CreateTaskRequest) => Promise<TaskBoardTask>;
  startTask: (taskId: string) => Promise<TaskBoardTask>;
  setStatus: (taskId: string, status: TaskStatus, by?: string) => Promise<TaskBoardTask>;
  cancelTask: (taskId: string, scope: TaskCancellationScope, reason?: string) => Promise<string[]>;
  retryInterrupted: (taskId: string) => Promise<TaskBoardTask>;
  submitInterruptedResult: (taskId: string, summary: string) => Promise<TaskBoardTask>;
  verifyTask: (taskId: string) => Promise<TaskBoardTask>;
  rejectTask: (taskId: string, reason: string) => Promise<TaskBoardTask>;
  failureDecision: (taskId: string, decision: FailureLaneDecision) => Promise<TaskBoardTask>;
  grantExternalRead: (taskId: string) => Promise<TaskBoardTask>;
  denyExternalRead: (taskId: string, reason: string) => Promise<TaskBoardTask>;
  issueBinding: (agentId: string, taskId: string) => Promise<BindingSnapshot>;
  removeTask: (taskId: string) => Promise<TaskArchiveResult>;
}

function errorText(error: unknown): string {
  if (error instanceof Error) return error.message;
  return String(error);
}

function isTaskBoardEvent(event: ExecutionEvent): boolean {
  return TASK_BOARD_EVENTS.has(String(event.type));
}

function hasTauriRuntime() {
  return Boolean((globalThis as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__);
}

let subscribedUnlisten: (() => void) | null = null;

export const useTaskBoardStore = create<TaskBoardStore>((set, get) => ({
  tasks: [],
  bindings: { byAgent: { CAVEMAN: null } },
  currentAttempts: {},
  loading: false,
  lastError: null,
  eventRefreshCount: 0,
  pollingDisabled: true,
  observationsByTask: {},
  subAgentLanes: [],
  subAgentPhaseRegistry: null,
  subAgentParentTaskId: null,
  subAgentPlanSummary: null,
  subAgentLoaded: false,
  externalReadGrantHistory: [],

  loadSnapshot: async () => {
    if (!hasTauriRuntime()) {
      if (import.meta.env.DEV) {
        set((state) => ({
          tasks: state.tasks.length > 0 ? state.tasks : browserTaskFixtures(),
          bindings: { byAgent: { CAVEMAN: "T-01" } },
          currentAttempts: {},
          loading: false,
          lastError: null }));
      } else {
        set({
          loading: false,
          lastError: "Task board requires the Tauri runtime.",
        });
      }
      return;
    }
    set({ loading: true });
    try {
      const snapshot = await taskBoardSnapshot();
      const externalReadGrantHistory = await taskBoardExternalReadGrantHistory();
      set({
        tasks: snapshot.tasks,
        bindings: snapshot.bindings,
        currentAttempts: snapshot.currentAttempts,
        externalReadGrantHistory,
        loading: false,
        lastError: null });
    } catch (error) {
      set({ loading: false, lastError: errorText(error) });
    }
  },

  loadExternalReadGrantHistory: async () => {
    if (!hasTauriRuntime()) return get().externalReadGrantHistory;
    try {
      const externalReadGrantHistory = await taskBoardExternalReadGrantHistory();
      set({ externalReadGrantHistory, lastError: null });
      return externalReadGrantHistory;
    } catch (error) {
      set({ lastError: errorText(error) });
      return get().externalReadGrantHistory;
    }
  },

  loadSubAgentSnapshot: async () => {
    set({ loading: true, lastError: null });
    try {
      const snapshot = await subAgentSnapshot();
      set({
        subAgentLanes: snapshot.lanes,
        subAgentPhaseRegistry: snapshot.phaseRegistry ?? null,
        subAgentParentTaskId: snapshot.parentTaskId ?? null,
        subAgentPlanSummary: snapshot.planSummary ?? null,
        subAgentLoaded: true,
        loading: false });
      return snapshot;
    } catch (error) {
      set({ loading: false, lastError: errorText(error) });
      throw error;
    }
  },

  loadObservations: async (taskId) => {
    if (!hasTauriRuntime()) {
      return get().observationsByTask[taskId] ?? [];
    }
    try {
      const observations = await taskBoardGetObservations(taskId);
      set((state) => ({
        observationsByTask: { ...state.observationsByTask, [taskId]: observations },
        lastError: null }));
      return observations;
    } catch (error) {
      set({ lastError: errorText(error) });
      return [];
    }
  },

  createTask: async (request) => {
    const task = await taskBoardCreateTask(request);
    await get().loadSnapshot();
    return task;
  },

  startTask: async (taskId) => {
    const task = await taskBoardStartTask(taskId);
    await get().loadSnapshot();
    return task;
  },

  setStatus: async (taskId, status, by) => {
    const task = await taskBoardSetStatus(taskId, status, by);
    await get().loadSnapshot();
    return task;
  },

  cancelTask: async (taskId, scope, reason) => {
    const result = await taskBoardCancel(taskId, scope, reason);
    await get().loadSnapshot();
    return result.taskIds;
  },

  retryInterrupted: async (taskId) => {
    const task = await taskBoardRetryInterrupted(taskId);
    await get().loadSnapshot();
    return task;
  },

  submitInterruptedResult: async (taskId, summary) => {
    const task = await taskBoardSubmitInterruptedResult(taskId, summary);
    await get().loadSnapshot();
    return task;
  },

  verifyTask: async (taskId) => {
    const task = await taskBoardVerifyTask(taskId);
    await get().loadSnapshot();
    return task;
  },

  rejectTask: async (taskId, reason) => {
    const task = await taskBoardRejectTask(taskId, reason);
    await get().loadSnapshot();
    return task;
  },

  failureDecision: async (taskId, decision) => {
    const task = await taskBoardFailureDecision(taskId, decision);
    await get().loadSnapshot();
    return task;
  },

  grantExternalRead: async (taskId) => {
    const task = await taskBoardGrantExternalRead(taskId);
    await get().loadSnapshot();
    await get().loadExternalReadGrantHistory();
    return task;
  },

  denyExternalRead: async (taskId, reason) => {
    const task = await taskBoardDenyExternalRead(taskId, reason);
    await get().loadSnapshot();
    await get().loadExternalReadGrantHistory();
    return task;
  },

  issueBinding: async (agentId, taskId) => {
    const bindings = await taskBoardIssueBinding(agentId, taskId);
    await get().loadSnapshot();
    return bindings;
  },

  removeTask: async (taskId) => {
    const result = await taskBoardRemoveTask(taskId);
    await get().loadSnapshot();
    return result;
  },
}));

export function ensureTaskBoardSubscription() {
  if (subscribedUnlisten) return;
  void useTaskBoardStore.getState().loadSnapshot();
  if (!hasTauriRuntime()) return;
  listenExecutionEvents((event) => {
    if (!isTaskBoardEvent(event)) return;
    useTaskBoardStore.setState((state) => ({ eventRefreshCount: state.eventRefreshCount + 1 }));
    void useTaskBoardStore.getState().loadSnapshot();
  }).then((unlisten) => {
    subscribedUnlisten = unlisten;
  }).catch((error) => {
    useTaskBoardStore.setState({ lastError: errorText(error) });
  });
}


if (import.meta.hot) {
  import.meta.hot.dispose(() => {
    subscribedUnlisten?.();
  });
}
