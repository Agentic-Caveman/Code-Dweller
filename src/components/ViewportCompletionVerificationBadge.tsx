import { useEffect, useState } from "react";
import { fetchViewportProbeState, viewportRunProbe, type ViewportProbeSummary } from "../ipc/viewport";
import { openPanelDocked } from "../panels/panelController";
import { useSessionUiStore } from "../stores/sessionUiStore";
import { useTaskBoardStore } from "../stores/taskBoardStore";
import { isFreshVerificationTimestamp } from "./verificationFreshness";

const CACHE_MAX_AGE_MS = 15 * 60 * 1000;
const CACHE_WAIT_MS = 120 * 1000;
const CACHE_POLL_MS = 1000;
const PROBE_PREFIX = "t26a-viewport-";
const TAB_IDS = ["status", "code", "terminal", "browser", "reasoning"] as const;

type TabId = (typeof TAB_IDS)[number];

interface ViewportCompletionSummary {
  chunk: "T-26b";
  dataRoot: string;
  browserLiveScreenshotStream: boolean;
  browserHistoricalScreenshots: boolean;
  terminalLiveCommandOutput: boolean;
  terminalHistoricalCommandLog: boolean;
  allFiveLiveTabsPopulated: boolean;
  allFiveActivityIndicators: boolean;
  historicalReconstructionAllTabs: boolean;
  singleTaskE2eCodeBashBrowser: boolean;
  reusedViewportDataSources: boolean;
  browserDomConfirmed: boolean;
  timestamp: string;
}

let probePromise: Promise<ViewportProbeSummary> | null = null;
let verificationPromise: Promise<ViewportCompletionSummary> | null = null;

function hasTauriRuntime() {
  return Boolean((globalThis as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__);
}

function wait(ms: number): Promise<void> {
  return new Promise((resolve) => window.setTimeout(resolve, ms));
}

function isFresh(summary: ViewportProbeSummary | null) {
  return isFreshVerificationTimestamp(summary?.timestamp, CACHE_MAX_AGE_MS);
}

function completionPasses(summary: ViewportCompletionSummary | null) {
  return Boolean(
    summary &&
      summary.browserLiveScreenshotStream &&
      summary.browserHistoricalScreenshots &&
      summary.terminalLiveCommandOutput &&
      summary.terminalHistoricalCommandLog &&
      summary.allFiveLiveTabsPopulated &&
      summary.allFiveActivityIndicators &&
      summary.historicalReconstructionAllTabs &&
      summary.singleTaskE2eCodeBashBrowser &&
      summary.reusedViewportDataSources &&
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

function completeProbeTask(taskId: string) {
  useTaskBoardStore.setState((state) => ({
    tasks: state.tasks.map((task) =>
      task.taskId === taskId || task.id === taskId
        ? {
            ...task,
            status: "completed",
            agentSummary: "T-26b same-task reconstruction verified from observations.",
          }
        : task,
    ),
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

function attrs(selector: string) {
  return document.querySelector<HTMLElement>(selector)?.dataset ?? {};
}

function indicatorState() {
  return TAB_IDS.reduce<Record<TabId, boolean>>((state, tabId) => {
    return {
      ...state,
      [tabId]: document.querySelector<HTMLElement>(`[data-viewport-tab="${tabId}"]`)?.dataset.tabHasActivity === "true",
    };
  }, { status: false, code: false, terminal: false, browser: false, reasoning: false });
}

function mergeIndicators(left: Record<TabId, boolean>, right: Record<TabId, boolean>) {
  return TAB_IDS.reduce<Record<TabId, boolean>>((state, tabId) => ({ ...state, [tabId]: left[tabId] || right[tabId] }), {
    status: false,
    code: false,
    terminal: false,
    browser: false,
    reasoning: false,
  });
}

function allIndicatorsSeen(indicators: Record<TabId, boolean>) {
  return TAB_IDS.every((tabId) => indicators[tabId]);
}

async function proveLiveTask(summary: ViewportProbeSummary) {
  let indicators = indicatorState();
  await clickSelector(`[data-viewport-task-option="${summary.activeTaskId}"]`);
  await clickSelector('[data-viewport-tab="status"]');
  indicators = mergeIndicators(indicators, indicatorState());
  const statusLive = attrs('[data-viewport-status-tab="true"]').statusLive === "true";

  await clickSelector('[data-viewport-tab="code"]');
  indicators = mergeIndicators(indicators, indicatorState());
  const codeLive = attrs('[data-viewport-code-tab="true"]').codeLive === "true";
  const codeStream = attrs('[data-viewport-code-tab="true"]').codeStream === "true";

  await clickSelector('[data-viewport-tab="terminal"]');
  indicators = mergeIndicators(indicators, indicatorState());
  const terminalLive = attrs('[data-viewport-terminal-tab="true"]').terminalLive === "true";

  await clickSelector('[data-viewport-tab="browser"]');
  indicators = mergeIndicators(indicators, indicatorState());
  const browserLive = attrs('[data-viewport-browser-tab="true"]').browserLiveScreenshotStream === "true";

  await clickSelector('[data-viewport-tab="reasoning"]');
  indicators = mergeIndicators(indicators, indicatorState());
  const reasoningLive = attrs('[data-viewport-reasoning-tab="true"]').reasoningLive === "true";

  return {
    indicators,
    statusLive,
    codeLive,
    codeStream,
    terminalLive,
    browserLive,
    reasoningLive,
    allFiveLive: statusLive && codeLive && codeStream && terminalLive && browserLive && reasoningLive,
  };
}

async function proveHistoricalTask(taskId: string) {
  await clickSelector(`[data-viewport-task-option="${taskId}"]`);
  await clickSelector('[data-viewport-tab="status"]');
  const statusHistorical = attrs('[data-viewport-status-tab="true"]').statusHistorical === "true";
  const frozen = attrs('[data-agent-viewport-panel="true"]').liveUpdating === "false";

  await clickSelector('[data-viewport-tab="code"]');
  const codeHistorical = attrs('[data-viewport-code-tab="true"]').codeHistorical === "true";

  await clickSelector('[data-viewport-tab="terminal"]');
  const terminalHistorical = attrs('[data-viewport-terminal-tab="true"]').terminalHistorical === "true";

  await clickSelector('[data-viewport-tab="browser"]');
  const browserHistorical = attrs('[data-viewport-browser-tab="true"]').browserHistorical === "true";

  await clickSelector('[data-viewport-tab="reasoning"]');
  const reasoningHistorical = attrs('[data-viewport-reasoning-tab="true"]').reasoningHistorical === "true";

  return {
    statusHistorical,
    codeHistorical,
    terminalHistorical,
    browserHistorical,
    reasoningHistorical,
    frozen,
    allHistorical:
      statusHistorical &&
      codeHistorical &&
      terminalHistorical &&
      browserHistorical &&
      reasoningHistorical &&
      frozen,
  };
}

async function proveDom(
  summary: ViewportProbeSummary,
  setActiveView: (view: "chat") => void,
): Promise<ViewportCompletionSummary> {
  hydrateProbe(summary);
  setActiveView("chat");
  await openPanelDocked("viewport").catch(() => undefined);
  await wait(500);
  const docked = useSessionUiStore.getState().panels.viewport.mode === "docked";
  const live = await proveLiveTask(summary);

  await clickSelector(`[data-viewport-task-option="${summary.completedTaskId}"]`);
  await wait(220);
  let indicators = mergeIndicators(live.indicators, indicatorState());
  const completedHistorical = await proveHistoricalTask(summary.completedTaskId);
  indicators = mergeIndicators(indicators, indicatorState());

  completeProbeTask(summary.activeTaskId);
  await wait(220);
  const sameTaskHistorical = await proveHistoricalTask(summary.activeTaskId);
  indicators = mergeIndicators(indicators, indicatorState());

  const dataSourcePanel = attrs('[data-agent-viewport-panel="true"]');
  const reusedDataSources =
    dataSourcePanel.liveSource === "execution-event" &&
    dataSourcePanel.historicalSource === "task-observations" &&
    dataSourcePanel.agentTabs === "false";
  const allActivity = allIndicatorsSeen(indicators);
  const browserDomConfirmed = Boolean(
    docked &&
      live.allFiveLive &&
      completedHistorical.browserHistorical &&
      completedHistorical.terminalHistorical &&
      sameTaskHistorical.allHistorical &&
      allActivity &&
      reusedDataSources,
  );

  return {
    chunk: "T-26b",
    dataRoot: summary.dataRoot,
    browserLiveScreenshotStream: live.browserLive,
    browserHistoricalScreenshots: completedHistorical.browserHistorical && sameTaskHistorical.browserHistorical,
    terminalLiveCommandOutput: live.terminalLive,
    terminalHistoricalCommandLog: completedHistorical.terminalHistorical && sameTaskHistorical.terminalHistorical,
    allFiveLiveTabsPopulated: live.allFiveLive,
    allFiveActivityIndicators: allActivity,
    historicalReconstructionAllTabs: completedHistorical.allHistorical && sameTaskHistorical.allHistorical,
    singleTaskE2eCodeBashBrowser: live.codeStream && live.terminalLive && live.browserLive && sameTaskHistorical.allHistorical,
    reusedViewportDataSources: reusedDataSources,
    browserDomConfirmed,
    timestamp: new Date().toISOString(),
  };
}

async function runProbeWithCache(setActiveView: (view: "chat") => void): Promise<ViewportCompletionSummary> {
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
  throw new Error("viewport completion cache unavailable");
}

function runVerificationOnce(setActiveView: (view: "chat") => void): Promise<ViewportCompletionSummary> {
  if (!verificationPromise) {
    verificationPromise = runProbeWithCache(setActiveView).catch((error: unknown) => {
      verificationPromise = null;
      throw error;
    });
  }
  return verificationPromise;
}

export function ViewportCompletionVerificationBadge({ setActiveView }: { setActiveView: (view: "chat") => void }) {
  const [summary, setSummary] = useState<ViewportCompletionSummary | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    void runVerificationOnce(setActiveView)
      .then((nextSummary) => {
        if (!cancelled) setSummary(nextSummary);
      })
      .catch((nextError: unknown) => {
        if (!cancelled) setError(nextError instanceof Error ? nextError.message : "viewport completion probe failed");
      });
    return () => {
      cancelled = true;
    };
  }, [setActiveView]);

  const passed = completionPasses(summary);
  return (
    <div
      data-verification-badge="T-26b"
      data-status={summary ? (passed ? "ok" : "error") : error ? "error" : "pending"}
      data-browser-live={summary?.browserLiveScreenshotStream ?? false}
      data-browser-historical={summary?.browserHistoricalScreenshots ?? false}
      data-terminal-live={summary?.terminalLiveCommandOutput ?? false}
      data-terminal-historical={summary?.terminalHistoricalCommandLog ?? false}
      data-live-tabs={summary?.allFiveLiveTabsPopulated ?? false}
      data-indicators={summary?.allFiveActivityIndicators ?? false}
      data-historical-reconstruction={summary?.historicalReconstructionAllTabs ?? false}
      data-single-task-e2e={summary?.singleTaskE2eCodeBashBrowser ?? false}
      data-reused-sources={summary?.reusedViewportDataSources ?? false}
      data-dom={summary?.browserDomConfirmed ?? false}
      className="fixed right-3 top-[1790px] z-[80] max-w-[860px] rounded-[8px] border border-[rgba(77,184,200,0.4)] bg-[rgba(8,16,28,0.9)] px-3 py-2 text-[10px] font-semibold text-[var(--text-secondary)] shadow-[0_10px_28px_rgba(0,0,0,0.35)] backdrop-blur-[16px]"
    >
      <span className="mr-2 text-[var(--accent-cyan)]">Viewport completion</span>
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
