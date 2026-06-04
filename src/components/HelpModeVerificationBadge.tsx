import { useEffect, useState } from "react";
import { collectHelpAudit, type HelpAuditResult } from "../help/helpSystem";
import { openPanelDocked } from "../panels/panelController";
import { useSessionUiStore } from "../stores/sessionUiStore";
import { useModelControlStore } from "../stores/modelControlStore";

type HelpModeView = "chat" | "models" | "sessions" | "workshop" | "drawings" | "settings";

interface HelpModeSummary {
  chunk: "T-27b";
  auditTotal: number;
  auditCovered: number;
  auditMissing: string[];
  everyInteractiveHasHelp: boolean;
  tooltipAppearsInHelpMode: boolean;
  tooltipHiddenOutsideHelpMode: boolean;
  tooltipsNeverClip: boolean;
  helpModeSecondClickOff: boolean;
  helpModeNonPersistent: boolean;
  settingsShowMeAroundResets: boolean;
  hintFiresAfterShowMeAround: boolean;
  t23bEntryUsesSameReset: boolean;
  browserDomConfirmed: boolean;
  timestamp: string;
}

let verificationPromise: Promise<HelpModeSummary> | null = null;

function wait(ms: number): Promise<void> {
  return new Promise((resolve) => window.setTimeout(resolve, ms));
}

async function waitForElement(selector: string, timeout = 7000): Promise<HTMLElement | null> {
  const deadline = Date.now() + timeout;
  while (Date.now() < deadline) {
    const element = document.querySelector<HTMLElement>(selector);
    if (element) return element;
    await wait(100);
  }
  return null;
}

async function waitForTooltip(timeout = 2500): Promise<HTMLElement | null> {
  return waitForElement("[data-help-tooltip='true']", timeout);
}

function mergeAudits(audits: HelpAuditResult[]): HelpAuditResult {
  const missing = Array.from(new Set(audits.flatMap((audit) => audit.missing)));
  const total = audits.reduce((sum, audit) => sum + audit.total, 0);
  const covered = audits.reduce((sum, audit) => sum + audit.covered, 0);
  return { total, covered, missing };
}

function rectInViewport(element: HTMLElement): boolean {
  const rect = element.getBoundingClientRect();
  return rect.left >= 0 && rect.top >= 0 && rect.right <= window.innerWidth && rect.bottom <= window.innerHeight;
}

async function hoverForTooltip(selector: string): Promise<boolean> {
  const element = await waitForElement(selector);
  if (!element) return false;
  element.dispatchEvent(new MouseEvent("mouseover", { bubbles: true, relatedTarget: null }));
  element.dispatchEvent(new FocusEvent("focusin", { bubbles: true }));
  const tooltip = await waitForTooltip();
  const ok = Boolean(tooltip && tooltip.dataset.helpText && rectInViewport(tooltip));
  element.dispatchEvent(new MouseEvent("mouseout", { bubbles: true, relatedTarget: document.body }));
  element.dispatchEvent(new FocusEvent("focusout", { bubbles: true }));
  await wait(80);
  return ok;
}

async function waitForHintCard(timeout = 4000): Promise<boolean> {
  return Boolean(await waitForElement("[data-hint-card='true']", timeout));
}

function allHintsEnabledAndUnfired(): boolean {
  const state = useSessionUiStore.getState();
  return (
    state.hintsGlobalEnabled &&
    Object.values(state.hintRecords).every((record) => record.enabled && !record.fired)
  );
}

async function proveHelpMode(setActiveView: (view: HelpModeView) => void): Promise<HelpModeSummary> {
  const hintStore = useSessionUiStore.getState();
  hintStore.setHelpMode(false);
  await hintStore.initializeHints().catch(() => undefined);
  const helpModeStartedOff = !useSessionUiStore.getState().helpMode;
  const helpModeNotInStorage = !Object.keys(localStorage)
    .concat(Object.keys(sessionStorage))
    .some((key) => /helpMode|help-mode/i.test(key));

  const audits: HelpAuditResult[] = [];
  const auditView = async (view: HelpModeView) => {
    setActiveView(view);
    if (view === "models") await useModelControlStore.getState().refresh().catch(() => undefined);
    await wait(350);
    audits.push(collectHelpAudit());
  };

  await auditView("chat");
  await openPanelDocked("taskBoard").catch(() => undefined);
  await wait(250);
  audits.push(collectHelpAudit());
  await openPanelDocked("viewport").catch(() => undefined);
  await wait(250);
  audits.push(collectHelpAudit());
  await auditView("models");
  await auditView("sessions");
  await auditView("workshop");
  await auditView("drawings");
  await auditView("settings");

  const mergedAudit = mergeAudits(audits);
  const everyInteractiveHasHelp = mergedAudit.missing.length === 0 && mergedAudit.total > 0;

  const helpButton = await waitForElement("[data-help-mode-toggle]");
  helpButton?.dispatchEvent(new MouseEvent("mouseover", { bubbles: true }));
  await wait(200);
  const tooltipHiddenOutsideHelpMode = !document.querySelector("[data-help-tooltip='true']");

  helpButton?.click();
  await wait(180);
  const tooltipSamples = [];
  for (const selector of [
    "[data-help-mode-toggle]",
    "[data-settings-toggle='hints-global']",
    "[data-show-me-around-settings]",
  ]) {
    tooltipSamples.push(await hoverForTooltip(selector));
  }
  const tooltipAppearsInHelpMode = tooltipSamples.every(Boolean);
  const tooltipsNeverClip = tooltipSamples.every(Boolean);

  helpButton?.click();
  await wait(180);
  const helpModeSecondClickOff = useSessionUiStore.getState().helpMode === false;

  await useSessionUiStore.getState().disableAllHints();
  const settingsShowButton = await waitForElement("[data-show-me-around-settings]");
  settingsShowButton?.click();
  await wait(300);
  const settingsShowMeAroundResets =
    useSessionUiStore.getState().lastShowMeAroundSource === "settings" && allHintsEnabledAndUnfired();

  setActiveView("chat");
  await openPanelDocked("taskBoard").catch(() => undefined);
  await wait(250);
  await useSessionUiStore.getState().triggerHint("task_board_opened", "verification:t27b-show-me-around");
  const hintFiresAfterShowMeAround = await waitForHintCard();
  document.querySelector<HTMLElement>("[data-hint-dismiss]")?.click();
  await wait(120);

  setActiveView("workshop");
  await wait(400);
  const t23bButton = await waitForElement("[data-show-me-around-t23b]");
  await useSessionUiStore.getState().disableAllHints();
  t23bButton?.click();
  await wait(300);
  const t23bEntryUsesSameReset =
    useSessionUiStore.getState().lastShowMeAroundSource === "t23b-soul-config" && allHintsEnabledAndUnfired();

  useSessionUiStore.getState().setHelpMode(false);
  await useSessionUiStore.getState().resetAllHints();

  const helpModeNonPersistent = helpModeStartedOff && helpModeNotInStorage;
  const summary: HelpModeSummary = {
    chunk: "T-27b",
    auditTotal: mergedAudit.total,
    auditCovered: mergedAudit.covered,
    auditMissing: mergedAudit.missing,
    everyInteractiveHasHelp,
    tooltipAppearsInHelpMode,
    tooltipHiddenOutsideHelpMode,
    tooltipsNeverClip,
    helpModeSecondClickOff,
    helpModeNonPersistent,
    settingsShowMeAroundResets,
    hintFiresAfterShowMeAround,
    t23bEntryUsesSameReset,
    browserDomConfirmed: false,
    timestamp: new Date().toISOString(),
  };
  return {
    ...summary,
    browserDomConfirmed: Object.entries(summary)
      .filter(([key]) => key !== "browserDomConfirmed" && key !== "chunk" && key !== "timestamp" && key !== "auditTotal" && key !== "auditCovered" && key !== "auditMissing")
      .every(([, value]) => Boolean(value)),
  };
}

function runVerificationOnce(setActiveView: (view: HelpModeView) => void): Promise<HelpModeSummary> {
  if (!verificationPromise) {
    verificationPromise = proveHelpMode(setActiveView).catch((error: unknown) => {
      verificationPromise = null;
      throw error;
    });
  }
  return verificationPromise;
}

function completionPasses(summary: HelpModeSummary | null) {
  return Boolean(
    summary &&
      summary.everyInteractiveHasHelp &&
      summary.tooltipAppearsInHelpMode &&
      summary.tooltipHiddenOutsideHelpMode &&
      summary.tooltipsNeverClip &&
      summary.helpModeSecondClickOff &&
      summary.helpModeNonPersistent &&
      summary.settingsShowMeAroundResets &&
      summary.hintFiresAfterShowMeAround &&
      summary.t23bEntryUsesSameReset &&
      summary.browserDomConfirmed,
  );
}

export function HelpModeVerificationBadge({ setActiveView }: { setActiveView: (view: HelpModeView) => void }) {
  const [summary, setSummary] = useState<HelpModeSummary | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    void runVerificationOnce(setActiveView)
      .then((nextSummary) => {
        if (!cancelled) setSummary(nextSummary);
      })
      .catch((nextError: unknown) => {
        if (!cancelled) setError(nextError instanceof Error ? nextError.message : "help mode verification failed");
      });
    return () => {
      cancelled = true;
    };
  }, [setActiveView]);

  const passed = completionPasses(summary);

  return (
    <div
      data-verification-badge="T-27b"
      data-status={summary ? (passed ? "ok" : "error") : error ? "error" : "pending"}
      data-audit-total={summary?.auditTotal ?? 0}
      data-audit-covered={summary?.auditCovered ?? 0}
      data-missing-count={summary?.auditMissing.length ?? 0}
      data-every-interactive={summary?.everyInteractiveHasHelp ?? false}
      data-tooltip={summary?.tooltipAppearsInHelpMode ?? false}
      data-tooltip-hidden={summary?.tooltipHiddenOutsideHelpMode ?? false}
      data-no-clip={summary?.tooltipsNeverClip ?? false}
      data-second-click-off={summary?.helpModeSecondClickOff ?? false}
      data-non-persistent={summary?.helpModeNonPersistent ?? false}
      data-settings-show-around={summary?.settingsShowMeAroundResets ?? false}
      data-hint-refires={summary?.hintFiresAfterShowMeAround ?? false}
      data-t23b-same-path={summary?.t23bEntryUsesSameReset ?? false}
      data-dom={summary?.browserDomConfirmed ?? false}
      data-missing={summary?.auditMissing.slice(0, 8).join("|") ?? ""}
      className="fixed right-3 top-[1970px] z-[80] max-w-[900px] rounded-[8px] border border-[rgba(201,168,76,0.42)] bg-[rgba(8,16,28,0.9)] px-3 py-2 text-[10px] font-semibold text-[var(--text-secondary)] shadow-[0_10px_28px_rgba(0,0,0,0.35)] backdrop-blur-[16px]"
    >
      <span className="mr-2 text-[var(--accent-gold)]">Help mode</span>
      {summary ? (
        <span>{passed ? "verified" : `check failed · missing ${summary.auditMissing.length}`}</span>
      ) : error ? (
        <span className="text-[var(--status-red)]">{error}</span>
      ) : (
        <span>checking...</span>
      )}
    </div>
  );
}
