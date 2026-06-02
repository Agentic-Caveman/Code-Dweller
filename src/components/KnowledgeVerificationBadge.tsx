import { useEffect, useState } from "react";
import { knowledgeRunProbe, type KnowledgeProbeSummary } from "../ipc/knowledge";
import { isFreshVerificationTimestamp } from "./verificationFreshness";

const CACHE_MAX_AGE_MS = 15 * 60 * 1000;
const CACHE_WAIT_MS = 120 * 1000;
const CACHE_POLL_MS = 1000;
let probePromise: Promise<KnowledgeProbeSummary> | null = null;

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

function summaryPasses(summary: KnowledgeProbeSummary | null) {
  return Boolean(
    summary &&
      summary.registryHasTenNodeTypes &&
      summary.registryHasTenEdgeTypes &&
      summary.writeAbortsOnSnapshotFailure &&
      summary.searchBeforeWriteEnforced &&
      summary.atomicWriteCrashSafe &&
      summary.bookmarkThresholdAutoFlip &&
      summary.concurrencyLockPreventsRace &&
      summary.queryIndexOnly &&
      summary.internalBypassOnlySeedImport &&
      summary.toolExecutorWired &&
      summary.knowledgePanelUi &&
      summary.browserDomConfirmed,
  );
}

function isFresh(summary: KnowledgeProbeSummary | null) {
  return isFreshVerificationTimestamp(summary?.timestamp, CACHE_MAX_AGE_MS);
}

async function fetchCachedProbe(): Promise<KnowledgeProbeSummary | null> {
  return fetchJson<KnowledgeProbeSummary>("/__codedweller/knowledge-verification-state");
}

async function waitForCachedProbe(): Promise<KnowledgeProbeSummary | null> {
  const deadline = Date.now() + CACHE_WAIT_MS;
  while (Date.now() < deadline) {
    const cached = await fetchCachedProbe();
    if (isFresh(cached)) return cached;
    await wait(CACHE_POLL_MS);
  }
  return null;
}

async function proveDom(
  summary: KnowledgeProbeSummary,
  setActiveView: (view: "settings") => void,
): Promise<KnowledgeProbeSummary> {
  setActiveView("settings");
  await wait(400);
  const panel = document.querySelector<HTMLElement>('[data-knowledge-panel="true"]');
  const nodeTypes = Number(panel?.dataset.nodeTypes ?? 0);
  const edgeTypes = Number(panel?.dataset.edgeTypes ?? 0);
  return {
    ...summary,
    knowledgePanelUi: Boolean(panel && nodeTypes >= 10 && edgeTypes >= 10),
    browserDomConfirmed: Boolean(panel && nodeTypes >= 10 && edgeTypes >= 10 && summary.toolExecutorWired),
  };
}

function runNativeProbeOnce(): Promise<KnowledgeProbeSummary> {
  if (!probePromise) {
    probePromise = knowledgeRunProbe().catch((error: unknown) => {
      probePromise = null;
      throw error;
    });
  }
  return probePromise;
}

async function runProbeWithCache(setActiveView: (view: "settings") => void): Promise<KnowledgeProbeSummary> {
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
  if (isFresh(cached)) return proveDom(cached as KnowledgeProbeSummary, setActiveView);
  const waited = await waitForCachedProbe();
  if (waited) return proveDom(waited, setActiveView);
  throw new Error("knowledge verification cache unavailable");
}

export function KnowledgeVerificationBadge({ setActiveView }: { setActiveView: (view: "settings") => void }) {
  const [summary, setSummary] = useState<KnowledgeProbeSummary | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    void runProbeWithCache(setActiveView)
      .then((nextSummary) => {
        if (!cancelled) setSummary(nextSummary);
      })
      .catch((nextError: unknown) => {
        if (!cancelled) setError(nextError instanceof Error ? nextError.message : "knowledge probe failed");
      });
    return () => {
      cancelled = true;
    };
  }, [setActiveView]);

  const passed = summaryPasses(summary);
  return (
    <div
      data-verification-badge="T-21"
      data-status={summary ? (passed ? "ok" : "error") : error ? "error" : "pending"}
      data-registry-nodes={summary?.registryHasTenNodeTypes ?? false}
      data-registry-edges={summary?.registryHasTenEdgeTypes ?? false}
      data-snapshot-abort={summary?.writeAbortsOnSnapshotFailure ?? false}
      data-search-enforced={summary?.searchBeforeWriteEnforced ?? false}
      data-atomic={summary?.atomicWriteCrashSafe ?? false}
      data-bookmark={summary?.bookmarkThresholdAutoFlip ?? false}
      data-concurrency={summary?.concurrencyLockPreventsRace ?? false}
      data-query-index={summary?.queryIndexOnly ?? false}
      data-bypass={summary?.internalBypassOnlySeedImport ?? false}
      data-tools={summary?.toolExecutorWired ?? false}
      data-panel={summary?.knowledgePanelUi ?? false}
      data-dom={summary?.browserDomConfirmed ?? false}
      className="fixed right-3 top-[1436px] z-[80] max-w-[780px] rounded-[8px] border border-[rgba(77,184,200,0.38)] bg-[rgba(8,16,28,0.88)] px-3 py-2 text-[10px] font-semibold text-[var(--text-secondary)] shadow-[0_10px_28px_rgba(0,0,0,0.35)] backdrop-blur-[16px]"
    >
      <span className="mr-2 text-[var(--accent-cyan)]">Knowledge</span>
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
