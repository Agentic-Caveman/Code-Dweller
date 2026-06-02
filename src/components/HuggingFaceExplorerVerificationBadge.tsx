import { useEffect, useState } from "react";
import { runHuggingFaceExplorerProbe, type HuggingFaceExplorerProbeSummary } from "../ipc/modelControl";
import { useModelControlStore } from "../stores/modelControlStore";
import { isFreshVerificationTimestamp } from "./verificationFreshness";

type ModelControlView = "models";

const CACHE_MAX_AGE_MS = 15 * 60 * 1000;
const CACHE_WAIT_MS = 180 * 1000;
const CACHE_POLL_MS = 1000;
let probePromise: Promise<HuggingFaceExplorerProbeSummary> | null = null;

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

function isFresh(summary: HuggingFaceExplorerProbeSummary | null) {
  return isFreshVerificationTimestamp(summary?.timestamp, CACHE_MAX_AGE_MS);
}

function summaryPasses(summary: HuggingFaceExplorerProbeSummary | null) {
  return Boolean(
    summary &&
      summary.liveSearchReturnsResults &&
      summary.searchResultCount > 0 &&
      summary.ggufFileResolved &&
      summary.hardwareFilterApplies &&
      summary.safeRepoRejected &&
      summary.pathTraversalRejected &&
      summary.encodedResolveUrl &&
      summary.downloadProgressPersisted &&
      summary.downloadProgressComplete &&
      summary.browserDomConfirmed,
  );
}

async function fetchCachedProbe(): Promise<HuggingFaceExplorerProbeSummary | null> {
  return fetchJson<HuggingFaceExplorerProbeSummary>("/__codedweller/hf-explorer-verification-state");
}

async function waitForCachedProbe(): Promise<HuggingFaceExplorerProbeSummary | null> {
  const deadline = Date.now() + CACHE_WAIT_MS;
  while (Date.now() < deadline) {
    const cached = await fetchCachedProbe();
    if (isFresh(cached)) return cached;
    await wait(CACHE_POLL_MS);
  }
  return null;
}

async function waitForElement(selector: string): Promise<Element | null> {
  const deadline = Date.now() + 20_000;
  while (Date.now() < deadline) {
    const element = document.querySelector(selector);
    if (element) return element;
    await wait(100);
  }
  return document.querySelector(selector);
}

function numberAttr(element: Element | null, name: string): number {
  const value = Number(element?.getAttribute(name) ?? 0);
  return Number.isFinite(value) ? value : 0;
}

async function proveDom(
  summary: HuggingFaceExplorerProbeSummary,
  setActiveView: (view: ModelControlView) => void,
): Promise<HuggingFaceExplorerProbeSummary> {
  setActiveView("models");
  await waitForElement("[data-model-control-center]");
  await useModelControlStore.getState().refresh().catch(() => undefined);
  await useModelControlStore.getState().searchExplorer("nomic", false).catch(() => undefined);
  await wait(500);
  const proof = document.querySelector('[data-model-control-dom-proof="true"]');
  return {
    ...summary,
    browserDomConfirmed: numberAttr(proof, "data-hf-count") > 0,
  };
}

function runNativeProbeOnce(): Promise<HuggingFaceExplorerProbeSummary> {
  if (!probePromise) {
    probePromise = runHuggingFaceExplorerProbe().catch((error: unknown) => {
      probePromise = null;
      throw error;
    });
  }
  return probePromise;
}

async function runProbeWithCache(setActiveView: (view: ModelControlView) => void): Promise<HuggingFaceExplorerProbeSummary> {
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
  if (isFresh(cached)) return proveDom(cached as HuggingFaceExplorerProbeSummary, setActiveView);
  const waited = await waitForCachedProbe();
  if (waited) return proveDom(waited, setActiveView);
  throw new Error("HuggingFace explorer verification cache unavailable");
}

export function HuggingFaceExplorerVerificationBadge({
  setActiveView,
}: {
  setActiveView: (view: ModelControlView) => void;
}) {
  const [summary, setSummary] = useState<HuggingFaceExplorerProbeSummary | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    void runProbeWithCache(setActiveView)
      .then((nextSummary) => {
        if (!cancelled) setSummary(nextSummary);
      })
      .catch((nextError: unknown) => {
        if (!cancelled) setError(nextError instanceof Error ? nextError.message : "HuggingFace explorer probe failed");
      });
    return () => {
      cancelled = true;
    };
  }, [setActiveView]);

  const passed = summaryPasses(summary);
  return (
    <div
      data-verification-badge="T-17"
      data-status={summary ? (passed ? "ok" : "error") : error ? "error" : "pending"}
      data-live-search={summary?.liveSearchReturnsResults ?? false}
      data-result-count={summary?.searchResultCount ?? 0}
      data-gguf-resolved={summary?.ggufFileResolved ?? false}
      data-vram-filter={summary?.hardwareFilterApplies ?? false}
      data-safe-repo={summary?.safeRepoRejected ?? false}
      data-path-traversal={summary?.pathTraversalRejected ?? false}
      data-encoded-url={summary?.encodedResolveUrl ?? false}
      data-download-progress={Boolean(summary?.downloadProgressPersisted && summary.downloadProgressComplete)}
      data-dom={summary?.browserDomConfirmed ?? false}
      className="fixed right-3 top-[1112px] z-[80] max-w-[760px] rounded-[8px] border border-[rgba(58,123,213,0.38)] bg-[rgba(8,16,28,0.88)] px-3 py-2 text-[10px] font-semibold text-[var(--text-secondary)] shadow-[0_10px_28px_rgba(0,0,0,0.35)] backdrop-blur-[16px]"
    >
      <span className="mr-2 text-[var(--accent-blue)]">HF Explorer</span>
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
