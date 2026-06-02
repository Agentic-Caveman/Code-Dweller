import { useEffect, useState } from "react";
import { runSidecarProbe, type SidecarProbeSummary } from "../ipc/sidecar";

const CACHE_MAX_AGE_MS = 15 * 60 * 1000;
const CACHE_WAIT_MS = 180 * 1000;
const CACHE_POLL_MS = 1000;

async function fetchBrowserSidecarState(): Promise<SidecarProbeSummary | null> {
  const response = await fetch("/__codedweller/sidecar-verification-state", {
    cache: "no-store",
  });
  if (!response.ok) return null;
  return response.json() as Promise<SidecarProbeSummary>;
}

function isFresh(summary: SidecarProbeSummary | null) {
  if (!summary) return false;
  const timestamp = Date.parse(summary.timestamp);
  return Number.isFinite(timestamp) && Date.now() - timestamp < CACHE_MAX_AGE_MS;
}

function wait(ms: number): Promise<void> {
  return new Promise((resolve) => window.setTimeout(resolve, ms));
}

async function waitForBrowserSidecarState(): Promise<SidecarProbeSummary | null> {
  const deadline = Date.now() + CACHE_WAIT_MS;
  while (Date.now() < deadline) {
    const cached = await fetchBrowserSidecarState();
    if (isFresh(cached)) return cached;
    await wait(CACHE_POLL_MS);
  }
  return null;
}

async function runSidecarProbeWithCache(): Promise<SidecarProbeSummary> {
  const cached = await fetchBrowserSidecarState();
  if (isFresh(cached)) return cached as SidecarProbeSummary;
  try {
    return await runSidecarProbe();
  } catch (error) {
    const waited = await waitForBrowserSidecarState();
    if (waited) return waited;
    throw error;
  }
}

let sidecarProbePromise: Promise<SidecarProbeSummary> | null = null;
let sidecarProbeStartedAt = 0;

async function runSharedSidecarProbe(): Promise<SidecarProbeSummary> {
  const cached = await fetchBrowserSidecarState();
  if (isFresh(cached)) return cached as SidecarProbeSummary;
  if (sidecarProbePromise && Date.now() - sidecarProbeStartedAt < CACHE_WAIT_MS) return sidecarProbePromise;
  sidecarProbeStartedAt = Date.now();
  sidecarProbePromise = runSidecarProbeWithCache().catch(async (error: unknown) => {
    const cached = await waitForBrowserSidecarState();
    if (cached) return cached;
    throw error;
  });
  sidecarProbePromise = sidecarProbePromise.catch((error: unknown) => {
    sidecarProbePromise = null;
    sidecarProbeStartedAt = 0;
    throw error;
  });
  return sidecarProbePromise;
}

export function SidecarVerificationBadge() {
  const [summary, setSummary] = useState<SidecarProbeSummary | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    void runSharedSidecarProbe()
      .then((nextSummary) => {
        if (!cancelled) setSummary(nextSummary);
      })
      .catch((nextError: unknown) => {
        if (!cancelled) setError(nextError instanceof Error ? nextError.message : "Sidecar probe failed");
      });
    return () => {
      cancelled = true;
    };
  }, []);

  return (
    <div
      data-verification-badge="T-05"
      data-status={summary ? "ok" : error ? "error" : "pending"}
      data-random-ports={summary?.randomPorts ?? false}
      data-health-ready={summary?.healthReadyBeforeModelLoaded ?? false}
      data-unload-killed={summary?.unloadKilledSidecar ?? false}
      data-no-orphan={summary ? !summary.orphanProcessRunning : false}
      data-path-traversal-rejected={summary?.pathTraversalRejected ?? false}
      data-process-crash={summary?.processCrashEmitted ?? false}
      data-model-load-failed={summary?.modelLoadFailedEmitted ?? false}
      className="fixed right-3 top-[184px] z-[80] max-w-[440px] rounded-[8px] border border-[rgba(77,184,200,0.38)] bg-[rgba(8,14,24,0.88)] px-3 py-2 text-[10px] font-semibold text-[var(--text-secondary)] shadow-[0_10px_28px_rgba(0,0,0,0.35)] backdrop-blur-[16px]"
    >
      <span className="mr-2 text-[var(--accent-cyan)]">Sidecar</span>
      {summary ? (
        <span>
          ports {summary.firstPort}/{summary.secondPort} · health {summary.healthReadyBeforeModelLoaded ? "yes" : "no"} ·
          crash {summary.processCrashEmitted ? "yes" : "no"} · {summary.modelId}
        </span>
      ) : error ? (
        <span className="text-[var(--status-red)]">{error}</span>
      ) : (
        <span>checking...</span>
      )}
    </div>
  );
}
