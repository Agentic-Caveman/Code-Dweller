import { useEffect, useState } from "react";
import { runModelProfileProbe, type ModelProfileProbeSummary } from "../ipc/modelProfiles";

const CACHE_MAX_AGE_MS = 15 * 60 * 1000;
const CACHE_WAIT_MS = 180 * 1000;
const CACHE_POLL_MS = 1000;

async function fetchBrowserModelProfileState(): Promise<ModelProfileProbeSummary | null> {
  const response = await fetch("/__codedweller/model-profile-verification-state", {
    cache: "no-store",
  });
  if (!response.ok) return null;
  return response.json() as Promise<ModelProfileProbeSummary>;
}

function isFresh(summary: ModelProfileProbeSummary | null) {
  if (!summary?.timestamp) return false;
  const timestamp = Date.parse(summary.timestamp);
  return Number.isFinite(timestamp) && Date.now() - timestamp < CACHE_MAX_AGE_MS;
}

function summaryPasses(summary: ModelProfileProbeSummary | null) {
  return Boolean(
    summary &&
      summary.missingProfileReturnsDefaults &&
      summary.profileLoadsCorrectly &&
      summary.profileSavesWithSnapshot &&
      summary.atomicWriteUsed &&
      summary.flagsTranslated &&
      summary.embeddingModelPersisted &&
      summary.mmprojPersisted,
  );
}

function wait(ms: number): Promise<void> {
  return new Promise((resolve) => window.setTimeout(resolve, ms));
}

async function waitForBrowserModelProfileState(): Promise<ModelProfileProbeSummary | null> {
  const deadline = Date.now() + CACHE_WAIT_MS;
  while (Date.now() < deadline) {
    const cached = await fetchBrowserModelProfileState();
    if (isFresh(cached)) return cached;
    await wait(CACHE_POLL_MS);
  }
  return null;
}

async function runProbeWithCache(): Promise<ModelProfileProbeSummary> {
  const cached = await fetchBrowserModelProfileState();
  if (isFresh(cached) && summaryPasses(cached)) return cached as ModelProfileProbeSummary;
  try {
    return await runModelProfileProbe();
  } catch (error) {
    const waited = await waitForBrowserModelProfileState();
    if (waited) return waited;
    throw error;
  }
}

let modelProfileProbePromise: Promise<ModelProfileProbeSummary> | null = null;
let modelProfileProbeStartedAt = 0;

async function runSharedProbe(): Promise<ModelProfileProbeSummary> {
  const cached = await fetchBrowserModelProfileState();
  if (isFresh(cached) && summaryPasses(cached)) return cached as ModelProfileProbeSummary;
  if (modelProfileProbePromise && Date.now() - modelProfileProbeStartedAt < CACHE_WAIT_MS) {
    return modelProfileProbePromise;
  }
  modelProfileProbeStartedAt = Date.now();
  modelProfileProbePromise = runProbeWithCache().catch(async (error: unknown) => {
    const cached = await waitForBrowserModelProfileState();
    if (cached) return cached;
    throw error;
  });
  modelProfileProbePromise = modelProfileProbePromise.catch((error: unknown) => {
    modelProfileProbePromise = null;
    modelProfileProbeStartedAt = 0;
    throw error;
  });
  return modelProfileProbePromise;
}

export function ModelProfileVerificationBadge() {
  const [summary, setSummary] = useState<ModelProfileProbeSummary | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    void runSharedProbe()
      .then((nextSummary) => {
        if (!cancelled) setSummary(nextSummary);
      })
      .catch((nextError: unknown) => {
        if (!cancelled) setError(nextError instanceof Error ? nextError.message : "Model profile probe failed");
      });
    return () => {
      cancelled = true;
    };
  }, []);

  const passed = summaryPasses(summary);

  return (
    <div
      data-verification-badge="T-06"
      data-status={summary ? (passed ? "ok" : "error") : error ? "error" : "pending"}
      data-loads-correctly={summary?.profileLoadsCorrectly ?? false}
      data-snapshot-before-write={summary?.profileSavesWithSnapshot ?? false}
      data-atomic-write={summary?.atomicWriteUsed ?? false}
      data-flags-translated={summary?.flagsTranslated ?? false}
      data-embedding-persisted={summary?.embeddingModelPersisted ?? false}
      data-missing-defaults={summary?.missingProfileReturnsDefaults ?? false}
      className="fixed right-3 top-[312px] z-[80] max-w-[460px] rounded-[8px] border border-[rgba(61,186,110,0.38)] bg-[rgba(8,14,24,0.88)] px-3 py-2 text-[10px] font-semibold text-[var(--text-secondary)] shadow-[0_10px_28px_rgba(0,0,0,0.35)] backdrop-blur-[16px]"
    >
      <span className="mr-2 text-[var(--status-green)]">Profiles</span>
      {summary ? (
        <span>
          snapshot {summary.profileSavesWithSnapshot ? "yes" : "no"} · flags{" "}
          {summary.flagsTranslated ? "yes" : "no"} · {summary.modelId}
        </span>
      ) : error ? (
        <span className="text-[var(--status-red)]">{error}</span>
      ) : (
        <span>checking...</span>
      )}
    </div>
  );
}
