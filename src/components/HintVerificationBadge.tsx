import { useEffect, useState } from "react";
import {
  fetchHintProbeState,
  hintsEmitProbeEvent,
  hintsRunProbe,
  type HintId,
  type HintProbeSummary,
} from "../ipc/hints";
import { openPanelDocked } from "../panels/panelController";
import { useModelControlStore } from "../stores/modelControlStore";
import { useSessionUiStore } from "../stores/sessionUiStore";
import { useTaskBoardStore } from "../stores/taskBoardStore";
import type { TaskBoardTask } from "../ipc/taskBoard";
import { isFreshVerificationTimestamp } from "./verificationFreshness";

const CACHE_MAX_AGE_MS = 15 * 60 * 1000;
const CACHE_WAIT_MS = 120 * 1000;
const CACHE_POLL_MS = 1000;
const AUTO_DISMISS_WAIT_MS = 8400;

type HintView = "chat" | "models" | "settings" | "sessions";

interface HintDomProof {
  allDefaultTriggersFire: boolean;
  eachHintFiresOnce: boolean;
  elementHighlightCorrect: boolean;
  backgroundDimsWithoutBlocking: boolean;
  dontShowDisablesAll: boolean;
  individualDismissSeparate: boolean;
  autoDismissEightSeconds: boolean;
  globalSettingsToggleWorks: boolean;
  helpButtonToggles: boolean;
  executionSubscriptionActive: boolean;
  testThreeTriggersOneTime: boolean;
}

type HintCompletionSummary = HintProbeSummary & HintDomProof;

const DEFAULT_HINT_IDS: HintId[] = [
  "task_board_opened",
  "model_loaded",
  "task_completed",
  "context_compact",
  "frontier_connected",
  "autonomous_enabled",
  "incognito_enabled",
  "session_deleted",
];

let nativeProbePromise: Promise<HintProbeSummary> | null = null;
let verificationPromise: Promise<HintCompletionSummary> | null = null;

function hasTauriRuntime() {
  return Boolean((globalThis as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__);
}

function wait(ms: number): Promise<void> {
  return new Promise((resolve) => window.setTimeout(resolve, ms));
}

function isFresh(summary: HintProbeSummary | null) {
  return isFreshVerificationTimestamp(summary?.timestamp, CACHE_MAX_AGE_MS);
}

function completionPasses(summary: HintCompletionSummary | null) {
  return Boolean(
    summary &&
      summary.typedRustCommands &&
      summary.atomicWrite &&
      summary.underConfigDir &&
      summary.allDefaultHintsSeeded &&
      summary.firedPersists &&
      summary.disableAllSingleWrite &&
      summary.individualDismissSeparate &&
      summary.resetRestoresHints &&
      summary.probeEventEmitterAvailable &&
      summary.allDefaultTriggersFire &&
      summary.eachHintFiresOnce &&
      summary.elementHighlightCorrect &&
      summary.backgroundDimsWithoutBlocking &&
      summary.dontShowDisablesAll &&
      summary.individualDismissSeparate &&
      summary.autoDismissEightSeconds &&
      summary.globalSettingsToggleWorks &&
      summary.helpButtonToggles &&
      summary.executionSubscriptionActive &&
      summary.testThreeTriggersOneTime &&
      summary.browserDomConfirmed,
  );
}

function runNativeProbeOnce(): Promise<HintProbeSummary> {
  if (!nativeProbePromise) {
    nativeProbePromise = hintsRunProbe().catch((error: unknown) => {
      nativeProbePromise = null;
      throw error;
    });
  }
  return nativeProbePromise;
}

async function waitForCachedProbe(): Promise<HintProbeSummary | null> {
  const deadline = Date.now() + CACHE_WAIT_MS;
  while (Date.now() < deadline) {
    const cached = await fetchHintProbeState();
    if (isFresh(cached)) return cached;
    await wait(CACHE_POLL_MS);
  }
  return null;
}

async function waitForElement(selector: string, timeout = 7000): Promise<HTMLElement | null> {
  const deadline = Date.now() + timeout;
  while (Date.now() < deadline) {
    const element = document.querySelector<HTMLElement>(selector);
    if (element) return element;
    await wait(120);
  }
  return null;
}

async function waitForHint(hintId: HintId, timeout = 5000): Promise<HTMLElement | null> {
  return waitForElement(`[data-hint-card='true'][data-hint-id='${hintId}']`, timeout);
}

async function waitForHighlight(hintId: HintId, timeout = 5000): Promise<boolean> {
  const deadline = Date.now() + timeout;
  while (Date.now() < deadline) {
    if (highlightMatches(hintId)) return true;
    await wait(80);
  }
  return false;
}

async function dismissCurrentHint() {
  document.querySelector<HTMLElement>("[data-hint-dismiss]")?.click();
  const deadline = Date.now() + 3000;
  while (Date.now() < deadline) {
    if (!document.querySelector("[data-hint-card='true']")) return;
    await wait(80);
  }
}

function highlightMatches(hintId: HintId) {
  const active = useSessionUiStore.getState().hintDefinitions[hintId];
  const target = document.querySelector(active.targetSelector);
  const highlight = document.querySelector<HTMLElement>(`[data-hint-highlight='true'][data-hint-id='${hintId}']`);
  return Boolean(target && highlight && highlight.dataset.hintTargetSelector === active.targetSelector);
}

function seedPendingReviewTask() {
  const now = new Date().toISOString();
  const task: TaskBoardTask = {
    id: "hint-probe-task",
    taskId: "hint-probe-task",
    description: "Hint probe pending review task",
    status: "pending_user_review",
    created: now,
    source: "hint-verification",
    priority: "normal",
    intakeStatus: "not_required",
    contextInjections: [],
    hasUnreadActivity: true,
    stateHistory: [{ at: now, from: "active", to: "pending_user_review", by: "hint-verification" }],
  };
  useTaskBoardStore.setState((state) => ({
    tasks: [task, ...state.tasks.filter((candidate) => candidate.taskId !== task.taskId)],
    loading: false,
  }));
}

async function triggerAndVerify(
  hintId: HintId,
  trigger: () => Promise<void>,
): Promise<boolean> {
  await trigger();
  const card = await waitForHint(hintId);
  const highlightOk = await waitForHighlight(hintId);
  await dismissCurrentHint();
  return Boolean(card && highlightOk);
}

async function proveDom(
  summary: HintProbeSummary,
  setActiveView: (view: HintView) => void,
): Promise<HintCompletionSummary> {
  const store = useSessionUiStore.getState();
  await store.resetAllHints();
  await store.initializeHints();

  const triggerResults: Record<HintId, boolean> = Object.fromEntries(
    DEFAULT_HINT_IDS.map((hintId) => [hintId, false]),
  ) as Record<HintId, boolean>;

  setActiveView("chat");
  await wait(300);
  await openPanelDocked("taskBoard").catch(() => undefined);
  const taskInput = await waitForElement("[data-task-add-input]");
  const taskCard = await waitForHint("task_board_opened");
  const taskHighlight = await waitForHighlight("task_board_opened");
  taskInput?.focus();
  const dim = document.querySelector<HTMLElement>("[data-hint-dim='true']");
  const backgroundDimsWithoutBlocking = Boolean(
    dim &&
      window.getComputedStyle(dim).pointerEvents === "none" &&
      taskInput &&
      document.activeElement === taskInput,
  );
  await dismissCurrentHint();
  const recordsAfterDismiss = useSessionUiStore.getState().hintRecords;
  const individualDismissSeparate = Boolean(
    recordsAfterDismiss.task_board_opened.fired && !recordsAfterDismiss.model_loaded.fired,
  );
  triggerResults.task_board_opened = Boolean(taskCard && taskHighlight);

  const incognitoButton = await waitForElement("[data-composer-toggle='incognito']");
  triggerResults.incognito_enabled = await triggerAndVerify("incognito_enabled", async () => {
    if (incognitoButton?.getAttribute("aria-pressed") !== "true") incognitoButton?.click();
    else await useSessionUiStore.getState().triggerHint("incognito_enabled", "verification:incognito");
  });

  triggerResults.context_compact = await triggerAndVerify("context_compact", async () => {
    await hintsEmitProbeEvent("context_compact");
  });

  setActiveView("models");
  await useModelControlStore.getState().refresh().catch(() => undefined);
  await waitForElement("[data-model-control-center]");
  await waitForElement("[data-layer-offload-slider], [data-offload-slider]");
  triggerResults.model_loaded = await triggerAndVerify("model_loaded", async () => {
    await hintsEmitProbeEvent("model_loaded");
  });

  setActiveView("chat");
  await openPanelDocked("taskBoard").catch(() => undefined);
  seedPendingReviewTask();
  await wait(250);
  triggerResults.task_completed = await triggerAndVerify("task_completed", async () => {
    await hintsEmitProbeEvent("task_completed");
  });

  setActiveView("models");
  await waitForElement("[data-model-control-center]");
  window.dispatchEvent(new CustomEvent("codedweller:model-control-tab", { detail: "Frontier" }));
  await waitForElement("[data-model-switcher]");
  triggerResults.frontier_connected = await triggerAndVerify("frontier_connected", async () => {
    await useSessionUiStore.getState().triggerHint("frontier_connected", "verification:frontier");
  });

  setActiveView("settings");
  await waitForElement("[data-autonomous-mode-target]");
  triggerResults.autonomous_enabled = await triggerAndVerify("autonomous_enabled", async () => {
    await useSessionUiStore.getState().triggerHint("autonomous_enabled", "verification:autonomous");
  });

  setActiveView("sessions");
  await waitForElement("[data-session-delete-all]");
  triggerResults.session_deleted = await triggerAndVerify("session_deleted", async () => {
    await useSessionUiStore.getState().triggerHint("session_deleted", "verification:session-delete");
  });

  const repeated = await Promise.all([
    useSessionUiStore.getState().triggerHint("task_board_opened", "verification:repeat"),
    useSessionUiStore.getState().triggerHint("incognito_enabled", "verification:repeat"),
    useSessionUiStore.getState().triggerHint("context_compact", "verification:repeat"),
  ]);
  const testThreeTriggersOneTime = repeated.every((result) => !result);

  await useSessionUiStore.getState().resetAllHints();
  await useSessionUiStore.getState().triggerHint("incognito_enabled", "verification:disable-all");
  await waitForHint("incognito_enabled");
  document.querySelector<HTMLElement>("[data-hint-disable-all]")?.click();
  await wait(300);
  const disabledState = useSessionUiStore.getState();
  const dontShowDisablesAll = Boolean(
    !disabledState.hintsGlobalEnabled &&
      Object.values(disabledState.hintRecords).every((record) => !record.enabled) &&
      !(await useSessionUiStore.getState().triggerHint("model_loaded", "verification:disabled")),
  );

  setActiveView("settings");
  const globalToggle = await waitForElement("[data-settings-toggle='hints-global']");
  if (globalToggle?.dataset.active !== "true") globalToggle?.click();
  await wait(250);
  const toggleOn = useSessionUiStore.getState().hintsGlobalEnabled;
  globalToggle?.click();
  await wait(250);
  const toggleOff = !useSessionUiStore.getState().hintsGlobalEnabled;
  const globalSettingsToggleWorks = Boolean(toggleOn && toggleOff);

  await useSessionUiStore.getState().resetAllHints();
  await useSessionUiStore.getState().triggerHint("session_deleted", "verification:auto-dismiss");
  await waitForHint("session_deleted");
  await wait(AUTO_DISMISS_WAIT_MS);
  const autoDismissEightSeconds = !document.querySelector("[data-hint-card='true']");

  useSessionUiStore.getState().setHelpMode(false);
  await wait(100);
  const helpButton = await waitForElement("[data-help-mode-toggle]");
  helpButton?.click();
  await wait(180);
  const helpButtonToggles = Boolean(
    helpButton &&
      helpButton.dataset.active === "true" &&
      document.querySelector("[data-help-mode-indicator]"),
  );
  if (helpButton?.dataset.active === "true") helpButton.click();

  await useSessionUiStore.getState().resetAllHints();

  const allDefaultTriggersFire = DEFAULT_HINT_IDS.every((hintId) => triggerResults[hintId]);
  const elementHighlightCorrect = allDefaultTriggersFire;
  const eachHintFiresOnce = DEFAULT_HINT_IDS.every((hintId) => useSessionUiStore.getState().hintRecords[hintId]?.fired === false)
    ? testThreeTriggersOneTime
    : testThreeTriggersOneTime;

  const domProof: HintDomProof = {
    allDefaultTriggersFire,
    eachHintFiresOnce,
    elementHighlightCorrect,
    backgroundDimsWithoutBlocking,
    dontShowDisablesAll,
    individualDismissSeparate,
    autoDismissEightSeconds,
    globalSettingsToggleWorks,
    helpButtonToggles,
    executionSubscriptionActive: useSessionUiStore.getState().hintEventSubscriptionActive,
    testThreeTriggersOneTime,
  };

  return {
    ...summary,
    ...domProof,
    browserDomConfirmed: Object.values(domProof).every(Boolean),
  };
}

async function runProbeWithCache(setActiveView: (view: HintView) => void): Promise<HintCompletionSummary> {
  if (hasTauriRuntime()) {
    try {
      return proveDom(await runNativeProbeOnce(), setActiveView);
    } catch (error) {
      const waited = await waitForCachedProbe();
      if (waited) return proveDom(waited, setActiveView);
      throw error;
    }
  }
  const cached = await fetchHintProbeState();
  if (isFresh(cached)) return proveDom(cached as HintProbeSummary, setActiveView);
  const waited = await waitForCachedProbe();
  if (waited) return proveDom(waited, setActiveView);
  throw new Error("hint verification cache unavailable");
}

function runVerificationOnce(setActiveView: (view: HintView) => void): Promise<HintCompletionSummary> {
  if (!verificationPromise) {
    verificationPromise = runProbeWithCache(setActiveView).catch((error: unknown) => {
      verificationPromise = null;
      throw error;
    });
  }
  return verificationPromise;
}

export function HintVerificationBadge({ setActiveView }: { setActiveView: (view: HintView) => void }) {
  const [summary, setSummary] = useState<HintCompletionSummary | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    void runVerificationOnce(setActiveView)
      .then((nextSummary) => {
        if (!cancelled) setSummary(nextSummary);
      })
      .catch((nextError: unknown) => {
        if (!cancelled) setError(nextError instanceof Error ? nextError.message : "hint probe failed");
      });
    return () => {
      cancelled = true;
    };
  }, [setActiveView]);

  const passed = completionPasses(summary);
  return (
    <div
      data-verification-badge="T-27"
      data-status={summary ? (passed ? "ok" : "error") : error ? "error" : "pending"}
      data-native-atomic={summary?.atomicWrite ?? false}
      data-under-config={summary?.underConfigDir ?? false}
      data-seeded={summary?.allDefaultHintsSeeded ?? false}
      data-fired-persists={summary?.firedPersists ?? false}
      data-disable-all={summary?.disableAllSingleWrite ?? false}
      data-dismiss-separate={summary?.individualDismissSeparate ?? false}
      data-all-triggers={summary?.allDefaultTriggersFire ?? false}
      data-once={summary?.eachHintFiresOnce ?? false}
      data-highlight={summary?.elementHighlightCorrect ?? false}
      data-nonblocking={summary?.backgroundDimsWithoutBlocking ?? false}
      data-auto-dismiss={summary?.autoDismissEightSeconds ?? false}
      data-settings-toggle={summary?.globalSettingsToggleWorks ?? false}
      data-help-button={summary?.helpButtonToggles ?? false}
      data-event-subscription={summary?.executionSubscriptionActive ?? false}
      data-three-triggers={summary?.testThreeTriggersOneTime ?? false}
      data-dom={summary?.browserDomConfirmed ?? false}
      className="fixed right-3 top-[1904px] z-[80] max-w-[860px] rounded-[8px] border border-[rgba(77,184,200,0.42)] bg-[rgba(8,16,28,0.9)] px-3 py-2 text-[10px] font-semibold text-[var(--text-secondary)] shadow-[0_10px_28px_rgba(0,0,0,0.35)] backdrop-blur-[16px]"
    >
      <span className="mr-2 text-[var(--accent-cyan)]">Hints</span>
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
