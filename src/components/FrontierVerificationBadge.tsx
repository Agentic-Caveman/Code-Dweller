import { useEffect, useState } from "react";
import { runFrontierProviderProbe, type FrontierProviderId, type FrontierProviderProbeSummary } from "../ipc/frontier";
import { useFrontierStore } from "../stores/frontierStore";
import { isFreshVerificationTimestamp } from "./verificationFreshness";

type ModelControlView = "models";

const CACHE_MAX_AGE_MS = 15 * 60 * 1000;
const CACHE_WAIT_MS = 180 * 1000;
const CACHE_POLL_MS = 1000;
const EXPECTED_PROVIDERS: FrontierProviderId[] = ["openai", "chatgpt", "anthropic", "google", "openrouter"];
let probePromise: Promise<FrontierProviderProbeSummary> | null = null;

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

function isFresh(summary: FrontierProviderProbeSummary | null) {
  return isFreshVerificationTimestamp(summary?.timestamp, CACHE_MAX_AGE_MS);
}

function summaryPasses(summary: FrontierProviderProbeSummary | null) {
  return Boolean(
    summary &&
      summary.providerCardsSeparate &&
      summary.cardCount === 5 &&
      summary.apiKeyProviderCount === 4 &&
      summary.subscriptionCardPresent &&
      summary.featureFlagsPerCard &&
      summary.apiKeyProvidersUseKeyring &&
      summary.namespaceEnforced &&
      summary.apiKeysNeverWrittenToDisk &&
      summary.apiKeysNeverReturnedToRenderer &&
      summary.oauthConfigLoaded &&
      summary.bundledOauthFallbackLoaded &&
      summary.probeCredentialsCleanedUp &&
      summary.browserDomConfirmed,
  );
}

async function fetchCachedProbe(): Promise<FrontierProviderProbeSummary | null> {
  return fetchJson<FrontierProviderProbeSummary>("/__codedweller/frontier-verification-state");
}

async function waitForCachedProbe(): Promise<FrontierProviderProbeSummary | null> {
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
  summary: FrontierProviderProbeSummary,
  setActiveView: (view: ModelControlView) => void,
): Promise<FrontierProviderProbeSummary> {
  setActiveView("models");
  await waitForElement("[data-model-control-center]");
  dispatchFrontierTabRequest();
  await useFrontierStore.getState().refresh().catch(() => undefined);
  const panel = await waitForElement("[data-frontier-panel]");
  const cards = [...document.querySelectorAll("[data-frontier-card]")];
  const ids = new Set(cards.map((card) => card.getAttribute("data-frontier-card")));
  const apiInputs = [...document.querySelectorAll<HTMLInputElement>("[data-frontier-key-input]")];
  const noReturnedSecrets = apiInputs.every((input) => input.value === "");
  const toggles = [...document.querySelectorAll("[data-frontier-feature-toggle]")];
  return {
    ...summary,
    browserDomConfirmed:
      Boolean(panel) &&
      cards.length === EXPECTED_PROVIDERS.length &&
      EXPECTED_PROVIDERS.every((provider) => ids.has(provider)) &&
      apiInputs.length === 4 &&
      apiInputs.every((input) => input.type === "password") &&
      noReturnedSecrets &&
      toggles.length === EXPECTED_PROVIDERS.length,
  };
}

function runNativeProbeOnce(): Promise<FrontierProviderProbeSummary> {
  if (!probePromise) {
    probePromise = runFrontierProviderProbe().catch((error: unknown) => {
      probePromise = null;
      throw error;
    });
  }
  return probePromise;
}

async function runProbeWithCache(setActiveView: (view: ModelControlView) => void): Promise<FrontierProviderProbeSummary> {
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
  if (isFresh(cached)) return proveDom(cached as FrontierProviderProbeSummary, setActiveView);
  const waited = await waitForCachedProbe();
  if (waited) return proveDom(waited, setActiveView);
  throw new Error("Frontier provider verification cache unavailable");
}

export function FrontierVerificationBadge({
  setActiveView,
}: {
  setActiveView: (view: ModelControlView) => void;
}) {
  const [summary, setSummary] = useState<FrontierProviderProbeSummary | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    void runProbeWithCache(setActiveView)
      .then((nextSummary) => {
        if (!cancelled) setSummary(nextSummary);
      })
      .catch((nextError: unknown) => {
        if (!cancelled) setError(nextError instanceof Error ? nextError.message : "Frontier provider probe failed");
      });
    return () => {
      cancelled = true;
    };
  }, [setActiveView]);

  const passed = summaryPasses(summary);
  return (
    <div
      data-verification-badge="T-18"
      data-status={summary ? (passed ? "ok" : "error") : error ? "error" : "pending"}
      data-card-count={summary?.cardCount ?? 0}
      data-api-key-providers={summary?.apiKeyProviderCount ?? 0}
      data-subscription-card={summary?.subscriptionCardPresent ?? false}
      data-feature-flags={summary?.featureFlagsPerCard ?? false}
      data-keyring={summary?.apiKeyProvidersUseKeyring ?? false}
      data-namespace={summary?.namespaceEnforced ?? false}
      data-no-disk-secrets={summary?.apiKeysNeverWrittenToDisk ?? false}
      data-no-renderer-secrets={summary?.apiKeysNeverReturnedToRenderer ?? false}
      data-oauth-config={summary?.oauthConfigLoaded ?? false}
      data-bundled-fallback={summary?.bundledOauthFallbackLoaded ?? false}
      data-cleanup={summary?.probeCredentialsCleanedUp ?? false}
      data-dom={summary?.browserDomConfirmed ?? false}
      className="fixed right-3 top-[1160px] z-[80] max-w-[760px] rounded-[8px] border border-[rgba(201,168,76,0.38)] bg-[rgba(8,16,28,0.88)] px-3 py-2 text-[10px] font-semibold text-[var(--text-secondary)] shadow-[0_10px_28px_rgba(0,0,0,0.35)] backdrop-blur-[16px]"
    >
      <span className="mr-2 text-[var(--accent-gold)]">Frontier Cards</span>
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
