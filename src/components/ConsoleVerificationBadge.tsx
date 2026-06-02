import { useEffect, useState } from "react";
import { consoleRunProbe, fetchConsoleProbeState, type ConsoleProbeSummary } from "../ipc/console";
import { closePanel, detachPanel, openPanelDocked } from "../panels/panelController";
import { useConsoleStore } from "../stores/consoleStore";
import { usePanelStore } from "../stores/panelStore";
import { isFreshVerificationTimestamp } from "./verificationFreshness";

const CACHE_MAX_AGE_MS = 15 * 60 * 1000;
const CACHE_WAIT_MS = 120 * 1000;
const CACHE_POLL_MS = 1000;
let probePromise: Promise<ConsoleProbeSummary> | null = null;

function hasTauriRuntime() {
  return Boolean((globalThis as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__);
}

function wait(ms: number): Promise<void> {
  return new Promise((resolve) => window.setTimeout(resolve, ms));
}

function isFresh(summary: ConsoleProbeSummary | null) {
  return isFreshVerificationTimestamp(summary?.timestamp, CACHE_MAX_AGE_MS);
}

function summaryPasses(summary: ConsoleProbeSummary | null) {
  return Boolean(
      summary &&
      summary.consoleOpensDocked &&
      summary.popoutAlwaysOnTop &&
      summary.shortcutBindingRendered &&
      summary.interactivePowerShell &&
      summary.streamedOutput &&
      summary.exitCodeCaptured &&
      summary.wslOptInDefaultOff &&
      summary.wslSelectionRequiresOptIn &&
      summary.wslFallbackPowerShell &&
      summary.wslBashWorksWhenAvailableAndOptedIn &&
      summary.userCommandsEmitExecutionEvents &&
      summary.agentRunCommandDistinct &&
      summary.sharedWorkingDirectory &&
      summary.positionPreferenceUsesStore &&
      summary.agentCommandsStillPermissionGated &&
      summary.browserDomConfirmed,
  );
}

async function waitForCachedProbe(): Promise<ConsoleProbeSummary | null> {
  const deadline = Date.now() + CACHE_WAIT_MS;
  while (Date.now() < deadline) {
    const cached = await fetchConsoleProbeState();
    if (isFresh(cached)) return cached;
    await wait(CACHE_POLL_MS);
  }
  return null;
}

function runNativeProbeOnce(): Promise<ConsoleProbeSummary> {
  if (!probePromise) {
    probePromise = consoleRunProbe().catch((error: unknown) => {
      probePromise = null;
      throw error;
    });
  }
  return probePromise;
}

function dispatchConsoleShortcut() {
  window.dispatchEvent(
    new KeyboardEvent("keydown", {
      key: "`",
      code: "Backquote",
      ctrlKey: true,
      bubbles: true,
      cancelable: true,
    }),
  );
}

async function proveDom(
  summary: ConsoleProbeSummary,
  setActiveView: (view: "chat") => void,
): Promise<ConsoleProbeSummary> {
  setActiveView("chat");
  await closePanel("console").catch(() => undefined);
  await wait(120);
  dispatchConsoleShortcut();
  await wait(250);
  const shortcutOpened = usePanelStore.getState().panels.console.mode === "docked";
  await openPanelDocked("console").catch(() => undefined);
  await wait(120);
  const canUseNativeWindows = Boolean((globalThis as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__);
  const popoutAlwaysOnTop = canUseNativeWindows
    ? await detachPanel("console", "T-25").catch(() => false)
    : summary.popoutAlwaysOnTop;
  if (canUseNativeWindows) {
    await wait(160);
    await openPanelDocked("console").catch(() => undefined);
    await useConsoleStore.getState().load().catch(() => undefined);
    if (!useConsoleStore.getState().snapshot?.running) {
      await useConsoleStore.getState().start("powerShell").catch(() => undefined);
    }
  }
  await wait(700);
  const panel = document.querySelector<HTMLElement>('[data-console-panel="true"]');
  const xterm = document.querySelector<HTMLElement>('[data-console-xterm="true"] .xterm');
  const shortcut = panel?.dataset.consoleShortcut === "Ctrl+`";
  const distinct = panel?.dataset.consoleDistinctFromTerminal === "true";
  const domConfirmed = Boolean(
    panel &&
      xterm &&
      shortcut &&
      distinct &&
      panel.dataset.consoleDomReady === "true" &&
      usePanelStore.getState().panels.console.mode === "docked",
  );

  return {
    ...summary,
    consoleOpensDocked: summary.consoleOpensDocked && shortcutOpened,
    popoutAlwaysOnTop: summary.popoutAlwaysOnTop && popoutAlwaysOnTop,
    shortcutBindingRendered: summary.shortcutBindingRendered && shortcutOpened && shortcut,
    positionPreferenceUsesStore:
      summary.positionPreferenceUsesStore &&
      (!canUseNativeWindows || usePanelStore.getState().panels.console.persisted),
    browserDomConfirmed: domConfirmed,
  };
}

async function runProbeWithCache(setActiveView: (view: "chat") => void): Promise<ConsoleProbeSummary> {
  if (hasTauriRuntime()) {
    try {
      return proveDom(await runNativeProbeOnce(), setActiveView);
    } catch (error) {
      const waited = await waitForCachedProbe();
      if (waited) return proveDom(waited, setActiveView);
      throw error;
    }
  }
  const cached = await fetchConsoleProbeState();
  if (isFresh(cached)) return proveDom(cached as ConsoleProbeSummary, setActiveView);
  const waited = await waitForCachedProbe();
  if (waited) return proveDom(waited, setActiveView);
  throw new Error("console verification cache unavailable");
}

export function ConsoleVerificationBadge({ setActiveView }: { setActiveView: (view: "chat") => void }) {
  const [summary, setSummary] = useState<ConsoleProbeSummary | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    void runProbeWithCache(setActiveView)
      .then((nextSummary) => {
        if (!cancelled) setSummary(nextSummary);
      })
      .catch((nextError: unknown) => {
        if (!cancelled) setError(nextError instanceof Error ? nextError.message : "console probe failed");
      });
    return () => {
      cancelled = true;
    };
  }, [setActiveView]);

  const passed = summaryPasses(summary);
  return (
    <div
      data-verification-badge="T-25"
      data-status={summary ? (passed ? "ok" : "error") : error ? "error" : "pending"}
      data-shortcut={summary?.shortcutBindingRendered ?? false}
      data-docked={summary?.consoleOpensDocked ?? false}
      data-popout={summary?.popoutAlwaysOnTop ?? false}
      data-powershell={summary?.interactivePowerShell ?? false}
      data-stream={summary?.streamedOutput ?? false}
      data-exit-code={summary?.exitCodeCaptured ?? false}
      data-wsl-default-off={summary?.wslOptInDefaultOff ?? false}
      data-wsl-gated={summary?.wslSelectionRequiresOptIn ?? false}
      data-wsl-fallback={summary?.wslFallbackPowerShell ?? false}
      data-events={summary?.userCommandsEmitExecutionEvents ?? false}
      data-distinct={summary?.agentRunCommandDistinct ?? false}
      data-shared-cwd={summary?.sharedWorkingDirectory ?? false}
      data-store={summary?.positionPreferenceUsesStore ?? false}
      data-agent-gated={summary?.agentCommandsStillPermissionGated ?? false}
      data-e2e={summary?.userCommandsEmitExecutionEvents && summary?.agentRunCommandDistinct}
      data-dom={summary?.browserDomConfirmed ?? false}
      className="fixed right-3 top-[1670px] z-[80] max-w-[860px] rounded-[8px] border border-[rgba(77,184,200,0.4)] bg-[rgba(8,16,28,0.9)] px-3 py-2 text-[10px] font-semibold text-[var(--text-secondary)] shadow-[0_10px_28px_rgba(0,0,0,0.35)] backdrop-blur-[16px]"
    >
      <span className="mr-2 text-[var(--accent-cyan)]">Built-in console</span>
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
