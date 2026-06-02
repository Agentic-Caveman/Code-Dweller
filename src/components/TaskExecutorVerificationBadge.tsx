import { useEffect, useState } from "react";
import { runTaskExecutorProbe, type TaskExecutorProbeSummary } from "../ipc/taskExecutor";
import { isFreshVerificationTimestamp } from "./verificationFreshness";

const CACHE_MAX_AGE_MS = 15 * 60 * 1000;
const CACHE_WAIT_MS = 120 * 1000;
const CACHE_POLL_MS = 1000;
let probePromise: Promise<TaskExecutorProbeSummary> | null = null;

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

function isFresh(summary: TaskExecutorProbeSummary | null) {
  return isFreshVerificationTimestamp(summary?.timestamp, CACHE_MAX_AGE_MS);
}

function summaryPasses(summary: TaskExecutorProbeSummary | null) {
  return Boolean(
    summary &&
      summary.nextEligibleTaskPicksQueuedCaveman &&
      summary.manualPolicyBlocksWake &&
      summary.bindingAcquired &&
      summary.bindingReleased &&
      summary.queuedToActive &&
      summary.activeToPendingUserReview &&
      summary.activeToFailed &&
      summary.wakeTriggersVerified &&
      summary.wakeTriggerCount === 9 &&
      summary.internalFinishWakeRecognized &&
      summary.startupSessionRestoreWake &&
      summary.modelLoadedGate &&
      summary.inferenceBusyGate &&
      summary.bindingHeldGate &&
      summary.systemPromptInjected &&
      summary.taskContextInjected &&
      summary.soulPromptFromBoot &&
      summary.browserDomConfirmed,
  );
}

async function fetchCachedProbe(): Promise<TaskExecutorProbeSummary | null> {
  return fetchJson<TaskExecutorProbeSummary>("/__codedweller/task-executor-verification-state");
}

async function waitForCachedProbe(): Promise<TaskExecutorProbeSummary | null> {
  const deadline = Date.now() + CACHE_WAIT_MS;
  while (Date.now() < deadline) {
    const cached = await fetchCachedProbe();
    if (isFresh(cached)) return cached;
    await wait(CACHE_POLL_MS);
  }
  return null;
}

async function proveDom(summary: TaskExecutorProbeSummary): Promise<TaskExecutorProbeSummary> {
  await wait(100);
  return {
    ...summary,
    browserDomConfirmed: Boolean(
      document.querySelector("main") &&
        summary.nextEligibleTaskPicksQueuedCaveman &&
        summary.bindingAcquired &&
        summary.bindingReleased &&
        summary.systemPromptInjected &&
        summary.taskContextInjected &&
        summary.soulPromptFromBoot,
    ),
  };
}

function runNativeProbeOnce(): Promise<TaskExecutorProbeSummary> {
  if (!probePromise) {
    probePromise = runTaskExecutorProbe().catch((error: unknown) => {
      probePromise = null;
      throw error;
    });
  }
  return probePromise;
}

async function runProbeWithCache(): Promise<TaskExecutorProbeSummary> {
  if (hasTauriRuntime()) {
    try {
      return proveDom(await runNativeProbeOnce());
    } catch (error) {
      const waited = await waitForCachedProbe();
      if (waited) return proveDom(waited);
      throw error;
    }
  }
  const cached = await fetchCachedProbe();
  if (isFresh(cached)) return proveDom(cached as TaskExecutorProbeSummary);
  const waited = await waitForCachedProbe();
  if (waited) return proveDom(waited);
  throw new Error("task executor verification cache unavailable");
}

export function TaskExecutorVerificationBadge() {
  const [summary, setSummary] = useState<TaskExecutorProbeSummary | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    void runProbeWithCache()
      .then((nextSummary) => {
        if (!cancelled) setSummary(nextSummary);
      })
      .catch((nextError: unknown) => {
        if (!cancelled) {
          setError(nextError instanceof Error ? nextError.message : "task executor probe failed");
        }
      });
    return () => {
      cancelled = true;
    };
  }, []);

  const passed = summaryPasses(summary);
  return (
    <div
      data-verification-badge="T-20b"
      data-status={summary ? (passed ? "ok" : "error") : error ? "error" : "pending"}
      data-next-eligible={summary?.nextEligibleTaskPicksQueuedCaveman ?? false}
      data-manual-policy={summary?.manualPolicyBlocksWake ?? false}
      data-binding={summary?.bindingAcquired ?? false}
      data-release={summary?.bindingReleased ?? false}
      data-queued-active={summary?.queuedToActive ?? false}
      data-review={summary?.activeToPendingUserReview ?? false}
      data-failed={summary?.activeToFailed ?? false}
      data-wakes={summary?.wakeTriggersVerified ?? false}
      data-wake-count={summary?.wakeTriggerCount ?? 0}
      data-internal-finish={summary?.internalFinishWakeRecognized ?? false}
      data-startup-restore={summary?.startupSessionRestoreWake ?? false}
      data-model-gate={summary?.modelLoadedGate ?? false}
      data-inference-gate={summary?.inferenceBusyGate ?? false}
      data-binding-gate={summary?.bindingHeldGate ?? false}
      data-system-prompt={summary?.systemPromptInjected ?? false}
      data-context={summary?.taskContextInjected ?? false}
      data-soul={summary?.soulPromptFromBoot ?? false}
      data-dom={summary?.browserDomConfirmed ?? false}
      className="fixed right-3 top-[1340px] z-[80] max-w-[780px] rounded-[8px] border border-[rgba(77,184,200,0.38)] bg-[rgba(8,16,28,0.88)] px-3 py-2 text-[10px] font-semibold text-[var(--text-secondary)] shadow-[0_10px_28px_rgba(0,0,0,0.35)] backdrop-blur-[16px]"
    >
      <span className="mr-2 text-[var(--accent-cyan)]">Task Executor</span>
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
