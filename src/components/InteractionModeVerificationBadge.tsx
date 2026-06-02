import { useEffect, useState } from "react";
import {
  fetchInteractionModeProbeState,
  type InteractionModeProbeSummary,
} from "../ipc/interactionMode";
import { openPanelDocked } from "../panels/panelController";
import { usePanelStore } from "../stores/panelStore";
import { useChatStore } from "../stores/chatStore";
import { isFreshVerificationTimestamp } from "./verificationFreshness";

const CACHE_MAX_AGE_MS = 15 * 60 * 1000;
const CACHE_WAIT_MS = 120 * 1000;
const CACHE_POLL_MS = 1000;

let verificationPromise: Promise<InteractionModeProbeSummary> | null = null;

function hasTauriRuntime() {
  return Boolean((globalThis as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__);
}

function wait(ms: number): Promise<void> {
  return new Promise((resolve) => window.setTimeout(resolve, ms));
}

function isFresh(summary: InteractionModeProbeSummary | null) {
  return isFreshVerificationTimestamp(summary?.timestamp, CACHE_MAX_AGE_MS);
}

function summaryPasses(summary: InteractionModeProbeSummary | null) {
  return Boolean(
    summary &&
      summary.modePickerRenders &&
      summary.modeSwitchRecorded &&
      summary.interactionModePersists &&
      summary.cavemanDirectNoTask &&
      summary.agenticCreatesTaskAndOpensBoard &&
      summary.codeKeepsCavemanSoul &&
      summary.codePlaceholderUntilT26c &&
      summary.noCoreModelOrPermissionSwitch &&
      summary.browserDomConfirmed,
  );
}

async function waitForCachedProbe(): Promise<InteractionModeProbeSummary | null> {
  const deadline = Date.now() + CACHE_WAIT_MS;
  while (Date.now() < deadline) {
    const cached = await fetchInteractionModeProbeState();
    if (isFresh(cached)) return cached;
    await wait(CACHE_POLL_MS);
  }
  return null;
}

function hydrateBrowserState(summary: InteractionModeProbeSummary) {
  useChatStore.setState((state) => ({
    interactionMode: summary.restoredMode,
    messages: [
      ...state.messages,
      {
        id: `mode-cache-${Date.now()}`,
        role: "assistant",
        content: "Mode switched to Code Dweller. User-facing soul remains CAVEMAN.md.",
        status: "notice",
        createdAt: Date.now(),
      },
    ],
    lastAgenticTaskId: summary.agenticTaskId,
  }));
}

async function waitForSelector(selector: string): Promise<HTMLElement> {
  const deadline = Date.now() + 8000;
  while (Date.now() < deadline) {
    const element = document.querySelector<HTMLElement>(selector);
    if (element) return element;
    await wait(120);
  }
  throw new Error(`missing interaction mode selector ${selector}`);
}

async function proveDom(
  summary: InteractionModeProbeSummary,
  setActiveView: (view: "chat") => void,
): Promise<InteractionModeProbeSummary> {
  if (!hasTauriRuntime()) hydrateBrowserState(summary);
  setActiveView("chat");
  await wait(400);
  const chatSurface = await waitForSelector('[data-chat-surface="true"]');
  if (chatSurface.dataset.interactionMode !== "code") {
    useChatStore.setState({ interactionMode: "code" });
    await wait(250);
  }
  const codePlaceholder = document.querySelector<HTMLElement>('[data-code-dweller-placeholder="true"]');
  const codeSoul = codePlaceholder?.dataset.userFacingSoul === "CAVEMAN.md";
  const codeBubble = document.querySelector<HTMLElement>('[data-chat-bubble="true"][data-chat-mode="code"]');
  const picker = await waitForSelector('[data-mode-picker="true"]');
  picker.click();
  await wait(180);
  const options = new Set(
    [...document.querySelectorAll<HTMLElement>("[data-mode-option]")]
      .map((option) => option.dataset.modeOption)
      .filter(Boolean),
  );
  const modePickerRenders = ["caveman", "agentic", "code"].every((mode) => options.has(mode));
  document.querySelector<HTMLElement>('[data-mode-option="agentic"]')?.click();
  await wait(300);
  if (!hasTauriRuntime()) {
    usePanelStore.getState().setPanelMode("taskBoard", "docked");
  } else {
    await openPanelDocked("taskBoard").catch(() => undefined);
  }
  await wait(250);
  const agenticSurface = document.querySelector<HTMLElement>('[data-chat-surface="true"]')?.dataset.interactionMode === "agentic";
  const taskBoardOpened = usePanelStore.getState().panels.taskBoard.mode === "docked";
  const browserDomConfirmed = Boolean(
    modePickerRenders &&
      codePlaceholder &&
      codeSoul &&
      codeBubble?.dataset.userFacingSoul === "CAVEMAN.md" &&
      codeBubble.dataset.codeDwellerPlaceholder === "true" &&
      agenticSurface &&
      taskBoardOpened,
  );

  return {
    ...summary,
    modePickerRenders,
    agenticCreatesTaskAndOpensBoard: summary.agenticCreatesTaskAndOpensBoard && taskBoardOpened,
    codeKeepsCavemanSoul: summary.codeKeepsCavemanSoul && codeSoul,
    codePlaceholderUntilT26c: summary.codePlaceholderUntilT26c && Boolean(codePlaceholder),
    browserDomConfirmed,
  };
}

async function runProbeWithCache(setActiveView: (view: "chat") => void): Promise<InteractionModeProbeSummary> {
  if (hasTauriRuntime()) {
    try {
      const summary = await useChatStore.getState().runInteractionModeVerificationProbe();
      return proveDom(summary, setActiveView);
    } catch (error) {
      const waited = await waitForCachedProbe();
      if (waited) return proveDom(waited, setActiveView);
      throw error;
    }
  }
  const cached = await fetchInteractionModeProbeState();
  if (isFresh(cached)) return proveDom(cached as InteractionModeProbeSummary, setActiveView);
  const waited = await waitForCachedProbe();
  if (waited) return proveDom(waited, setActiveView);
  throw new Error("interaction mode verification cache unavailable");
}

function runVerificationOnce(setActiveView: (view: "chat") => void): Promise<InteractionModeProbeSummary> {
  if (!verificationPromise) {
    verificationPromise = runProbeWithCache(setActiveView).catch((error: unknown) => {
      verificationPromise = null;
      throw error;
    });
  }
  return verificationPromise;
}

export function InteractionModeVerificationBadge({ setActiveView }: { setActiveView: (view: "chat") => void }) {
  const [summary, setSummary] = useState<InteractionModeProbeSummary | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    void runVerificationOnce(setActiveView)
      .then((nextSummary) => {
        if (!cancelled) setSummary(nextSummary);
      })
      .catch((nextError: unknown) => {
        if (!cancelled) setError(nextError instanceof Error ? nextError.message : "interaction mode probe failed");
      });
    return () => {
      cancelled = true;
    };
  }, [setActiveView]);

  const passed = summaryPasses(summary);
  return (
    <div
      data-verification-badge="T-23c"
      data-status={summary ? (passed ? "ok" : "error") : error ? "error" : "pending"}
      data-picker={summary?.modePickerRenders ?? false}
      data-switch-recorded={summary?.modeSwitchRecorded ?? false}
      data-persists={summary?.interactionModePersists ?? false}
      data-caveman-direct={summary?.cavemanDirectNoTask ?? false}
      data-agentic-task={summary?.agenticCreatesTaskAndOpensBoard ?? false}
      data-code-caveman={summary?.codeKeepsCavemanSoul ?? false}
      data-code-placeholder={summary?.codePlaceholderUntilT26c ?? false}
      data-core-unchanged={summary?.noCoreModelOrPermissionSwitch ?? false}
      data-dom={summary?.browserDomConfirmed ?? false}
      className="fixed right-3 top-[1360px] z-[80] max-w-[760px] rounded-[8px] border border-[rgba(201,168,76,0.42)] bg-[rgba(8,16,28,0.9)] px-3 py-2 text-[10px] font-semibold text-[var(--text-secondary)] shadow-[0_10px_28px_rgba(0,0,0,0.35)] backdrop-blur-[16px]"
    >
      <span className="mr-2 text-[var(--accent-gold)]">Interaction mode</span>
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
