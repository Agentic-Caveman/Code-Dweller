import { useEffect, useState } from "react";
import {
  debugBridgeRunProbe,
  fetchDebugBridgeProbeState,
  type DebugBridgeProbeSummary,
} from "../ipc/browserController";
import { openPanelDocked } from "../panels/panelController";
import { useBrowserControllerStore } from "../stores/browserControllerStore";
import { isFreshVerificationTimestamp } from "./verificationFreshness";

const CACHE_MAX_AGE_MS = 15 * 60 * 1000;
const CACHE_WAIT_MS = 120 * 1000;
const CACHE_POLL_MS = 1000;
let probePromise: Promise<DebugBridgeProbeSummary> | null = null;

function hasTauriRuntime() {
  return Boolean((globalThis as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__);
}

function wait(ms: number): Promise<void> {
  return new Promise((resolve) => window.setTimeout(resolve, ms));
}

function isFresh(summary: DebugBridgeProbeSummary | null) {
  return isFreshVerificationTimestamp(summary?.timestamp, CACHE_MAX_AGE_MS);
}

function summaryPasses(summary: DebugBridgeProbeSummary | null) {
  return Boolean(
    summary &&
      summary.attachReturnsTitleUrl &&
      summary.arbitraryEndpointRefused &&
      summary.domFullReturned &&
      summary.domSelectorReturned &&
      summary.consoleMessagesReturned &&
      summary.networkRequestsReturned &&
      summary.screenshotValidBase64Png &&
      summary.evalRequiresExplicitPermission &&
      summary.evalExecutesWithExplicitPermission &&
      summary.standingPermissionDoesNotCoverEval &&
      summary.driveActionsPermissionGated &&
      summary.driveReusesT24RefLayer &&
      summary.detachReconnects &&
      summary.cdpClientSharedWithT24 &&
      summary.allCommandsThroughT16bExecutor &&
      summary.permissionGated &&
      summary.typedExecutionEvents &&
      summary.observationsAppended &&
      summary.untrustedInspectionBoundary &&
      summary.promptInjectionNoAction &&
      summary.neverEnablesTargetCdp &&
      summary.viewportPassive &&
      summary.browserDomConfirmed,
  );
}

async function waitForCachedProbe(): Promise<DebugBridgeProbeSummary | null> {
  const deadline = Date.now() + CACHE_WAIT_MS;
  while (Date.now() < deadline) {
    const cached = await fetchDebugBridgeProbeState();
    if (isFresh(cached)) return cached;
    await wait(CACHE_POLL_MS);
  }
  return null;
}

function runNativeProbeOnce(): Promise<DebugBridgeProbeSummary> {
  if (!probePromise) {
    probePromise = debugBridgeRunProbe().catch((error: unknown) => {
      probePromise = null;
      throw error;
    });
  }
  return probePromise;
}

async function proveDom(
  summary: DebugBridgeProbeSummary,
  setActiveView: (view: "chat") => void,
): Promise<DebugBridgeProbeSummary> {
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
      Number(panel.dataset.screenshotCount ?? 0) >= 1 &&
      image?.src.startsWith("data:image/png;base64,"),
  );
  return { ...summary, browserDomConfirmed };
}

async function runProbeWithCache(
  setActiveView: (view: "chat") => void,
): Promise<DebugBridgeProbeSummary> {
  if (hasTauriRuntime()) {
    try {
      return proveDom(await runNativeProbeOnce(), setActiveView);
    } catch (error) {
      const waited = await waitForCachedProbe();
      if (waited) return proveDom(waited, setActiveView);
      throw error;
    }
  }
  const cached = await fetchDebugBridgeProbeState();
  if (isFresh(cached)) return proveDom(cached as DebugBridgeProbeSummary, setActiveView);
  const waited = await waitForCachedProbe();
  if (waited) return proveDom(waited, setActiveView);
  throw new Error("debug bridge verification cache unavailable");
}

export function DebugBridgeVerificationBadge({
  setActiveView,
}: {
  setActiveView: (view: "chat") => void;
}) {
  const [summary, setSummary] = useState<DebugBridgeProbeSummary | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    void runProbeWithCache(setActiveView)
      .then((nextSummary) => {
        if (!cancelled) setSummary(nextSummary);
      })
      .catch((nextError: unknown) => {
        if (!cancelled) setError(nextError instanceof Error ? nextError.message : "debug bridge probe failed");
      });
    return () => {
      cancelled = true;
    };
  }, [setActiveView]);

  const passed = summaryPasses(summary);
  return (
    <div
      data-verification-badge="T-24b"
      data-status={summary ? (passed ? "ok" : "error") : error ? "error" : "pending"}
      data-attach={summary?.attachReturnsTitleUrl ?? false}
      data-arbitrary-refused={summary?.arbitraryEndpointRefused ?? false}
      data-dom-full={summary?.domFullReturned ?? false}
      data-dom-selector={summary?.domSelectorReturned ?? false}
      data-console={summary?.consoleMessagesReturned ?? false}
      data-network={summary?.networkRequestsReturned ?? false}
      data-screenshot={summary?.screenshotValidBase64Png ?? false}
      data-eval-blocked={summary?.evalRequiresExplicitPermission ?? false}
      data-eval-ran={summary?.evalExecutesWithExplicitPermission ?? false}
      data-standing={summary?.standingPermissionDoesNotCoverEval ?? false}
      data-drive-gated={summary?.driveActionsPermissionGated ?? false}
      data-drive-ref={summary?.driveReusesT24RefLayer ?? false}
      data-detach={summary?.detachReconnects ?? false}
      data-shared={summary?.cdpClientSharedWithT24 ?? false}
      data-t16b={summary?.allCommandsThroughT16bExecutor ?? false}
      data-permission={summary?.permissionGated ?? false}
      data-events={summary?.typedExecutionEvents ?? false}
      data-observations={summary?.observationsAppended ?? false}
      data-untrusted={summary?.untrustedInspectionBoundary ?? false}
      data-no-injection-act={summary?.promptInjectionNoAction ?? false}
      data-no-enable-cdp={summary?.neverEnablesTargetCdp ?? false}
      data-passive={summary?.viewportPassive ?? false}
      data-dom={summary?.browserDomConfirmed ?? false}
      className="fixed right-3 top-[1620px] z-[80] max-w-[860px] rounded-[8px] border border-[rgba(201,168,76,0.4)] bg-[rgba(8,16,28,0.9)] px-3 py-2 text-[10px] font-semibold text-[var(--text-secondary)] shadow-[0_10px_28px_rgba(0,0,0,0.35)] backdrop-blur-[16px]"
    >
      <span className="mr-2 text-[var(--accent-gold)]">WebView debug bridge</span>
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
