import { useEffect, useState } from "react";
import { useModelControlStore } from "../stores/modelControlStore";
import type { ModelControlProbeSummary } from "../ipc/modelControl";
import { isFreshVerificationTimestamp } from "./verificationFreshness";

type ModelControlView = "models";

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

function isFresh(summary: ModelControlProbeSummary | null) {
  return isFreshVerificationTimestamp(summary?.timestamp, CACHE_MAX_AGE_MS);
}

function summaryPasses(summary: ModelControlProbeSummary | null) {
  return Boolean(
    summary &&
      summary.libraryListsAllGguf &&
      summary.layerOffloadVramUpdatesLive &&
      summary.tensorSplitControlWorks &&
      summary.profileSaveLoadWithSnapshot &&
      summary.embeddingDropdownLoadsSidecar &&
      summary.huggingFaceSearchReturnsResults &&
      summary.huggingFaceDownloadCompletes &&
      summary.activeModelIndicatorVisible,
  );
}

async function fetchModelControlState(): Promise<ModelControlProbeSummary | null> {
  return fetchJson<ModelControlProbeSummary>("/__codedweller/model-control-verification-state");
}

async function waitForBrowserState(): Promise<ModelControlProbeSummary | null> {
  const deadline = Date.now() + CACHE_WAIT_MS;
  while (Date.now() < deadline) {
    const cached = await fetchModelControlState();
    if (isFresh(cached) && summaryPasses(cached)) return cached;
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
  return null;
}

function numberAttr(element: Element | null, name: string): number {
  if (!element) return 0;
  const value = Number(element.getAttribute(name) ?? 0);
  return Number.isFinite(value) ? value : 0;
}

function boolAttr(element: Element | null, name: string): boolean {
  return element?.getAttribute(name) === "true";
}

async function waitForModelControlProof(): Promise<Element | null> {
  const deadline = Date.now() + 20_000;
  while (Date.now() < deadline) {
    const proof = document.querySelector('[data-model-control-dom-proof="true"]');
    if (numberAttr(proof, "data-library-count") > 0 && boolAttr(proof, "data-tensor-split-ready")) {
      return proof;
    }
    await wait(100);
  }
  return document.querySelector('[data-model-control-dom-proof="true"]');
}

async function waitForTensorSplitParts(minParts: number): Promise<Element | null> {
  const deadline = Date.now() + 5_000;
  while (Date.now() < deadline) {
    const proof = document.querySelector('[data-model-control-dom-proof="true"]');
    if (numberAttr(proof, "data-tensor-split-parts") >= minParts) return proof;
    await wait(100);
  }
  return document.querySelector('[data-model-control-dom-proof="true"]');
}

async function proveDom(
  summary: ModelControlProbeSummary,
  setActiveView: (view: ModelControlView) => void,
): Promise<ModelControlProbeSummary> {
  setActiveView("models");
  await waitForElement("[data-model-control-center]");
  await useModelControlStore.getState().refresh().catch(() => undefined);
  await useModelControlStore.getState().searchExplorer("qwen", false).catch(() => undefined);
  await wait(250);

  let proof = await waitForModelControlProof();
  const store = useModelControlStore.getState();
  const selected = store.selectedModel();
  const originalProfile = { ...store.profile };
  let projectionChanged = numberAttr(proof, "data-vram-min") !== numberAttr(proof, "data-vram-max");
  let tensorSplitWorks = boolAttr(proof, "data-tensor-split-ready");

  if (selected) {
    store.setOffloadLayers(0);
    await wait(100);
    proof = document.querySelector('[data-model-control-dom-proof="true"]');
    const lowProjection = numberAttr(proof, "data-vram-projection");
    useModelControlStore.getState().setOffloadLayers(selected.layerCount);
    await wait(100);
    proof = document.querySelector('[data-model-control-dom-proof="true"]');
    const highProjection = numberAttr(proof, "data-vram-projection");
    projectionChanged = projectionChanged || lowProjection !== highProjection;

    useModelControlStore.getState().setTensorSplitText("1,1");
    proof = await waitForTensorSplitParts(2);
    tensorSplitWorks = tensorSplitWorks && numberAttr(proof, "data-tensor-split-parts") >= 2;
    useModelControlStore.getState().updateProfile(originalProfile);
    await wait(100);
    proof = document.querySelector('[data-model-control-dom-proof="true"]');
  }

  const activeIndicator = document.querySelector('[data-active-model-indicator="true"]');
  const libraryCount = numberAttr(proof, "data-library-count");
  const embeddingCount = numberAttr(proof, "data-embedding-count");
  const hfCount = numberAttr(proof, "data-hf-count");

  return {
    ...summary,
    libraryListsAllGguf: summary.libraryListsAllGguf && libraryCount === summary.libraryModelCount,
    layerOffloadVramUpdatesLive: summary.layerOffloadVramUpdatesLive && projectionChanged,
    tensorSplitControlWorks: summary.tensorSplitControlWorks && tensorSplitWorks,
    embeddingDropdownLoadsSidecar: summary.embeddingDropdownLoadsSidecar && embeddingCount > 0,
    huggingFaceSearchReturnsResults: summary.huggingFaceSearchReturnsResults && hfCount > 0,
    activeModelIndicatorVisible: summary.activeModelIndicatorVisible && Boolean(activeIndicator),
  };
}

async function runProbeWithCache(setActiveView: (view: ModelControlView) => void): Promise<ModelControlProbeSummary> {
  if (hasTauriRuntime()) {
    try {
      const summary = await useModelControlStore.getState().runVerificationProbe();
      return proveDom(summary, setActiveView);
    } catch (error) {
      const waited = await waitForBrowserState();
      if (waited) return proveDom(waited, setActiveView);
      throw error;
    }
  }
  const cached = await fetchModelControlState();
  if (isFresh(cached) && summaryPasses(cached)) return proveDom(cached as ModelControlProbeSummary, setActiveView);
  const waited = await waitForBrowserState();
  if (waited) return proveDom(waited, setActiveView);
  throw new Error("Model control verification cache unavailable");
}

export function ModelControlVerificationBadge({
  setActiveView,
}: {
  setActiveView: (view: ModelControlView) => void;
}) {
  const [summary, setSummary] = useState<ModelControlProbeSummary | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    void runProbeWithCache(setActiveView)
      .then((nextSummary) => {
        if (!cancelled) setSummary(nextSummary);
      })
      .catch((nextError: unknown) => {
        if (!cancelled) setError(nextError instanceof Error ? nextError.message : "Model control probe failed");
      });
    return () => {
      cancelled = true;
    };
  }, [setActiveView]);

  const passed = summaryPasses(summary);
  return (
    <div
      data-verification-badge="T-14"
      data-status={summary ? (passed ? "ok" : "error") : error ? "error" : "pending"}
      data-library={summary?.libraryListsAllGguf ?? false}
      data-vram={summary?.layerOffloadVramUpdatesLive ?? false}
      data-tensor-split={summary?.tensorSplitControlWorks ?? false}
      data-profile={summary?.profileSaveLoadWithSnapshot ?? false}
      data-embedding={summary?.embeddingDropdownLoadsSidecar ?? false}
      data-hf-search={summary?.huggingFaceSearchReturnsResults ?? false}
      data-hf-download={summary?.huggingFaceDownloadCompletes ?? false}
      data-active-indicator={summary?.activeModelIndicatorVisible ?? false}
      className="fixed right-3 top-[942px] z-[80] max-w-[680px] rounded-[8px] border border-[rgba(201,168,76,0.38)] bg-[rgba(8,14,24,0.88)] px-3 py-2 text-[10px] font-semibold text-[var(--text-secondary)] shadow-[0_10px_28px_rgba(0,0,0,0.35)] backdrop-blur-[16px]"
    >
      <span className="mr-2 text-[var(--accent-gold)]">Model Control</span>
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
