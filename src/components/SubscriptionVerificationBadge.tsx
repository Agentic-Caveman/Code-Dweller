import { useEffect, useState } from "react";
import { runSubscriptionProbe, type SubscriptionProbeSummary } from "../ipc/subscription";
import { useFrontierStore } from "../stores/frontierStore";
import { useSubscriptionStore } from "../stores/subscriptionStore";
import { isFreshVerificationTimestamp } from "./verificationFreshness";

type ModelControlView = "models";

const CACHE_MAX_AGE_MS = 15 * 60 * 1000;
const CACHE_WAIT_MS = 180 * 1000;
const CACHE_POLL_MS = 1000;
const PROBE_REFRESH_TOKEN = "t19-refresh-token-not-on-disk";
let probePromise: Promise<SubscriptionProbeSummary> | null = null;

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

function isFresh(summary: SubscriptionProbeSummary | null) {
  return isFreshVerificationTimestamp(summary?.timestamp, CACHE_MAX_AGE_MS);
}

function summaryPasses(summary: SubscriptionProbeSummary | null) {
  return Boolean(
    summary &&
      summary.deviceFlowConfigValid &&
      summary.oauthConfigCacheReadable &&
      summary.bundledFallbackReadable &&
      summary.responsesEndpointConfigured &&
      summary.refreshTokenUsesKeyring &&
      summary.refreshTokenNeverWrittenToDisk &&
      summary.refreshTokenNeverReturnedToRenderer &&
      summary.namespaceEnforced &&
      summary.reauthFlowSetsStatus &&
      summary.reauthEventEmitted &&
      summary.statusCommandHidesTokens &&
      summary.browserDomConfirmed,
  );
}

async function fetchCachedProbe(): Promise<SubscriptionProbeSummary | null> {
  return fetchJson<SubscriptionProbeSummary>("/__codedweller/subscription-verification-state");
}

async function waitForCachedProbe(): Promise<SubscriptionProbeSummary | null> {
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

function dispatchFrontierTabRequest() {
  window.dispatchEvent(new CustomEvent("codedweller:model-control-tab", { detail: "Frontier" }));
}

async function proveDom(
  summary: SubscriptionProbeSummary,
  setActiveView: (view: ModelControlView) => void,
): Promise<SubscriptionProbeSummary> {
  setActiveView("models");
  await waitForElement("[data-model-control-center]");
  dispatchFrontierTabRequest();
  await Promise.all([
    useFrontierStore.getState().refresh().catch(() => undefined),
    useSubscriptionStore.getState().refresh().catch(() => undefined),
    useSubscriptionStore.getState().refreshModels().catch(() => undefined),
  ]);
  const card = await waitForElement('[data-subscription-oauth-card="chatgpt"]');
  const connectButton = document.querySelector("[data-subscription-connect]");
  const endpoint = card?.getAttribute("data-subscription-responses-endpoint") ?? "";
  const modelCount = Number(card?.getAttribute("data-subscription-model-count") ?? "0");
  const documentText = document.body.textContent ?? "";
  const noRendererTokenText =
    !documentText.includes(PROBE_REFRESH_TOKEN) &&
    !documentText.toLowerCase().includes("refresh_token") &&
    !documentText.toLowerCase().includes("access_token");
  const noRendererTokenNodes =
    document.querySelector("[data-subscription-refresh-token]") === null &&
    document.querySelector("[data-subscription-access-token]") === null;

  return {
    ...summary,
    browserDomConfirmed:
      Boolean(card) &&
      Boolean(connectButton || card?.getAttribute("data-subscription-connected") === "true") &&
      endpoint === "https://chatgpt.com/backend-api/codex/responses" &&
      modelCount > 0 &&
      noRendererTokenText &&
      noRendererTokenNodes,
  };
}

function runNativeProbeOnce(): Promise<SubscriptionProbeSummary> {
  if (!probePromise) {
    probePromise = runSubscriptionProbe().catch((error: unknown) => {
      probePromise = null;
      throw error;
    });
  }
  return probePromise;
}

async function runProbeWithCache(setActiveView: (view: ModelControlView) => void): Promise<SubscriptionProbeSummary> {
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
  if (isFresh(cached)) return proveDom(cached as SubscriptionProbeSummary, setActiveView);
  const waited = await waitForCachedProbe();
  if (waited) return proveDom(waited, setActiveView);
  throw new Error("Subscription verification cache unavailable");
}

export function SubscriptionVerificationBadge({
  setActiveView,
}: {
  setActiveView: (view: ModelControlView) => void;
}) {
  const [summary, setSummary] = useState<SubscriptionProbeSummary | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    void runProbeWithCache(setActiveView)
      .then((nextSummary) => {
        if (!cancelled) setSummary(nextSummary);
      })
      .catch((nextError: unknown) => {
        if (!cancelled) setError(nextError instanceof Error ? nextError.message : "Subscription OAuth probe failed");
      });
    return () => {
      cancelled = true;
    };
  }, [setActiveView]);

  const passed = summaryPasses(summary);
  return (
    <div
      data-verification-badge="T-19"
      data-status={summary ? (passed ? "ok" : "error") : error ? "error" : "pending"}
      data-device-flow={summary?.deviceFlowConfigValid ?? false}
      data-cache={summary?.oauthConfigCacheReadable ?? false}
      data-bundled-fallback={summary?.bundledFallbackReadable ?? false}
      data-responses-endpoint={summary?.responsesEndpointConfigured ?? false}
      data-keyring={summary?.refreshTokenUsesKeyring ?? false}
      data-no-disk-token={summary?.refreshTokenNeverWrittenToDisk ?? false}
      data-no-renderer-token={summary?.refreshTokenNeverReturnedToRenderer ?? false}
      data-namespace={summary?.namespaceEnforced ?? false}
      data-reauth-flow={summary?.reauthFlowSetsStatus ?? false}
      data-reauth-event={summary?.reauthEventEmitted ?? false}
      data-status-command={summary?.statusCommandHidesTokens ?? false}
      data-dom={summary?.browserDomConfirmed ?? false}
      className="fixed right-3 top-[1202px] z-[80] max-w-[760px] rounded-[8px] border border-[rgba(77,184,200,0.38)] bg-[rgba(8,16,28,0.88)] px-3 py-2 text-[10px] font-semibold text-[var(--text-secondary)] shadow-[0_10px_28px_rgba(0,0,0,0.35)] backdrop-blur-[16px]"
    >
      <span className="mr-2 text-[var(--accent-cyan)]">Subscription OAuth</span>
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
