import { useEffect, useState } from "react";
import { getPreferences, runBootProbe, setPreferences, type AppPreferences, type BootProbeSummary } from "../ipc/boot";
import { useModelControlStore } from "../stores/modelControlStore";
import { usePreferencesStore } from "../stores/preferencesStore";
import { isFreshVerificationTimestamp } from "./verificationFreshness";

type FirstRunView = "models";

const CACHE_MAX_AGE_MS = 15 * 60 * 1000;
const CACHE_WAIT_MS = 120 * 1000;
const CACHE_POLL_MS = 1000;
let probePromise: Promise<BootProbeSummary> | null = null;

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

function isFresh(summary: BootProbeSummary | null) {
  return isFreshVerificationTimestamp(summary?.timestamp, CACHE_MAX_AGE_MS);
}

function summaryPasses(summary: BootProbeSummary | null) {
  return Boolean(
    summary &&
      summary.bootInjectedFirstLaunchOnly &&
      summary.cavemanInjectedEverySession &&
      summary.agentNamingReadsPrefs &&
      summary.embeddingOnboardingStep &&
      summary.embeddingSkipOption &&
      summary.nomicDownloadOffered &&
      summary.bootPathUsesDataRoot &&
      summary.cavemanPathUsesDataRoot &&
      summary.sourceRootSeparatedFromTheCave &&
      summary.noHardcodedAppDataPaths &&
      summary.browserDomConfirmed,
  );
}

async function fetchCachedProbe(): Promise<BootProbeSummary | null> {
  return fetchJson<BootProbeSummary>("/__codedweller/boot-verification-state");
}

async function waitForCachedProbe(): Promise<BootProbeSummary | null> {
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

function boolAttr(element: Element | null, name: string): boolean {
  return element?.getAttribute(name) === "true";
}

async function restorePreferences(original: AppPreferences) {
  await setPreferences(original);
  await usePreferencesStore.getState().loadPreferences().catch(() => undefined);
}

async function proveDom(
  summary: BootProbeSummary,
  setActiveView: (view: FirstRunView) => void,
): Promise<BootProbeSummary> {
  const original = await getPreferences();
  let skipFlippedPreference = false;
  try {
    await usePreferencesStore.getState().updatePreferences({ firstRun: true });
    await waitForElement('[data-first-run-flow="true"]');
    await useModelControlStore.getState().refresh().catch(() => undefined);
    await useModelControlStore.getState().searchExplorer("nomic embed", false).catch(() => undefined);
    await wait(500);
    const flow = document.querySelector('[data-first-run-flow="true"]');
    const skip = document.querySelector<HTMLButtonElement>('[data-first-run-skip-embedding="true"]');
    const nomicSearch = document.querySelector('[data-first-run-nomic-search="true"]');
    const embeddingOnboardingStep = boolAttr(flow, "data-embedding-step");
    const embeddingSkipOption = Boolean(skip) && boolAttr(flow, "data-skip-setup");
    const nomicDownloadOffered = Boolean(nomicSearch) && (boolAttr(flow, "data-nomic-offer") || Boolean(document.querySelector("[data-first-run-nomic-title]")));
    if (skip) {
      skip.click();
      await wait(350);
      skipFlippedPreference = !(await getPreferences()).firstRun;
    }
    setActiveView("models");
    return {
      ...summary,
      embeddingOnboardingStep,
      embeddingSkipOption: embeddingSkipOption && skipFlippedPreference,
      nomicDownloadOffered,
      browserDomConfirmed: Boolean(flow && embeddingOnboardingStep && embeddingSkipOption && nomicDownloadOffered),
    };
  } finally {
    await restorePreferences(original).catch(() => undefined);
  }
}

function runNativeProbeOnce(): Promise<BootProbeSummary> {
  if (!probePromise) {
    probePromise = runBootProbe().catch((error: unknown) => {
      probePromise = null;
      throw error;
    });
  }
  return probePromise;
}

async function runProbeWithCache(setActiveView: (view: FirstRunView) => void): Promise<BootProbeSummary> {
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
  if (isFresh(cached)) return proveDom(cached as BootProbeSummary, setActiveView);
  const waited = await waitForCachedProbe();
  if (waited) return proveDom(waited, setActiveView);
  throw new Error("boot verification cache unavailable");
}

export function BootVerificationBadge({ setActiveView }: { setActiveView: (view: FirstRunView) => void }) {
  const [summary, setSummary] = useState<BootProbeSummary | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    void runProbeWithCache(setActiveView)
      .then((nextSummary) => {
        if (!cancelled) setSummary(nextSummary);
      })
      .catch((nextError: unknown) => {
        if (!cancelled) setError(nextError instanceof Error ? nextError.message : "boot probe failed");
      });
    return () => {
      cancelled = true;
    };
  }, [setActiveView]);

  const passed = summaryPasses(summary);
  return (
    <div
      data-verification-badge="T-20"
      data-status={summary ? (passed ? "ok" : "error") : error ? "error" : "pending"}
      data-boot-once={summary?.bootInjectedFirstLaunchOnly ?? false}
      data-caveman-every-session={summary?.cavemanInjectedEverySession ?? false}
      data-agent-name-prefs={summary?.agentNamingReadsPrefs ?? false}
      data-embedding-step={summary?.embeddingOnboardingStep ?? false}
      data-skip-option={summary?.embeddingSkipOption ?? false}
      data-nomic-offer={summary?.nomicDownloadOffered ?? false}
      data-boot-path={summary?.bootPathUsesDataRoot ?? false}
      data-caveman-path={summary?.cavemanPathUsesDataRoot ?? false}
      data-source-root={summary?.sourceRootSeparatedFromTheCave ?? false}
      data-no-hardcoded-paths={summary?.noHardcodedAppDataPaths ?? false}
      data-dom={summary?.browserDomConfirmed ?? false}
      className="fixed right-3 top-[1288px] z-[80] max-w-[780px] rounded-[8px] border border-[rgba(77,184,200,0.38)] bg-[rgba(8,16,28,0.88)] px-3 py-2 text-[10px] font-semibold text-[var(--text-secondary)] shadow-[0_10px_28px_rgba(0,0,0,0.35)] backdrop-blur-[16px]"
    >
      <span className="mr-2 text-[var(--accent-cyan)]">Boot</span>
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
