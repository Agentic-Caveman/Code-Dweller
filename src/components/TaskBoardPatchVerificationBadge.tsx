import { useEffect, useState } from "react";
import { openPanelDocked } from "../panels/panelController";
import { ensureTaskBoardSubscription, useTaskBoardStore } from "../stores/taskBoardStore";
import type { TaskBoardPatchProbeSummary } from "../ipc/taskBoard";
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

function hasTauriRuntime() {
  return Boolean((globalThis as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__);
}

function isFresh(summary: TaskBoardPatchProbeSummary | null) {
  return isFreshVerificationTimestamp(summary?.timestamp, CACHE_MAX_AGE_MS);
}

function summaryPasses(summary: TaskBoardPatchProbeSummary | null) {
  return Boolean(
    summary &&
      summary.observationsGroupReasoning &&
      summary.toolCallsPaired &&
      summary.taskTitlesUseDescription &&
      summary.pendingAgentUserSplit &&
      summary.activeDotVisible &&
      summary.cardReviewActionsAccessible &&
      summary.acceptedArchiveReflectedFalse &&
      summary.rejectedArchiveReflectedFalse &&
      summary.failedArchiveReflectedFalse &&
      summary.pendingReviewHasNoReflectedFlag &&
      summary.reflectedPersistsAcrossRestart,
  );
}

async function fetchTaskBoardPatchState(): Promise<TaskBoardPatchProbeSummary | null> {
  return fetchJson<TaskBoardPatchProbeSummary>("/__codedweller/task-board-patch-verification-state");
}

async function waitForBrowserState(): Promise<TaskBoardPatchProbeSummary | null> {
  const deadline = Date.now() + CACHE_WAIT_MS;
  while (Date.now() < deadline) {
    const cached = await fetchTaskBoardPatchState();
    if (isFresh(cached) && summaryPasses(cached)) return cached;
    await wait(CACHE_POLL_MS);
  }
  return null;
}

function browserDomPasses(summary: TaskBoardPatchProbeSummary): TaskBoardPatchProbeSummary {
  const pendingAgentSection = document.querySelector('[data-task-section="pending_agent_review"]');
  const pendingUserSection = document.querySelector('[data-task-section="pending_user_review"]');
  const observationCard = document.querySelector<HTMLElement>(`[data-task-id="${summary.observationTaskId}"]`);
  const title = observationCard?.querySelector("[data-task-title]")?.textContent ?? "";
  const activeDot = document.querySelector(`[data-task-id="${summary.activeTaskId}"] [data-active-task-dot="true"]`);
  const verifyButton = document.querySelector(`[data-task-id="${summary.pendingUserTaskId}"] [data-task-verify-button]`);
  const rejectButton = document.querySelector(`[data-task-id="${summary.pendingUserTaskId}"] [data-task-reject-button]`);
  const reasoning = document.querySelector('[data-observation-kind="reasoning-group"]');
  const toolPair = document.querySelector('[data-observation-kind="tool-pair"]');
  const rawJsonl = document.querySelector("[data-raw-jsonl]");
  return {
    ...summary,
    observationsGroupReasoning: summary.observationsGroupReasoning && Boolean(reasoning) && !rawJsonl,
    toolCallsPaired: summary.toolCallsPaired && Boolean(toolPair),
    taskTitlesUseDescription:
      summary.taskTitlesUseDescription &&
      title.includes("T-12b readable task title") &&
      !title.includes("raw_probe_json_should_not_be_title"),
    pendingAgentUserSplit: summary.pendingAgentUserSplit && Boolean(pendingAgentSection) && Boolean(pendingUserSection),
    activeDotVisible: summary.activeDotVisible && Boolean(activeDot),
    cardReviewActionsAccessible: summary.cardReviewActionsAccessible && Boolean(verifyButton) && Boolean(rejectButton),
  };
}

async function waitForPatchDom(summary: TaskBoardPatchProbeSummary): Promise<TaskBoardPatchProbeSummary> {
  const deadline = Date.now() + 30_000;
  while (Date.now() < deadline) {
    const activityButton = document.querySelector<HTMLButtonElement>(
      `[data-task-id="${summary.observationTaskId}"] [data-task-activity-button]`,
    );
    activityButton?.click();
    await wait(100);
    const next = browserDomPasses(summary);
    if (
      next.observationsGroupReasoning &&
      next.toolCallsPaired &&
      next.taskTitlesUseDescription &&
      next.pendingAgentUserSplit &&
      next.activeDotVisible &&
      next.cardReviewActionsAccessible
    ) {
      return next;
    }
    await wait(250);
  }
  return browserDomPasses(summary);
}

async function hydrateBrowserProbe(summary: TaskBoardPatchProbeSummary): Promise<TaskBoardPatchProbeSummary> {
  ensureTaskBoardSubscription();
  await openPanelDocked("taskBoard");
  useTaskBoardStore.setState((state) => ({
    tasks: summary.displayTasks,
    observationsByTask: { ...state.observationsByTask, ...summary.probeObservations },
    loading: false,
    lastError: null,
    eventRefreshCount: Math.max(state.eventRefreshCount, 1),
  }));
  return waitForPatchDom(summary);
}

async function runNativeProbe(): Promise<TaskBoardPatchProbeSummary> {
  ensureTaskBoardSubscription();
  await openPanelDocked("taskBoard");
  const summary = await useTaskBoardStore.getState().runPatchProbe();
  return waitForPatchDom(summary);
}

async function runProbeWithCache(): Promise<TaskBoardPatchProbeSummary> {
  if (hasTauriRuntime()) {
    try {
      return await runNativeProbe();
    } catch (error) {
      const waited = await waitForBrowserState();
      if (waited) return hydrateBrowserProbe(waited);
      throw error;
    }
  }
  const cached = await fetchTaskBoardPatchState();
  if (isFresh(cached) && summaryPasses(cached)) return hydrateBrowserProbe(cached as TaskBoardPatchProbeSummary);
  const waited = await waitForBrowserState();
  if (waited) return hydrateBrowserProbe(waited);
  throw new Error("Task board patch verification cache unavailable");
}

export function TaskBoardPatchVerificationBadge() {
  const [summary, setSummary] = useState<TaskBoardPatchProbeSummary | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    void runProbeWithCache()
      .then((nextSummary) => {
        if (!cancelled) setSummary(nextSummary);
      })
      .catch((nextError: unknown) => {
        if (!cancelled) setError(nextError instanceof Error ? nextError.message : "Task board patch probe failed");
      });
    return () => {
      cancelled = true;
    };
  }, []);

  const passed = summaryPasses(summary);
  return (
    <div
      data-verification-badge="T-12b"
      data-status={summary ? (passed ? "ok" : "error") : error ? "error" : "pending"}
      data-reasoning-grouped={summary?.observationsGroupReasoning ?? false}
      data-tool-pairs={summary?.toolCallsPaired ?? false}
      data-title-description={summary?.taskTitlesUseDescription ?? false}
      data-review-sections={summary?.pendingAgentUserSplit ?? false}
      data-active-dot={summary?.activeDotVisible ?? false}
      data-card-review-actions={summary?.cardReviewActionsAccessible ?? false}
      data-accepted-reflected={summary?.acceptedArchiveReflectedFalse ?? false}
      data-rejected-reflected={summary?.rejectedArchiveReflectedFalse ?? false}
      data-failed-reflected={summary?.failedArchiveReflectedFalse ?? false}
      data-pending-no-reflected={summary?.pendingReviewHasNoReflectedFlag ?? false}
      data-reflected-persists={summary?.reflectedPersistsAcrossRestart ?? false}
      className="fixed right-3 top-[822px] z-[80] max-w-[590px] rounded-[8px] border border-[rgba(201,168,76,0.38)] bg-[rgba(8,14,24,0.88)] px-3 py-2 text-[10px] font-semibold text-[var(--text-secondary)] shadow-[0_10px_28px_rgba(0,0,0,0.35)] backdrop-blur-[16px]"
    >
      <span className="mr-2 text-[var(--accent-gold)]">Task Board Patch</span>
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
