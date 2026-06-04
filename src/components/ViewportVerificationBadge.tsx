import { useEffect, useState } from "react";
import { fetchViewportProbeState, viewportRunProbe, type ViewportProbeSummary } from "../ipc/viewport";
import { detachPanel, openPanelDocked } from "../panels/panelController";
import { useSessionUiStore } from "../stores/sessionUiStore";
import { useTaskBoardStore } from "../stores/taskBoardStore";
import { isFreshVerificationTimestamp } from "./verificationFreshness";

const CACHE_MAX_AGE_MS = 15 * 60 * 1000;
const CACHE_WAIT_MS = 120 * 1000;
const CACHE_POLL_MS = 1000;
const PROBE_PREFIX = "t26a-viewport-";
const REQUIRED_SELECTOR_LABELS = [
  "Active",
  "Delegated",
  "Pending Agent Review",
  "Pending User Review",
  "Completed",
  "Failed/Cancelled",
];

let probePromise: Promise<ViewportProbeSummary> | null = null;
let verificationPromise: Promise<ViewportProbeSummary> | null = null;

function hasTauriRuntime() {
  return Boolean((globalThis as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__);
}

function wait(ms: number): Promise<void> {
  return new Promise((resolve) => window.setTimeout(resolve, ms));
}

function isFresh(summary: ViewportProbeSummary | null) {
  return isFreshVerificationTimestamp(summary?.timestamp, CACHE_MAX_AGE_MS);
}

function summaryPasses(summary: ViewportProbeSummary | null) {
  return Boolean(
    summary &&
      summary.viewportOpensDocked &&
      summary.popoutAlwaysOnTop &&
      summary.taskSelectorListsAllStatesWithSecondaryLabels &&
      summary.selectingTaskLoadsObservations &&
      summary.statusLiveAndHistorical &&
      summary.codeStreamAndDiff &&
      summary.terminalAgentOnlyReadOnly &&
      summary.browserLiveAndHistorical &&
      summary.reasoningLiveAndHistorical &&
      summary.tabActivityIndicators &&
      summary.historicalSelectionStopsLiveUpdates &&
      summary.tauriListenSubscriptions &&
      summary.noElectronIpcChannels &&
      summary.browserDomConfirmed,
  );
}

function runNativeProbeOnce(): Promise<ViewportProbeSummary> {
  if (!probePromise) {
    probePromise = viewportRunProbe().catch((error: unknown) => {
      probePromise = null;
      throw error;
    });
  }
  return probePromise;
}

async function waitForCachedProbe(): Promise<ViewportProbeSummary | null> {
  const deadline = Date.now() + CACHE_WAIT_MS;
  while (Date.now() < deadline) {
    const cached = await fetchViewportProbeState();
    if (isFresh(cached)) return cached;
    await wait(CACHE_POLL_MS);
  }
  return null;
}

function hydrateProbe(summary: ViewportProbeSummary) {
  useTaskBoardStore.setState((state) => ({
    tasks: [
      ...state.tasks.filter((task) => !String(task.taskId || task.id).startsWith(PROBE_PREFIX)),
      ...summary.tasks,
    ],
    observationsByTask: {
      ...state.observationsByTask,
      ...summary.observationsByTask,
    },
    lastError: null,
  }));
}

async function clickSelector(selector: string): Promise<HTMLElement> {
  const deadline = Date.now() + 8000;
  while (Date.now() < deadline) {
    const element = document.querySelector<HTMLElement>(selector);
    if (element) {
      element.click();
      await wait(180);
      return element;
    }
    await wait(120);
  }
  throw new Error(`missing viewport selector ${selector}`);
}

function panelDataset() {
  return document.querySelector<HTMLElement>('[data-agent-viewport-panel="true"]')?.dataset;
}

function selectorLabelsPresent() {
  const labels = new Set(
    [...document.querySelectorAll<HTMLElement>("[data-task-secondary-label]")]
      .map((element) => String(element.dataset.taskSecondaryLabel ?? "")),
  );
  return REQUIRED_SELECTOR_LABELS.every((label) => labels.has(label));
}

function tabHasActivity() {
  return [...document.querySelectorAll<HTMLElement>("[data-viewport-tab]")]
    .some((element) => element.dataset.tabHasActivity === "true");
}

async function proveDom(
  summary: ViewportProbeSummary,
  setActiveView: (view: "chat") => void,
): Promise<ViewportProbeSummary> {
  hydrateProbe(summary);
  setActiveView("chat");
  await openPanelDocked("viewport").catch(() => undefined);
  await wait(500);
  const docked = useSessionUiStore.getState().panels.viewport.mode === "docked";
  const canUseNativeWindows = hasTauriRuntime();
  const popoutAlwaysOnTop = canUseNativeWindows
    ? await detachPanel("viewport", summary.activeTaskId).catch(() => false)
    : summary.popoutAlwaysOnTop;
  if (canUseNativeWindows) {
    await wait(200);
    await openPanelDocked("viewport").catch(() => undefined);
    await wait(350);
  }

  await clickSelector(`[data-viewport-task-option="${summary.activeTaskId}"]`);
  await clickSelector('[data-viewport-tab="status"]');
  const selector = document.querySelector<HTMLElement>('[data-viewport-task-selector="true"]');
  const statusLive = document.querySelector<HTMLElement>('[data-viewport-status-tab="true"]')?.dataset.statusLive === "true";
  const indicators = tabHasActivity();

  await clickSelector('[data-viewport-tab="code"]');
  const code = document.querySelector<HTMLElement>('[data-viewport-code-tab="true"]');
  const codeOk = code?.dataset.codeStream === "true" && code.dataset.codeDiff === "true" && code.dataset.readOnly === "true";

  await clickSelector('[data-viewport-tab="terminal"]');
  const terminal = document.querySelector<HTMLElement>('[data-viewport-terminal-tab="true"]');
  const terminalOk = terminal?.dataset.terminalReadonly === "true" && terminal.dataset.agentOnly === "true";

  await clickSelector('[data-viewport-tab="browser"]');
  const liveBrowser = document.querySelector<HTMLElement>('[data-viewport-browser-tab="true"]');
  const liveBrowserOk = liveBrowser?.dataset.browserPassive === "true" && liveBrowser.dataset.browserLive === "true";

  await clickSelector('[data-viewport-tab="reasoning"]');
  const liveReasoning = document.querySelector<HTMLElement>('[data-viewport-reasoning-tab="true"]');
  const liveReasoningOk =
    liveReasoning?.dataset.reasoningLive === "true" &&
    liveReasoning.dataset.authoritativeContext === "false";

  await clickSelector(`[data-viewport-task-option="${summary.completedTaskId}"]`);
  await clickSelector('[data-viewport-tab="status"]');
  const statusHistorical =
    document.querySelector<HTMLElement>('[data-viewport-status-tab="true"]')?.dataset.statusHistorical === "true";
  const historicalFrozen = panelDataset()?.liveUpdating === "false";

  await clickSelector('[data-viewport-tab="browser"]');
  const historicalBrowser =
    document.querySelector<HTMLElement>('[data-viewport-browser-tab="true"]')?.dataset.browserHistorical === "true";

  await clickSelector('[data-viewport-tab="reasoning"]');
  const historicalReasoning =
    document.querySelector<HTMLElement>('[data-viewport-reasoning-tab="true"]')?.dataset.reasoningHistorical === "true";

  const dataset = panelDataset();
  const domConfirmed = Boolean(
    selector &&
      docked &&
      dataset?.tauriListen === "execution-event" &&
      dataset.taskCentric === "true" &&
      dataset.agentTabs === "false" &&
      selectorLabelsPresent() &&
      Number(dataset.observationCount ?? 0) > 0 &&
      statusLive &&
      statusHistorical &&
      codeOk &&
      terminalOk &&
      liveBrowserOk &&
      historicalBrowser &&
      liveReasoningOk &&
      historicalReasoning &&
      indicators &&
      historicalFrozen,
  );

  return {
    ...summary,
    viewportOpensDocked: summary.viewportOpensDocked && docked,
    popoutAlwaysOnTop: summary.popoutAlwaysOnTop && popoutAlwaysOnTop,
    taskSelectorListsAllStatesWithSecondaryLabels:
      summary.taskSelectorListsAllStatesWithSecondaryLabels && selectorLabelsPresent(),
    selectingTaskLoadsObservations:
      summary.selectingTaskLoadsObservations && Number(panelDataset()?.observationCount ?? 0) > 0,
    statusLiveAndHistorical: summary.statusLiveAndHistorical && statusLive && statusHistorical,
    codeStreamAndDiff: summary.codeStreamAndDiff && Boolean(codeOk),
    terminalAgentOnlyReadOnly: summary.terminalAgentOnlyReadOnly && Boolean(terminalOk),
    browserLiveAndHistorical: summary.browserLiveAndHistorical && Boolean(liveBrowserOk && historicalBrowser),
    reasoningLiveAndHistorical: summary.reasoningLiveAndHistorical && Boolean(liveReasoningOk && historicalReasoning),
    tabActivityIndicators: summary.tabActivityIndicators && indicators,
    historicalSelectionStopsLiveUpdates: summary.historicalSelectionStopsLiveUpdates && historicalFrozen,
    tauriListenSubscriptions: summary.tauriListenSubscriptions && dataset?.tauriListen === "execution-event",
    browserDomConfirmed: domConfirmed,
  };
}

async function runProbeWithCache(setActiveView: (view: "chat") => void): Promise<ViewportProbeSummary> {
  if (hasTauriRuntime()) {
    try {
      return proveDom(await runNativeProbeOnce(), setActiveView);
    } catch (error) {
      const waited = await waitForCachedProbe();
      if (waited) return proveDom(waited, setActiveView);
      throw error;
    }
  }
  const cached = await fetchViewportProbeState();
  if (isFresh(cached)) return proveDom(cached as ViewportProbeSummary, setActiveView);
  const waited = await waitForCachedProbe();
  if (waited) return proveDom(waited, setActiveView);
  throw new Error("viewport verification cache unavailable");
}

function runVerificationOnce(setActiveView: (view: "chat") => void): Promise<ViewportProbeSummary> {
  if (!verificationPromise) {
    verificationPromise = runProbeWithCache(setActiveView).catch((error: unknown) => {
      verificationPromise = null;
      throw error;
    });
  }
  return verificationPromise;
}

export function ViewportVerificationBadge({ setActiveView }: { setActiveView: (view: "chat") => void }) {
  const [summary, setSummary] = useState<ViewportProbeSummary | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    void runVerificationOnce(setActiveView)
      .then((nextSummary) => {
        if (!cancelled) setSummary(nextSummary);
      })
      .catch((nextError: unknown) => {
        if (!cancelled) setError(nextError instanceof Error ? nextError.message : "viewport probe failed");
      });
    return () => {
      cancelled = true;
    };
  }, [setActiveView]);

  const passed = summaryPasses(summary);
  return (
    <div
      data-verification-badge="T-26a"
      data-status={summary ? (passed ? "ok" : "error") : error ? "error" : "pending"}
      data-docked={summary?.viewportOpensDocked ?? false}
      data-popout={summary?.popoutAlwaysOnTop ?? false}
      data-selector={summary?.taskSelectorListsAllStatesWithSecondaryLabels ?? false}
      data-observations={summary?.selectingTaskLoadsObservations ?? false}
      data-status-tab={summary?.statusLiveAndHistorical ?? false}
      data-code-tab={summary?.codeStreamAndDiff ?? false}
      data-terminal-tab={summary?.terminalAgentOnlyReadOnly ?? false}
      data-browser-tab={summary?.browserLiveAndHistorical ?? false}
      data-reasoning-tab={summary?.reasoningLiveAndHistorical ?? false}
      data-indicators={summary?.tabActivityIndicators ?? false}
      data-historical-freeze={summary?.historicalSelectionStopsLiveUpdates ?? false}
      data-tauri-listen={summary?.tauriListenSubscriptions ?? false}
      data-no-electron={summary?.noElectronIpcChannels ?? false}
      data-dom={summary?.browserDomConfirmed ?? false}
      className="fixed right-3 top-[1730px] z-[80] max-w-[860px] rounded-[8px] border border-[rgba(77,184,200,0.4)] bg-[rgba(8,16,28,0.9)] px-3 py-2 text-[10px] font-semibold text-[var(--text-secondary)] shadow-[0_10px_28px_rgba(0,0,0,0.35)] backdrop-blur-[16px]"
    >
      <span className="mr-2 text-[var(--accent-cyan)]">Agent viewport</span>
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
