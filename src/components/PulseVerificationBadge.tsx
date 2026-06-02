import { useEffect, useState } from "react";
import { pulseRunProbe, type PulseProbeSummary } from "../ipc/pulse";
import { isFreshVerificationTimestamp } from "./verificationFreshness";

const CACHE_MAX_AGE_MS = 15 * 60 * 1000;
const CACHE_WAIT_MS = 120 * 1000;
const CACHE_POLL_MS = 1000;
let probePromise: Promise<PulseProbeSummary> | null = null;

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

function isFresh(summary: PulseProbeSummary | null) {
  return isFreshVerificationTimestamp(summary?.timestamp, CACHE_MAX_AGE_MS);
}

function summaryPasses(summary: PulseProbeSummary | null) {
  return Boolean(
    summary &&
      summary.schedulerOnlyNoInferenceReferences &&
      summary.idleGateModelLoaded &&
      summary.idleGateActiveInference &&
      summary.idleGateBindingHeld &&
      summary.idleGateActiveOrDelegatedTask &&
      summary.taskCreatedViaTaskBoard &&
      summary.customTaskType &&
      summary.consecutiveFailuresTracked &&
      summary.autoPauseOnThreshold &&
      summary.pulsePanelUi &&
      summary.schedulerStarted &&
      summary.browserDomConfirmed,
  );
}

async function fetchCachedProbe(): Promise<PulseProbeSummary | null> {
  return fetchJson<PulseProbeSummary>("/__codedweller/pulse-verification-state");
}

async function waitForCachedProbe(): Promise<PulseProbeSummary | null> {
  const deadline = Date.now() + CACHE_WAIT_MS;
  while (Date.now() < deadline) {
    const cached = await fetchCachedProbe();
    if (isFresh(cached)) return cached;
    await wait(CACHE_POLL_MS);
  }
  return null;
}

async function proveDom(
  summary: PulseProbeSummary,
  setActiveView: (view: "dashboard") => void,
): Promise<PulseProbeSummary> {
  setActiveView("dashboard");
  await wait(250);
  const panel = document.querySelector('[data-pulse-panel="true"]');
  return {
    ...summary,
    pulsePanelUi: Boolean(panel),
    browserDomConfirmed: Boolean(panel && summary.taskCreatedViaTaskBoard && summary.customTaskType),
  };
}

function runNativeProbeOnce(): Promise<PulseProbeSummary> {
  if (!probePromise) {
    probePromise = pulseRunProbe().catch((error: unknown) => {
      probePromise = null;
      throw error;
    });
  }
  return probePromise;
}

async function runProbeWithCache(setActiveView: (view: "dashboard") => void): Promise<PulseProbeSummary> {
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
  if (isFresh(cached)) return proveDom(cached as PulseProbeSummary, setActiveView);
  const waited = await waitForCachedProbe();
  if (waited) return proveDom(waited, setActiveView);
  throw new Error("pulse verification cache unavailable");
}

export function PulseVerificationBadge({ setActiveView }: { setActiveView: (view: "dashboard") => void }) {
  const [summary, setSummary] = useState<PulseProbeSummary | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    void runProbeWithCache(setActiveView)
      .then((nextSummary) => {
        if (!cancelled) setSummary(nextSummary);
      })
      .catch((nextError: unknown) => {
        if (!cancelled) setError(nextError instanceof Error ? nextError.message : "pulse probe failed");
      });
    return () => {
      cancelled = true;
    };
  }, [setActiveView]);

  const passed = summaryPasses(summary);
  return (
    <div
      data-verification-badge="T-20c"
      data-status={summary ? (passed ? "ok" : "error") : error ? "error" : "pending"}
      data-scheduler-only={summary?.schedulerOnlyNoInferenceReferences ?? false}
      data-model-gate={summary?.idleGateModelLoaded ?? false}
      data-inference-gate={summary?.idleGateActiveInference ?? false}
      data-binding-gate={summary?.idleGateBindingHeld ?? false}
      data-active-task-gate={summary?.idleGateActiveOrDelegatedTask ?? false}
      data-task-created={summary?.taskCreatedViaTaskBoard ?? false}
      data-custom-task-type={summary?.customTaskType ?? false}
      data-failure-count={summary?.consecutiveFailuresTracked ?? false}
      data-auto-pause={summary?.autoPauseOnThreshold ?? false}
      data-panel={summary?.pulsePanelUi ?? false}
      data-scheduler-started={summary?.schedulerStarted ?? false}
      data-dom={summary?.browserDomConfirmed ?? false}
      className="fixed right-3 top-[1392px] z-[80] max-w-[780px] rounded-[8px] border border-[rgba(77,184,200,0.38)] bg-[rgba(8,16,28,0.88)] px-3 py-2 text-[10px] font-semibold text-[var(--text-secondary)] shadow-[0_10px_28px_rgba(0,0,0,0.35)] backdrop-blur-[16px]"
    >
      <span className="mr-2 text-[var(--accent-cyan)]">Pulse</span>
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
