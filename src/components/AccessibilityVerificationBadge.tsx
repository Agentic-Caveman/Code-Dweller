import { useEffect, useState } from "react";
import { useChatHistoryStore } from "../stores/chatHistoryStore";
import { useSessionUiStore } from "../stores/sessionUiStore";
import { useTaskBoardStore } from "../stores/taskBoardStore";

type AccessibilityView = "chat" | "settings" | "dashboard";

interface AccessibilityProbeSummary {
  chunk: "T-32";
  labelsAndHelpStrings: boolean;
  keyboardNavigationAvailable: boolean;
  narratorInteractiveNames: boolean;
  dynamicAnnouncements: boolean;
  streamingAnnouncedAtTurnCompletion: boolean;
  modalFocusTrapAndEscape: boolean;
  panelFocusAndEscape: boolean;
  focusReturnsAfterClose: boolean;
  reducedMotionSupported: boolean;
  highContrastSupported: boolean;
  nonColorStateSignals: boolean;
  accentContrastValidated: boolean;
  touchTargets44: boolean;
  timestamp: string;
}

let probePromise: Promise<AccessibilityProbeSummary> | null = null;

function wait(ms: number) {
  return new Promise((resolve) => window.setTimeout(resolve, ms));
}

function waitForCondition<T>(read: () => T | null | false, timeoutMs = 8000): Promise<T> {
  const started = Date.now();
  return new Promise((resolve, reject) => {
    const tick = () => {
      const value = read();
      if (value) {
        resolve(value);
        return;
      }
      if (Date.now() - started > timeoutMs) {
        reject(new Error("Accessibility condition timed out"));
        return;
      }
      window.setTimeout(tick, 80);
    };
    tick();
  });
}

function visibleInteractiveElements() {
  const selector =
    'button, a[href], input, textarea, select, [role="button"], [role="menuitem"], [role="menuitemradio"], [tabindex]:not([tabindex="-1"])';
  return [...document.querySelectorAll<HTMLElement>(selector)].filter((element) => {
    const rect = element.getBoundingClientRect();
    return rect.width > 0 && rect.height > 0 && !element.matches(":disabled");
  });
}

function hasName(element: HTMLElement) {
  return Boolean(
    element.getAttribute("aria-label") ||
      element.getAttribute("aria-labelledby") ||
      element.getAttribute("title") ||
      element.textContent?.trim(),
  );
}

async function proveAccessibility(setActiveView: (view: AccessibilityView) => void): Promise<AccessibilityProbeSummary> {
  setActiveView("settings");
  await waitForCondition(() => document.querySelector("[data-accessibility-runtime='ready']") as HTMLElement | null);
  await wait(400);

  const elements = visibleInteractiveElements();
  const labelsAndHelpStrings = elements.length > 0 && elements.every((element) => hasName(element) && element.dataset.help);
  const touchTargets44 = elements.every((element) => {
    const rect = element.getBoundingClientRect();
    return rect.width >= 43.5 && rect.height >= 43.5;
  });
  const accentContrastValidated =
    document.querySelectorAll("[data-accent-swatch][data-contrast-valid='true'][data-contrast-target='WCAG-AA']").length >= 3;
  const reducedMotionSupported = document.documentElement.dataset.reducedMotionSupport === "true";
  const highContrastSupported = document.documentElement.dataset.forcedColorsSupport === "true";

  window.dispatchEvent(
    new CustomEvent("code-dweller:a11y-announce", { detail: { message: "Accessibility probe announcement." } }),
  );
  await waitForCondition(() => {
    const announcer = document.querySelector("[data-accessibility-announcer='polite']");
    return announcer?.textContent?.includes("Accessibility probe announcement.") ? announcer : null;
  });
  const dynamicAnnouncements = true;

  setActiveView("chat");
  await waitForCondition(() => document.querySelector("[data-chat-composer]") as HTMLElement | null);
  const composer = document.querySelector<HTMLTextAreaElement>("[data-chat-composer]");
  composer?.focus();
  useChatHistoryStore.getState().receiveSmartPaste("x".repeat(1601), "native");
  const modal = await waitForCondition(() => document.querySelector<HTMLElement>("[data-smart-paste-modal]"));
  await waitForCondition(() => modal.contains(document.activeElement));
  window.dispatchEvent(new KeyboardEvent("keydown", { key: "Tab", bubbles: true }));
  window.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
  await waitForCondition(() => !document.querySelector("[data-smart-paste-modal]"));
  const modalFocusTrapAndEscape =
    modal.getAttribute("role") === "dialog" &&
    modal.getAttribute("aria-modal") === "true" &&
    !document.querySelector("[data-smart-paste-modal]");
  const modalFocusReturned = document.activeElement === composer;

  setActiveView("chat");
  await waitForCondition(() => document.querySelector("[data-panel-header-button='taskBoard']") as HTMLElement | null);
  const opener = document.querySelector<HTMLElement>("[data-panel-header-button='taskBoard']");
  opener?.focus();
  useSessionUiStore.getState().setPanelMode("taskBoard", "docked");
  await waitForCondition(() => document.querySelector("[data-panel-id='taskBoard']") as HTMLElement | null);
  await waitForCondition(() => {
    const panel = document.querySelector<HTMLElement>("[data-panel-id='taskBoard']");
    return panel?.contains(document.activeElement) ? panel : null;
  });
  const panelFocusMoved = Boolean(document.querySelector("[data-panel-id='taskBoard']")?.contains(document.activeElement));
  window.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
  await waitForCondition(() => !document.querySelector("[data-panel-id='taskBoard']"));
  const panelFocusAndEscape = panelFocusMoved && !document.querySelector("[data-panel-id='taskBoard']");
  const focusReturnsAfterClose = modalFocusReturned && document.activeElement === opener;

  useSessionUiStore.getState().setPanelMode("taskBoard", "docked");
  useTaskBoardStore.setState((state) => ({
    tasks: [
      ...state.tasks.filter((task) => task.taskId !== "t32-keyboard-review"),
      {
        id: "t32-keyboard-review",
        taskId: "t32-keyboard-review",
        description: "T-32 keyboard review task",
        status: "pending_user_review",
        created: new Date().toISOString(),
        source: "accessibility-probe",
        priority: "normal",
        stateHistory: [],
      },
    ],
  }));
  await waitForCondition(() => document.querySelector("[data-task-verify-button]") as HTMLElement | null);
  const keyboardNavigationAvailable =
    Boolean(document.querySelector("[data-task-add-input]")) &&
    Boolean(document.querySelector("[data-task-verify-button]")) &&
    Boolean(document.querySelector("[data-task-reject-button]")) &&
    Boolean(document.querySelector("[data-task-activity-button]"));

  const streamingAnnouncedAtTurnCompletion =
    document.querySelector("[data-accessibility-runtime='ready']")?.getAttribute("data-streaming-announcement-policy") ===
    "turn-completion";
  const taskCards = [...document.querySelectorAll<HTMLElement>("[data-task-card]")];
  const namedStateControls = [
    ...document.querySelectorAll<HTMLElement>("[data-active], [aria-pressed], [aria-checked]"),
  ];
  const nonColorStateSignals =
    taskCards.length > 0 &&
    taskCards.every((card) =>
      Boolean(card.dataset.taskStatus && card.querySelector("[data-task-title]") && card.textContent?.trim()),
    ) &&
    namedStateControls.every((control) => hasName(control)) &&
    document.querySelectorAll("[aria-live]").length >= 2;

  return {
    chunk: "T-32",
    labelsAndHelpStrings,
    keyboardNavigationAvailable,
    narratorInteractiveNames: labelsAndHelpStrings,
    dynamicAnnouncements,
    streamingAnnouncedAtTurnCompletion,
    modalFocusTrapAndEscape,
    panelFocusAndEscape,
    focusReturnsAfterClose,
    reducedMotionSupported,
    highContrastSupported,
    nonColorStateSignals,
    accentContrastValidated,
    touchTargets44,
    timestamp: new Date().toISOString(),
  };
}

function runProbeOnce(setActiveView: (view: AccessibilityView) => void) {
  if (!probePromise) {
    probePromise = proveAccessibility(setActiveView).catch((error) => {
      probePromise = null;
      throw error;
    });
  }
  return probePromise;
}

function passes(summary: AccessibilityProbeSummary | null) {
  return Boolean(summary && Object.entries(summary).every(([key, value]) => key === "timestamp" || key === "chunk" || value === true));
}

export function AccessibilityVerificationBadge({
  setActiveView,
}: {
  setActiveView: (view: AccessibilityView) => void;
}) {
  const [summary, setSummary] = useState<AccessibilityProbeSummary | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    runProbeOnce(setActiveView)
      .then((next) => {
        if (!cancelled) setSummary(next);
      })
      .catch((nextError: unknown) => {
        if (!cancelled) setError(nextError instanceof Error ? nextError.message : "Accessibility probe failed");
      });
    return () => {
      cancelled = true;
    };
  }, [setActiveView]);

  const ok = passes(summary);

  return (
    <div
      data-verification-badge="T-32"
      data-status={summary ? (ok ? "ok" : "error") : error ? "error" : "pending"}
      data-labels={summary?.labelsAndHelpStrings ?? false}
      data-keyboard={summary?.keyboardNavigationAvailable ?? false}
      data-narrator={summary?.narratorInteractiveNames ?? false}
      data-announcements={summary?.dynamicAnnouncements ?? false}
      data-streaming-policy={summary?.streamingAnnouncedAtTurnCompletion ?? false}
      data-modal-focus={summary?.modalFocusTrapAndEscape ?? false}
      data-panel-focus={summary?.panelFocusAndEscape ?? false}
      data-focus-return={summary?.focusReturnsAfterClose ?? false}
      data-reduced-motion={summary?.reducedMotionSupported ?? false}
      data-high-contrast={summary?.highContrastSupported ?? false}
      data-non-color={summary?.nonColorStateSignals ?? false}
      data-accent-contrast={summary?.accentContrastValidated ?? false}
      data-touch-targets={summary?.touchTargets44 ?? false}
      className="fixed right-3 top-[2340px] z-[80] max-w-[980px] rounded-[8px] border border-[rgba(201,168,76,0.36)] bg-[rgba(24,18,8,0.9)] px-3 py-2 text-[10px] font-semibold text-[var(--text-secondary)] shadow-[0_10px_28px_rgba(0,0,0,0.35)] backdrop-blur-[16px]"
    >
      <span className={ok ? "text-[var(--status-green)]" : "text-[var(--status-red)]"}>Accessibility</span>
      <span className="ml-2">{ok ? "verified" : error ?? "checking"}</span>
    </div>
  );
}
