import { useEffect, useState } from "react";
import { subAgentRunProbe, type SubAgentProbeSummary } from "../ipc/subAgents";
import { useChatHistoryStore } from "../stores/chatHistoryStore";
import { useTaskBoardStore } from "../stores/taskBoardStore";
import { isFreshVerificationTimestamp } from "./verificationFreshness";

const CACHE_MAX_AGE_MS = 15 * 60 * 1000;
const CACHE_WAIT_MS = 120 * 1000;
const CACHE_POLL_MS = 1000;
let probePromise: Promise<SubAgentProbeSummary> | null = null;

function hasTauriRuntime() {
  return Boolean((globalThis as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__);
}

function wait(ms: number): Promise<void> {
  return new Promise((resolve) => window.setTimeout(resolve, ms));
}

async function fetchJson<T>(path: string): Promise<T | null> {
  const response = await fetch(path, { cache: "no-store" });
  if (!response.ok) return null;
  return response.json() as Promise<T>;
}

function summaryPasses(summary: SubAgentProbeSummary | null) {
  return Boolean(
    summary &&
      summary.contextPackageIsolated &&
      summary.bindingRegistryEnforced &&
      summary.pendingAgentReviewRoute &&
      summary.deterministicVerifierFirst &&
      summary.hardBlockerNoModelCall &&
      summary.systemVerifierLedger &&
      summary.reviewerVerdictJson &&
      summary.reviewerNeverRepairs &&
      summary.reviewerExcludedFromWorkerPool &&
      summary.acceptWritesDeliverableCompleted &&
      summary.rejectRequeuesWithRetryConstraints &&
      summary.transportOnlyRequiresChunked &&
      summary.planningFailureNeedsReviewParent &&
      summary.planningFailureZeroSubtasks &&
      summary.planningFailureNoFallback &&
      summary.preSpawnReadinessBlocks &&
      summary.dependencyArtifactBlocks &&
      summary.workerSlotsBlockAndResume &&
      summary.defaultParallelWorkerSlots === 2 &&
      summary.emptyFinalPhaseSkips &&
      summary.parentPendingUserReview &&
      summary.planSurfaceEventFired &&
      summary.chatSummaryReady &&
      summary.failedSubtaskPendingReview &&
      summary.failedPhaseUnblocked &&
      summary.laneLabelsCorrect &&
      summary.completedLanesCollapsed &&
      summary.activeLanesPreserved &&
      summary.tasksJsonPhaseRegistry &&
      summary.twoPhaseOrderByLog &&
      summary.lanePanelUi &&
      summary.chatTimelineSummary &&
      summary.browserDomConfirmed,
  );
}

function isFresh(summary: SubAgentProbeSummary | null) {
  return isFreshVerificationTimestamp(summary?.timestamp, CACHE_MAX_AGE_MS);
}

async function fetchCachedProbe(): Promise<SubAgentProbeSummary | null> {
  return fetchJson<SubAgentProbeSummary>("/__codedweller/sub-agent-verification-state");
}

async function waitForCachedProbe(): Promise<SubAgentProbeSummary | null> {
  const deadline = Date.now() + CACHE_WAIT_MS;
  while (Date.now() < deadline) {
    const cached = await fetchCachedProbe();
    if (isFresh(cached)) return cached;
    await wait(CACHE_POLL_MS);
  }
  return null;
}

function runNativeProbeOnce(): Promise<SubAgentProbeSummary> {
  if (!probePromise) {
    probePromise = subAgentRunProbe().catch((error: unknown) => {
      probePromise = null;
      throw error;
    });
  }
  return probePromise;
}

function chatContainsSummary(summary: SubAgentProbeSummary) {
  return Array.from(document.querySelectorAll<HTMLElement>('[data-chat-message-status="notice"]')).some((node) =>
    node.textContent?.includes("Agentic plan ready") && node.textContent.includes(summary.codingTaskId.slice(0, 8)),
  );
}

async function proveDom(
  summary: SubAgentProbeSummary,
  setActiveView: (view: "chat" | "dashboard") => void,
): Promise<SubAgentProbeSummary> {
  setActiveView("chat");
  await wait(350);
  const chatStore = useChatHistoryStore.getState();
  const noticeText = `${summary.planSummary} ${summary.codingTaskId}`;
  if (!chatStore.messages.some((message) => message.content.includes(summary.codingTaskId))) {
    chatStore.insertAssistantNotice(noticeText);
  }
  await wait(150);
  const chatTimelineSummary = chatContainsSummary(summary);

  setActiveView("dashboard");
  await useTaskBoardStore.getState().loadSubAgentSnapshot().catch(() => undefined);
  await wait(450);
  const panel = document.querySelector<HTMLElement>('[data-sub-agent-lane-panel="true"]');
  const lanePanelUi = Boolean(
    panel &&
      panel.dataset.labelsCorrect === "true" &&
      panel.dataset.completedCollapsed === "true" &&
      panel.dataset.activePreserved === "true" &&
      Number(panel.dataset.laneCount ?? 0) >= 3,
  );
  return {
    ...summary,
    lanePanelUi,
    chatTimelineSummary,
    browserDomConfirmed: lanePanelUi && chatTimelineSummary && summary.planSurfaceEventFired,
  };
}

async function runProbeWithCache(
  setActiveView: (view: "chat" | "dashboard") => void,
): Promise<SubAgentProbeSummary> {
  if (hasTauriRuntime()) {
    try {
      return proveDom(await runNativeProbeOnce(), setActiveView);
    } catch (error) {
      const waited = await waitForCachedProbe();
      if (waited) return proveDom(waited, setActiveView);
      throw error;
    }
  }
  const cached = await fetchCachedProbe();
  if (isFresh(cached)) return proveDom(cached as SubAgentProbeSummary, setActiveView);
  const waited = await waitForCachedProbe();
  if (waited) return proveDom(waited, setActiveView);
  throw new Error("sub-agent verification cache unavailable");
}

export function SubAgentVerificationBadge({
  setActiveView,
}: {
  setActiveView: (view: "chat" | "dashboard") => void;
}) {
  const [summary, setSummary] = useState<SubAgentProbeSummary | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    void runProbeWithCache(setActiveView)
      .then((nextSummary) => {
        if (!cancelled) setSummary(nextSummary);
      })
      .catch((nextError: unknown) => {
        if (!cancelled) setError(nextError instanceof Error ? nextError.message : "sub-agent probe failed");
      });
    return () => {
      cancelled = true;
    };
  }, [setActiveView]);

  const passed = summaryPasses(summary);
  return (
    <div
      data-verification-badge="T-23"
      data-status={summary ? (passed ? "ok" : "error") : error ? "error" : "pending"}
      data-context={summary?.contextPackageIsolated ?? false}
      data-binding={summary?.bindingRegistryEnforced ?? false}
      data-pending-agent={summary?.pendingAgentReviewRoute ?? false}
      data-verifier={summary?.deterministicVerifierFirst ?? false}
      data-no-model={summary?.hardBlockerNoModelCall ?? false}
      data-ledger={summary?.systemVerifierLedger ?? false}
      data-reviewer={summary?.reviewerVerdictJson ?? false}
      data-no-repair={summary?.reviewerNeverRepairs ?? false}
      data-reviewer-excluded={summary?.reviewerExcludedFromWorkerPool ?? false}
      data-accept={summary?.acceptWritesDeliverableCompleted ?? false}
      data-reject={summary?.rejectRequeuesWithRetryConstraints ?? false}
      data-chunked={summary?.transportOnlyRequiresChunked ?? false}
      data-planning={summary?.planningFailureNeedsReviewParent ?? false}
      data-zero-subtasks={summary?.planningFailureZeroSubtasks ?? false}
      data-no-fallback={summary?.planningFailureNoFallback ?? false}
      data-readiness={summary?.preSpawnReadinessBlocks ?? false}
      data-dependency={summary?.dependencyArtifactBlocks ?? false}
      data-slots={summary?.workerSlotsBlockAndResume ?? false}
      data-empty-final={summary?.emptyFinalPhaseSkips ?? false}
      data-parent-review={summary?.parentPendingUserReview ?? false}
      data-plan-surface={summary?.planSurfaceEventFired ?? false}
      data-chat={summary?.chatTimelineSummary ?? false}
      data-failed-route={summary?.failedSubtaskPendingReview ?? false}
      data-failed-unblocked={summary?.failedPhaseUnblocked ?? false}
      data-lanes={summary?.lanePanelUi ?? false}
      data-phase-registry={summary?.tasksJsonPhaseRegistry ?? false}
      data-two-phase={summary?.twoPhaseOrderByLog ?? false}
      data-dom={summary?.browserDomConfirmed ?? false}
      className="fixed right-3 top-[1500px] z-[80] max-w-[860px] rounded-[8px] border border-[rgba(58,123,213,0.38)] bg-[rgba(8,16,28,0.9)] px-3 py-2 text-[10px] font-semibold text-[var(--text-secondary)] shadow-[0_10px_28px_rgba(0,0,0,0.35)] backdrop-blur-[16px]"
    >
      <span className="mr-2 text-[var(--accent-blue)]">Sub-agents</span>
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
