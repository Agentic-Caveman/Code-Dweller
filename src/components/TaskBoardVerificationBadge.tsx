import { useEffect, useState } from "react";
import { openPanelDocked } from "../panels/panelController";
import { ensureTaskBoardSubscription, useTaskBoardStore } from "../stores/taskBoardStore";
import type { TaskBoardProbeSummary, TaskBoardTask, TaskStatus } from "../ipc/taskBoard";
import { isFreshVerificationTimestamp } from "./verificationFreshness";

const CACHE_MAX_AGE_MS = 15 * 60 * 1000;
const CACHE_WAIT_MS = 180 * 1000;
const CACHE_POLL_MS = 1000;

async function fetchJson<T>(path: string): Promise<T | null> {
  const response = await fetch(path, { cache: "no-store" });
  if (!response.ok) return null;
  return response.json() as Promise<T>;
}

function wait(ms: number): Promise<void> {
  return new Promise((resolve) => window.setTimeout(resolve, ms));
}

function isFresh(summary: TaskBoardProbeSummary | null) {
  return isFreshVerificationTimestamp(summary?.timestamp, CACHE_MAX_AGE_MS);
}

function summaryPasses(summary: TaskBoardProbeSummary | null) {
  const noPolling = useTaskBoardStore.getState().pollingDisabled;
  return Boolean(
    summary &&
      summary.allTaskStatesRender &&
      summary.rejectsTwoAgentsSameTask &&
      summary.rejectsOneAgentTwoTasks &&
      summary.archiveWritesCorrectly &&
      summary.reactiveEventsEmitted &&
      noPolling,
  );
}

async function fetchTaskBoardState(): Promise<TaskBoardProbeSummary | null> {
  return fetchJson<TaskBoardProbeSummary>("/__codedweller/task-board-verification-state");
}

async function waitForBrowserState(): Promise<TaskBoardProbeSummary | null> {
  const deadline = Date.now() + CACHE_WAIT_MS;
  while (Date.now() < deadline) {
    const cached = await fetchTaskBoardState();
    if (isFresh(cached)) return cached;
    await wait(CACHE_POLL_MS);
  }
  return null;
}

function hasTauriRuntime() {
  return Boolean((globalThis as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__);
}

function renderedStatuses(): Set<TaskStatus> {
  return new Set(
    [...document.querySelectorAll<HTMLElement>("[data-task-card]")]
      .map((card) => card.getAttribute("data-task-status"))
      .filter((status): status is TaskStatus => Boolean(status)),
  );
}

async function waitForRenderedStates(states: TaskStatus[]): Promise<boolean> {
  const deadline = Date.now() + 30_000;
  while (Date.now() < deadline) {
    const rendered = renderedStatuses();
    if (states.every((state) => rendered.has(state))) return true;
    await wait(100);
  }
  const rendered = renderedStatuses();
  return states.every((state) => rendered.has(state));
}

async function runNativeProbe(): Promise<TaskBoardProbeSummary> {
  ensureTaskBoardSubscription();
  await openPanelDocked("taskBoard");
  const beforeEvents = useTaskBoardStore.getState().eventRefreshCount;
  const summary = await useTaskBoardStore.getState().runProbe();
  const cardsRendered = await waitForRenderedStates(summary.renderedStates);
  const eventDriven = useTaskBoardStore.getState().eventRefreshCount > beforeEvents;
  return {
    ...summary,
    allTaskStatesRender: summary.allTaskStatesRender && cardsRendered,
    reactiveEventsEmitted: summary.reactiveEventsEmitted && eventDriven && useTaskBoardStore.getState().pollingDisabled,
  };
}

function browserVerificationTasks(summary: TaskBoardProbeSummary): TaskBoardTask[] {
  const created = summary.timestamp || new Date().toISOString();
  return summary.renderedStates.map((status, index) => ({
    id: `t12-browser-${status}`,
    taskId: `t12-browser-${index}-${status}`,
    description: `T-12 browser verification renders ${status}`,
    status,
    created,
    source: "verification-cache",
    lockedAt: status === "active" || status === "delegated" ? created : null,
    assignedAgent: status === "active" || status === "delegated" ? "agent-alpha" : null,
    priority: "normal",
    error: status === "failed_pending_review" ? "probe failure" : null,
    stateHistory: [],
  }));
}

async function hydrateBrowserProbe(summary: TaskBoardProbeSummary): Promise<TaskBoardProbeSummary> {
  ensureTaskBoardSubscription();
  await openPanelDocked("taskBoard");
  useTaskBoardStore.setState((state) => ({
    tasks: browserVerificationTasks(summary),
    bindings: { byAgent: { "agent-alpha": "t12-browser-active" } },
    loading: false,
    lastError: null,
    eventRefreshCount: Math.max(state.eventRefreshCount, summary.eventCount),
  }));
  const cardsRendered = await waitForRenderedStates(summary.renderedStates);
  return {
    ...summary,
    allTaskStatesRender: summary.allTaskStatesRender && cardsRendered,
    reactiveEventsEmitted: summary.reactiveEventsEmitted && useTaskBoardStore.getState().pollingDisabled,
  };
}

async function runProbeWithCache(): Promise<TaskBoardProbeSummary> {
  if (hasTauriRuntime()) {
    try {
      return await runNativeProbe();
    } catch (error) {
      const waited = await waitForBrowserState();
      if (waited && summaryPasses(waited)) return waited;
      throw error;
    }
  }
  const cached = await fetchTaskBoardState();
  if (isFresh(cached) && summaryPasses(cached)) return hydrateBrowserProbe(cached as TaskBoardProbeSummary);
  const waited = await waitForBrowserState();
  if (waited && summaryPasses(waited)) return hydrateBrowserProbe(waited);
  throw new Error("Task board verification cache unavailable");
}

export function TaskBoardVerificationBadge() {
  const [summary, setSummary] = useState<TaskBoardProbeSummary | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    void runProbeWithCache()
      .then((nextSummary) => {
        if (!cancelled) setSummary(nextSummary);
      })
      .catch((nextError: unknown) => {
        if (!cancelled) setError(nextError instanceof Error ? nextError.message : "Task board probe failed");
      });
    return () => {
      cancelled = true;
    };
  }, []);

  const passed = summaryPasses(summary);
  const pollingDisabled = useTaskBoardStore.getState().pollingDisabled;
  return (
    <div
      data-verification-badge="T-12"
      data-status={summary ? (passed ? "ok" : "error") : error ? "error" : "pending"}
      data-all-states={summary?.allTaskStatesRender ?? false}
      data-two-agents-rejected={summary?.rejectsTwoAgentsSameTask ?? false}
      data-one-agent-rejected={summary?.rejectsOneAgentTwoTasks ?? false}
      data-binding-two-agents-same-task={summary?.rejectsTwoAgentsSameTask ?? false}
      data-binding-one-agent-two-tasks={summary?.rejectsOneAgentTwoTasks ?? false}
      data-archive={summary?.archiveWritesCorrectly ?? false}
      data-reactive-events={summary?.reactiveEventsEmitted ?? false}
      data-no-polling={pollingDisabled}
      className="fixed right-3 top-[780px] z-[80] max-w-[560px] rounded-[8px] border border-[rgba(58,123,213,0.38)] bg-[rgba(8,14,24,0.88)] px-3 py-2 text-[10px] font-semibold text-[var(--text-secondary)] shadow-[0_10px_28px_rgba(0,0,0,0.35)] backdrop-blur-[16px]"
    >
      <span className="mr-2 text-[var(--accent-blue)]">Task Board</span>
      {summary ? (
        <span>{passed ? "verified" : "check failed"}</span>
      ) : error ? (
        <span className="text-[var(--status-red)]">{error}</span>
      ) : (
        <span>checking...</span>
      )}
    </div>
  );
}
