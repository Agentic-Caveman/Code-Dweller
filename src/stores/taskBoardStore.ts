import { create } from "zustand";
import { listenExecutionEvents, type ExecutionEvent } from "../ipc/executionStream";
import {
  taskBoardCreateTask,
  taskBoardIssueBinding,
  taskBoardRemoveTask,
  taskBoardRunProbe,
  taskBoardSetStatus,
  taskBoardSnapshot,
  type BindingSnapshot,
  type CreateTaskRequest,
  type TaskArchiveResult,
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
  loadSnapshot: () => Promise<void>;
  createTask: (request: CreateTaskRequest) => Promise<TaskBoardTask>;
  setStatus: (taskId: string, status: TaskStatus, by?: string) => Promise<TaskBoardTask>;
  issueBinding: (agentId: string, taskId: string) => Promise<BindingSnapshot>;
  removeTask: (taskId: string) => Promise<TaskArchiveResult>;
  runProbe: () => Promise<TaskBoardProbeSummary>;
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
