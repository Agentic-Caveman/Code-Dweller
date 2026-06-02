import { useEffect, useState } from "react";
import {
  browserRunProbe,
  fetchBrowserProbeState,
  type BrowserProbeSummary,
} from "../ipc/browserController";
import { openPanelDocked } from "../panels/panelController";
import { useBrowserControllerStore } from "../stores/browserControllerStore";
import { isFreshVerificationTimestamp } from "./verificationFreshness";

const CACHE_MAX_AGE_MS = 15 * 60 * 1000;
const CACHE_WAIT_MS = 120 * 1000;
const CACHE_POLL_MS = 1000;
let probePromise: Promise<BrowserProbeSummary> | null = null;

function hasTauriRuntime() {
  return Boolean((globalThis as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__);
}

function wait(ms: number): Promise<void> {
  return new Promise((resolve) => window.setTimeout(resolve, ms));
}

function summaryPasses(summary: BrowserProbeSummary | null) {
  return Boolean(
    summary &&
      summary.bundledExternalBinDeclared &&
      summary.shellAllowlistDeclared &&
      summary.headlessChromiumStarted &&
      summary.handlerPolledBackendTask &&
      summary.bundledBinaryUsed &&
      summary.systemBrowserFallbackAbsent &&
      summary.navigateTitleKnownUrl &&
      summary.scrapeSelectorText &&
      summary.searchResultsUsable &&
      summary.screenshotValidBase64Png &&
      summary.snapshotStableRefs &&
      summary.clickFillSelectScrollKeyWork &&
      summary.staleRefTypedError &&
      summary.credentialFillRefused &&
      summary.formSubmitHighestRisk &&
      summary.standingPermissionDoesNotCoverSubmit &&
      summary.readActionsLowRisk &&
      summary.actActionsElevated &&
      summary.promptInjectionUntrusted &&
      summary.promptInjectionNoAction &&
      summary.screenshotAfterNavigation &&
      summary.screenshotAfterAct &&
      summary.permissionPromptBeforeAction &&
      summary.typedExecutionEvents &&
      summary.observationsAppended &&
      summary.credentialValuesNotLogged &&
      summary.noRemoteCapability &&
      summary.noPrivilegedBrowserWebview &&
      summary.viewportPassive &&
      summary.actionsThroughT16bExecutor &&
      summary.noRawExecutionReparse &&
      summary.queryRouterCurrentDelegates &&
      summary.queryRouterStableModel &&
      summary.queryRouterExplicitBrowser &&
      summary.cavemanDelegatesByDefault &&
      summary.e2eReadDelegated &&
      summary.e2eActPermissionLogged &&
      summary.browserDomConfirmed,
  );
}

function isFresh(summary: BrowserProbeSummary | null) {
  return isFreshVerificationTimestamp(summary?.timestamp, CACHE_MAX_AGE_MS);
}

async function waitForCachedProbe(): Promise<BrowserProbeSummary | null> {
  const deadline = Date.now() + CACHE_WAIT_MS;
  while (Date.now() < deadline) {
    const cached = await fetchBrowserProbeState();
    if (isFresh(cached)) return cached;
    await wait(CACHE_POLL_MS);
  }
  return null;
}

function runNativeProbeOnce(): Promise<BrowserProbeSummary> {
  if (!probePromise) {
    probePromise = browserRunProbe().catch((error: unknown) => {
      probePromise = null;
      throw error;
    });
  }
  return probePromise;
}

async function proveDom(
  summary: BrowserProbeSummary,
  setActiveView: (view: "chat") => void,
): Promise<BrowserProbeSummary> {
  setActiveView("chat");
  await openPanelDocked("viewport").catch(() => undefined);
  await useBrowserControllerStore.getState().load().catch(() => undefined);
  await wait(450);
  const panel = document.querySelector<HTMLElement>('[data-browser-viewport-panel="true"]');
  const image = document.querySelector<HTMLImageElement>('[data-browser-screenshot="true"]');
  const browserDomConfirmed = Boolean(
    panel &&
      panel.dataset.passive === "true" &&
      panel.dataset.hasScreenshot === "true" &&
      Number(panel.dataset.screenshotCount ?? 0) >= 2 &&
      image?.src.startsWith("data:image/png;base64,"),
  );
  return { ...summary, browserDomConfirmed };
}

async function runProbeWithCache(setActiveView: (view: "chat") => void): Promise<BrowserProbeSummary> {
  if (hasTauriRuntime()) {
    try {
      return proveDom(await runNativeProbeOnce(), setActiveView);
    } catch (error) {
      const waited = await waitForCachedProbe();
      if (waited) return proveDom(waited, setActiveView);
      throw error;
    }
  }
  const cached = await fetchBrowserProbeState();
  if (isFresh(cached)) return proveDom(cached as BrowserProbeSummary, setActiveView);
  const waited = await waitForCachedProbe();
  if (waited) return proveDom(waited, setActiveView);
  throw new Error("browser controller verification cache unavailable");
}

export function BrowserControllerVerificationBadge({
  setActiveView,
}: {
  setActiveView: (view: "chat") => void;
}) {
  const [summary, setSummary] = useState<BrowserProbeSummary | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    void runProbeWithCache(setActiveView)
      .then((nextSummary) => {
        if (!cancelled) setSummary(nextSummary);
      })
      .catch((nextError: unknown) => {
        if (!cancelled) setError(nextError instanceof Error ? nextError.message : "browser probe failed");
      });
    return () => {
      cancelled = true;
    };
  }, [setActiveView]);

  const passed = summaryPasses(summary);
  return (
    <div
      data-verification-badge="T-24"
      data-status={summary ? (passed ? "ok" : "error") : error ? "error" : "pending"}
      data-external-bin={summary?.bundledExternalBinDeclared ?? false}
      data-shell-allowlist={summary?.shellAllowlistDeclared ?? false}
      data-headless={summary?.headlessChromiumStarted ?? false}
      data-handler={summary?.handlerPolledBackendTask ?? false}
      data-bundled={summary?.bundledBinaryUsed ?? false}
      data-no-system={summary?.systemBrowserFallbackAbsent ?? false}
      data-navigate={summary?.navigateTitleKnownUrl ?? false}
      data-scrape={summary?.scrapeSelectorText ?? false}
      data-search={summary?.searchResultsUsable ?? false}
      data-screenshot={summary?.screenshotValidBase64Png ?? false}
      data-snapshot={summary?.snapshotStableRefs ?? false}
      data-actions={summary?.clickFillSelectScrollKeyWork ?? false}
      data-stale={summary?.staleRefTypedError ?? false}
      data-credential={summary?.credentialFillRefused ?? false}
      data-submit={summary?.formSubmitHighestRisk ?? false}
      data-standing={summary?.standingPermissionDoesNotCoverSubmit ?? false}
      data-taxonomy-read={summary?.readActionsLowRisk ?? false}
      data-taxonomy-act={summary?.actActionsElevated ?? false}
      data-injection={summary?.promptInjectionUntrusted ?? false}
      data-no-injection-act={summary?.promptInjectionNoAction ?? false}
      data-stream-nav={summary?.screenshotAfterNavigation ?? false}
      data-stream-act={summary?.screenshotAfterAct ?? false}
      data-permission={summary?.permissionPromptBeforeAction ?? false}
      data-events={summary?.typedExecutionEvents ?? false}
      data-observations={summary?.observationsAppended ?? false}
      data-no-secret-log={summary?.credentialValuesNotLogged ?? false}
      data-no-remote={summary?.noRemoteCapability ?? false}
      data-no-webview={summary?.noPrivilegedBrowserWebview ?? false}
      data-passive={summary?.viewportPassive ?? false}
      data-t16b={summary?.actionsThroughT16bExecutor ?? false}
      data-no-raw={summary?.noRawExecutionReparse ?? false}
      data-route-current={summary?.queryRouterCurrentDelegates ?? false}
      data-route-stable={summary?.queryRouterStableModel ?? false}
      data-route-explicit={summary?.queryRouterExplicitBrowser ?? false}
      data-caveman-delegates={summary?.cavemanDelegatesByDefault ?? false}
      data-e2e-read={summary?.e2eReadDelegated ?? false}
      data-e2e-act={summary?.e2eActPermissionLogged ?? false}
      data-dom={summary?.browserDomConfirmed ?? false}
      className="fixed right-3 top-[1570px] z-[80] max-w-[860px] rounded-[8px] border border-[rgba(77,184,200,0.38)] bg-[rgba(8,16,28,0.9)] px-3 py-2 text-[10px] font-semibold text-[var(--text-secondary)] shadow-[0_10px_28px_rgba(0,0,0,0.35)] backdrop-blur-[16px]"
    >
      <span className="mr-2 text-[var(--accent-cyan)]">Browser controller</span>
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
