import { create } from "zustand";
import { listenExecutionEvents, type ExecutionEvent } from "../ipc/executionStream";
import {
  taskBoardCreateTask,
  taskBoardGetObservations,
  taskBoardIssueBinding,
  taskBoardRejectTask,
  taskBoardRemoveTask,
  taskBoardRunPatchProbe,
  taskBoardRunProbe,
  taskBoardSetStatus,
  taskBoardSnapshot,
  taskBoardVerifyTask,
  type BindingSnapshot,
  type CreateTaskRequest,
  type TaskArchiveResult,
  type TaskBoardPatchProbeSummary,
  type TaskBoardProbeSummary,
  type TaskBoardTask,
  type TaskStatus,
} from "../ipc/taskBoard";

const TASK_BOARD_EVENTS = new Set([
  "taskBoardUpdated",
  "taskQueued",
  "taskStateChanged",
  "taskStarted",
  "taskCompleted",
  "taskCancelled",
  "taskFailed",
  "taskReordered",
  "taskInterruptIntent",
  "lockAcquired",
  "lockReleased",
]);

interface TaskBoardStore {
  tasks: TaskBoardTask[];
  bindings: BindingSnapshot;
  loading: boolean;
  lastError: string | null;
  eventRefreshCount: number;
  pollingDisabled: true;
  observationsByTask: Record<string, unknown[]>;
  loadSnapshot: () => Promise<void>;
  loadObservations: (taskId: string) => Promise<unknown[]>;
  createTask: (request: CreateTaskRequest) => Promise<TaskBoardTask>;
  setStatus: (taskId: string, status: TaskStatus, by?: string) => Promise<TaskBoardTask>;
  verifyTask: (taskId: string) => Promise<TaskBoardTask>;
  rejectTask: (taskId: string, reason: string) => Promise<TaskBoardTask>;
  issueBinding: (agentId: string, taskId: string) => Promise<BindingSnapshot>;
  removeTask: (taskId: string) => Promise<TaskArchiveResult>;
  runProbe: () => Promise<TaskBoardProbeSummary>;
  runPatchProbe: () => Promise<TaskBoardPatchProbeSummary>;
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

let subscribed = false;

export const useTaskBoardStore = create<TaskBoardStore>((set, get) => ({
  tasks: [],
  bindings: { byAgent: { CAVEMAN: null } },
  loading: false,
  lastError: null,
  eventRefreshCount: 0,
  pollingDisabled: true,
  observationsByTask: {},

  loadSnapshot: async () => {
    if (!hasTauriRuntime()) {
      set({ loading: false, lastError: null });
      return;
    }
    set({ loading: true });
    try {
      const snapshot = await taskBoardSnapshot();
      set({
        tasks: snapshot.tasks,
        bindings: snapshot.bindings,
        loading: false,
        lastError: null,
      });
    } catch (error) {
      set({ loading: false, lastError: errorText(error) });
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
        lastError: null,
      }));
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

  setStatus: async (taskId, status, by) => {
    const task = await taskBoardSetStatus(taskId, status, by);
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

  runProbe: async () => {
    const summary = await taskBoardRunProbe();
    await get().loadSnapshot();
    return summary;
  },

  runPatchProbe: async () => {
    const summary = await taskBoardRunPatchProbe();
    await get().loadSnapshot();
    set((state) => ({
      observationsByTask: { ...state.observationsByTask, ...summary.probeObservations },
    }));
    return summary;
  },
}));

export function ensureTaskBoardSubscription() {
  if (subscribed) return;
  subscribed = true;
  void useTaskBoardStore.getState().loadSnapshot();
  if (!hasTauriRuntime()) return;
  void listenExecutionEvents((event) => {
    if (!isTaskBoardEvent(event)) return;
    useTaskBoardStore.setState((state) => ({ eventRefreshCount: state.eventRefreshCount + 1 }));
    void useTaskBoardStore.getState().loadSnapshot();
  }).catch((error) => {
    useTaskBoardStore.setState({ lastError: errorText(error) });
  });
}
