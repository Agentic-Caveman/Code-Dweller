import { useEffect, useState } from "react";
import {
  codeModeRunProbe,
  fetchCodeModeProbeState,
  type CodeModeProbeSummary,
} from "../ipc/codeMode";
import { openPanelDocked } from "../panels/panelController";
import { useChatHistoryStore } from "../stores/chatHistoryStore";
import { useCodeModeStore } from "../stores/codeModeStore";
import { isFreshVerificationTimestamp } from "./verificationFreshness";

const CACHE_MAX_AGE_MS = 15 * 60 * 1000;
const CACHE_WAIT_MS = 120 * 1000;
const CACHE_POLL_MS = 1000;

interface CodeModeDomProof {
  codeModeSurfaceRouted: boolean;
  drawerRendersStats: boolean;
  workspaceChipRenders: boolean;
  inlineDiffRenders: boolean;
  liveDiffTabRenders: boolean;
  acceptRejectControlsRender: boolean;
  viewportReusesT26aSources: boolean;
  sessionWorkspaceRootPersists: boolean;
}

type CodeModeCompletionSummary = CodeModeProbeSummary & CodeModeDomProof;

let probePromise: Promise<CodeModeProbeSummary> | null = null;
let verificationPromise: Promise<CodeModeCompletionSummary> | null = null;

function hasTauriRuntime() {
  return Boolean((globalThis as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__);
}

function wait(ms: number): Promise<void> {
  return new Promise((resolve) => window.setTimeout(resolve, ms));
}

function isFresh(summary: CodeModeProbeSummary | null) {
  return isFreshVerificationTimestamp(summary?.timestamp, CACHE_MAX_AGE_MS);
}

function completionPasses(summary: CodeModeCompletionSummary | null) {
  return Boolean(
    summary &&
      summary.workspaceRootSet &&
      summary.workspaceRootPersisted &&
      summary.workspaceTreeRendersStats &&
      summary.pendingDiffDoesNotWriteBeforeAccept &&
      summary.acceptDiffWritesAndRefreshesTree &&
      summary.acceptAllDiffsAppliesAll &&
      summary.rejectDiffDiscardsWithoutWrite &&
      summary.outsideWorkspaceRejected &&
      summary.snapshotMarkerBeforeWrite &&
      summary.streamEventsRecorded &&
      summary.agenticPhasePathAvailable &&
      summary.t26aSourcesReused &&
      summary.codeModeSurfaceRouted &&
      summary.drawerRendersStats &&
      summary.workspaceChipRenders &&
      summary.inlineDiffRenders &&
      summary.liveDiffTabRenders &&
      summary.acceptRejectControlsRender &&
      summary.viewportReusesT26aSources &&
      summary.sessionWorkspaceRootPersists &&
      summary.browserDomConfirmed,
  );
}

function runNativeProbeOnce(): Promise<CodeModeProbeSummary> {
  if (!probePromise) {
    probePromise = codeModeRunProbe().catch((error: unknown) => {
      probePromise = null;
      throw error;
    });
  }
  return probePromise;
}

async function waitForCachedProbe(): Promise<CodeModeProbeSummary | null> {
  const deadline = Date.now() + CACHE_WAIT_MS;
  while (Date.now() < deadline) {
    const cached = await fetchCodeModeProbeState();
    if (isFresh(cached)) return cached;
    await wait(CACHE_POLL_MS);
  }
  return null;
}

async function click(selector: string): Promise<void> {
  const deadline = Date.now() + 8000;
  while (Date.now() < deadline) {
    const element = document.querySelector<HTMLElement>(selector);
    if (element) {
      element.click();
      await wait(180);
      return;
    }
    await wait(120);
  }
}

async function proveDom(
  summary: CodeModeProbeSummary,
  setActiveView: (view: "chat") => void,
): Promise<CodeModeCompletionSummary> {
  useCodeModeStore.getState().hydrateProbe(summary);
  await useChatHistoryStore.getState().setInteractionMode("code", { persist: false, record: false });
  setActiveView("chat");
  await openPanelDocked("viewport").catch(() => undefined);
  await wait(300);
  await click('[data-code-mode-file][data-pending="true"]');
  await click('[data-viewport-tab="live_diff"]');
  await wait(300);

  const drawer = document.querySelector<HTMLElement>("[data-code-files-drawer='true']");
  const surface = document.querySelector<HTMLElement>("[data-code-dweller-surface='true']");
  const chip = document.querySelector<HTMLElement>("[data-workspace-root-chip='true']");
  const inlineDiff = document.querySelector<HTMLElement>("[data-inline-code-diff='true']");
  const liveDiffTab = document.querySelector<HTMLElement>("[data-viewport-live-diff-tab='true']");
  const viewport = document.querySelector<HTMLElement>("[data-agent-viewport-panel='true']");
  const activeSessionRoot = useChatHistoryStore.getState().workspaceRoot;

  const domProof: CodeModeDomProof = {
    codeModeSurfaceRouted: Boolean(surface && surface.dataset.userFacingSoul === "CAVEMAN.md"),
    drawerRendersStats: Boolean(
      drawer &&
        Number(drawer.dataset.aggregateAdded ?? "0") > 0 &&
        drawer.dataset.branch &&
        document.querySelector("[data-code-mode-file]"),
    ),
    workspaceChipRenders: Boolean(chip && chip.dataset.workspaceRoot?.includes("t26c-workspace")),
    inlineDiffRenders: Boolean(
      inlineDiff &&
        inlineDiff.dataset.pendingPath === summary.pendingPath &&
        Number(inlineDiff.dataset.added ?? "0") > 0,
    ),
    liveDiffTabRenders: Boolean(
      liveDiffTab &&
        liveDiffTab.dataset.pendingCount !== "0" &&
        document.querySelector("[data-live-diff-pending-file]"),
    ),
    acceptRejectControlsRender: Boolean(
      document.querySelector("[data-code-mode-accept-diff]") &&
        document.querySelector("[data-code-mode-reject-diff]") &&
        document.querySelector("[data-code-mode-accept-all]"),
    ),
    viewportReusesT26aSources: Boolean(
      viewport?.dataset.liveSource === "execution-event" &&
        viewport?.dataset.historicalSource === "task-observations" &&
        viewport?.dataset.codeDwellerTabs === "true",
    ),
    sessionWorkspaceRootPersists: activeSessionRoot === summary.workspaceRoot,
  };

  return {
    ...summary,
    ...domProof,
    browserDomConfirmed: Object.values(domProof).every(Boolean),
  };
}

async function runProbeWithCache(setActiveView: (view: "chat") => void): Promise<CodeModeCompletionSummary> {
  if (hasTauriRuntime()) {
    try {
      return proveDom(await runNativeProbeOnce(), setActiveView);
    } catch (error) {
      const waited = await waitForCachedProbe();
      if (waited) return proveDom(waited, setActiveView);
      throw error;
    }
  }
  const cached = await fetchCodeModeProbeState();
  if (isFresh(cached)) return proveDom(cached as CodeModeProbeSummary, setActiveView);
  const waited = await waitForCachedProbe();
  if (waited) return proveDom(waited, setActiveView);
  throw new Error("code mode verification cache unavailable");
}

function runVerificationOnce(setActiveView: (view: "chat") => void): Promise<CodeModeCompletionSummary> {
  if (!verificationPromise) {
    verificationPromise = runProbeWithCache(setActiveView).catch((error: unknown) => {
      verificationPromise = null;
      throw error;
    });
  }
  return verificationPromise;
}

export function CodeModeVerificationBadge({ setActiveView }: { setActiveView: (view: "chat") => void }) {
  const [summary, setSummary] = useState<CodeModeCompletionSummary | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    void runVerificationOnce(setActiveView)
      .then((nextSummary) => {
        if (!cancelled) setSummary(nextSummary);
      })
      .catch((nextError: unknown) => {
        if (!cancelled) setError(nextError instanceof Error ? nextError.message : "code mode probe failed");
      });
    return () => {
      cancelled = true;
    };
  }, [setActiveView]);

  const passed = completionPasses(summary);
  return (
    <div
      data-verification-badge="T-26c"
      data-status={summary ? (passed ? "ok" : "error") : error ? "error" : "pending"}
      data-root-set={summary?.workspaceRootSet ?? false}
      data-root-persisted={summary?.workspaceRootPersisted ?? false}
      data-tree-stats={summary?.workspaceTreeRendersStats ?? false}
      data-pending-no-write={summary?.pendingDiffDoesNotWriteBeforeAccept ?? false}
      data-accept={summary?.acceptDiffWritesAndRefreshesTree ?? false}
      data-accept-all={summary?.acceptAllDiffsAppliesAll ?? false}
      data-reject={summary?.rejectDiffDiscardsWithoutWrite ?? false}
      data-outside-rejected={summary?.outsideWorkspaceRejected ?? false}
      data-snapshot={summary?.snapshotMarkerBeforeWrite ?? false}
      data-stream-events={summary?.streamEventsRecorded ?? false}
      data-agentic-path={summary?.agenticPhasePathAvailable ?? false}
      data-surface={summary?.codeModeSurfaceRouted ?? false}
      data-drawer={summary?.drawerRendersStats ?? false}
      data-chip={summary?.workspaceChipRenders ?? false}
      data-inline-diff={summary?.inlineDiffRenders ?? false}
      data-live-diff={summary?.liveDiffTabRenders ?? false}
      data-controls={summary?.acceptRejectControlsRender ?? false}
      data-reused-sources={summary?.viewportReusesT26aSources ?? false}
      data-session-root={summary?.sessionWorkspaceRootPersists ?? false}
      data-dom={summary?.browserDomConfirmed ?? false}
      className="fixed right-3 top-[1838px] z-[80] max-w-[860px] rounded-[8px] border border-[rgba(201,168,76,0.42)] bg-[rgba(8,16,28,0.9)] px-3 py-2 text-[10px] font-semibold text-[var(--text-secondary)] shadow-[0_10px_28px_rgba(0,0,0,0.35)] backdrop-blur-[16px]"
    >
      <span className="mr-2 text-[var(--accent-gold)]">Code mode</span>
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
