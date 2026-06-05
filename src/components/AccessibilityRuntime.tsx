import { useEffect, useRef, useState } from "react";
import { useChatHistoryStore } from "../stores/chatHistoryStore";
import { isPanelId, PANEL_IDS, type PanelId, type PanelMode } from "../panels/types";
import { useSessionUiStore } from "../stores/sessionUiStore";
import { usePermissionStore } from "../stores/permissionStore";
import { useTaskBoardStore } from "../stores/taskBoardStore";

const INTERACTIVE_SELECTOR =
  'button, a[href], input, textarea, select, [role="button"], [role="menuitem"], [role="menuitemradio"], [tabindex]:not([tabindex="-1"])';

function compactText(value: string | null | undefined) {
  return String(value ?? "").replace(/\s+/g, " ").trim();
}

function elementLabel(element: HTMLElement) {
  const existing = element.getAttribute("aria-label") || element.getAttribute("aria-labelledby");
  if (existing) return existing;
  const title = compactText(element.getAttribute("title"));
  if (title) return title;
  const help = compactText(element.getAttribute("data-help"));
  if (help) return help;
  const placeholder = compactText((element as HTMLInputElement | HTMLTextAreaElement).placeholder);
  if (placeholder) return placeholder;
  const text = compactText(element.textContent);
  if (text) return text.slice(0, 120);
  const dataKey = compactText(element.dataset.settingsToggle ?? element.dataset.importChoice ?? element.dataset.panelClose);
  if (dataKey) return dataKey;
  return "Interactive control";
}

function focusableWithin(root: ParentNode) {
  return [...root.querySelectorAll<HTMLElement>(INTERACTIVE_SELECTOR)].filter((element) => {
    const disabled = element.matches(":disabled") || element.getAttribute("aria-disabled") === "true";
    const rect = element.getBoundingClientRect();
    return !disabled && rect.width > 0 && rect.height > 0;
  });
}

function firstFocusable(root: HTMLElement) {
  return focusableWithin(root)[0] ?? root;
}

function focusPanel(panelId: PanelId) {
  window.setTimeout(() => {
    const panel = document.querySelector<HTMLElement>(`[data-panel-id='${panelId}']`);
    if (!panel) return;
    setAttributeIfChanged(panel, "data-a11y-focused", "true");
    firstFocusable(panel).focus();
  }, 0);
}

function panelModesFromSignature(signature: string): Record<PanelId, PanelMode> {
  const entries = signature.split("|").map((entry) => entry.split(":") as [PanelId, PanelMode]);
  return Object.fromEntries(entries) as Record<PanelId, PanelMode>;
}

function findActiveModal() {
  return document.querySelector<HTMLElement>(
    '[role="dialog"], [data-smart-paste-modal], [data-task-activity-modal]',
  );
}

function clickModalClose(modal: HTMLElement) {
  const close =
    modal.querySelector<HTMLElement>("[data-smart-paste-action='close']") ??
    modal.querySelector<HTMLElement>("[data-a11y-close]") ??
    [...modal.querySelectorAll<HTMLElement>("button")].find((button) =>
      /close|cancel|deny/i.test(elementLabel(button)),
    );
  close?.click();
}

function setAttributeIfChanged(element: HTMLElement, name: string, value: string) {
  if (element.getAttribute(name) !== value) {
    element.setAttribute(name, value);
  }
}

function ensureInteractiveMetadata() {
  const elements = [...document.querySelectorAll<HTMLElement>(INTERACTIVE_SELECTOR)];
  for (const element of elements) {
    const label = elementLabel(element);
    if (!element.getAttribute("aria-label") && !element.getAttribute("aria-labelledby")) {
      setAttributeIfChanged(element, "aria-label", label);
    }
    if (!element.getAttribute("data-help")) {
      setAttributeIfChanged(element, "data-help", label.endsWith(".") ? label : `${label}.`);
    }
    setAttributeIfChanged(element, "data-a11y-label-present", "true");
  }

  for (const modal of document.querySelectorAll<HTMLElement>("[data-smart-paste-modal], [data-task-activity-modal]")) {
    setAttributeIfChanged(modal, "role", "dialog");
    setAttributeIfChanged(modal, "aria-modal", "true");
    setAttributeIfChanged(modal, "tabindex", "-1");
    setAttributeIfChanged(modal, "data-a11y-modal", "true");
  }
}

export function AccessibilityRuntime() {
  const [politeMessage, setPoliteMessage] = useState("");
  const [assertiveMessage, setAssertiveMessage] = useState("");
  const tasksSignature = useTaskBoardStore((store) => store.tasks.map((task) => `${task.taskId}:${task.status}`).join("|"));
  const panelModesSignature = useSessionUiStore((store) =>
    PANEL_IDS.map((panelId) => `${panelId}:${store.panels[panelId].mode}`).join("|"),
  );
  const activePermission = usePermissionStore((store) => store.requests[0] ?? null);
  const messages = useChatHistoryStore((store) => store.messages);
  const previousTasks = useRef(tasksSignature);
  const previousPanelModes = useRef<Record<PanelId, PanelMode> | null>(null);
  const previousMessageStatuses = useRef<Record<string, string>>({});
  const modalRef = useRef<HTMLElement | null>(null);
  const modalReturnFocus = useRef<HTMLElement | null>(null);
  const panelReturnFocus = useRef<HTMLElement | null>(null);

  useEffect(() => {
    const media = window.matchMedia("(prefers-reduced-motion: reduce)");
    const forced = window.matchMedia("(forced-colors: active)");
    document.documentElement.dataset.reducedMotionSupport = "true";
    document.documentElement.dataset.prefersReducedMotion = String(media.matches);
    document.documentElement.dataset.forcedColorsSupport = "true";
    document.documentElement.dataset.forcedColorsActive = String(forced.matches);
  }, []);

  useEffect(() => {
    const scan = () => {
      ensureInteractiveMetadata();
      const modal = findActiveModal();
      if (modal && modal !== modalRef.current) {
        modalReturnFocus.current = document.activeElement instanceof HTMLElement ? document.activeElement : null;
        modalRef.current = modal;
        window.setTimeout(() => firstFocusable(modal).focus(), 0);
      }
      if (!modal && modalRef.current) {
        modalRef.current = null;
        modalReturnFocus.current?.focus();
        modalReturnFocus.current = null;
      }
    };
    // The scan walks every interactive element in the document, so running it
    // once per mutation is pathological: during streaming / live task updates
    // the MutationObserver fires continuously, scans stack up faster than they
    // drain, the observer's record queue balloons, and the webview goes
    // unresponsive. Coalesce all bursts into at most one scan per ~400ms.
    let pending: number | null = null;
    const scheduleScan = () => {
      if (pending !== null) return;
      pending = window.setTimeout(() => {
        pending = null;
        scan();
      }, 400);
    };

    let idleCallback: number | null = null;
    let timeoutCallback: number | null = null;
    const runDeferredScan = () => {
      idleCallback = null;
      timeoutCallback = null;
      console.time("[accessibility] deferred initial scan");
      console.log("[accessibility] deferred initial scan started");
      scan();
      console.timeEnd("[accessibility] deferred initial scan");
    };
    console.log("[accessibility] deferred initial scan scheduled");
    const requestIdle = window.requestIdleCallback as ((callback: IdleRequestCallback) => number) | undefined;
    const cancelIdle = window.cancelIdleCallback as ((handle: number) => void) | undefined;
    if (requestIdle) {
      idleCallback = requestIdle(runDeferredScan);
    } else {
      timeoutCallback = window.setTimeout(runDeferredScan, 50);
    }
    const observer = new MutationObserver(scheduleScan);
    observer.observe(document.body, { childList: true, subtree: true });
    // TEMPORARY: disabled for CPU profiling
    // const interval = window.setInterval(scheduleScan, 2000);
    return () => {
      observer.disconnect();
      // window.clearInterval(interval);
      if (idleCallback !== null) cancelIdle?.(idleCallback);
      if (timeoutCallback !== null) window.clearTimeout(timeoutCallback);
      if (pending !== null) window.clearTimeout(pending);
    };
  }, []);

  useEffect(() => {
    const next = panelModesFromSignature(panelModesSignature);
    const previous = previousPanelModes.current;
    previousPanelModes.current = next;
    if (!previous) return;
    const openedPanel = PANEL_IDS.find((panelId) => previous[panelId] === "closed" && next[panelId] !== "closed");
    if (openedPanel) focusPanel(openedPanel);
  }, [panelModesSignature]);

  useEffect(() => {
    const onPointer = (event: MouseEvent) => {
      const target = event.target instanceof HTMLElement ? event.target : null;
      const opener = target?.closest<HTMLElement>("[data-panel-header-button]");
      if (opener) panelReturnFocus.current = opener;
      const close = target?.closest<HTMLElement>("[data-panel-close]");
      if (close) {
        const panelId = close.dataset.panelClose;
        window.setTimeout(() => {
          const returnTarget = panelReturnFocus.current ?? document.querySelector<HTMLElement>(`[data-panel-header-button='${panelId}']`);
          returnTarget?.focus();
        }, 0);
      }
    };
    const onKeyDown = (event: KeyboardEvent) => {
      const modal = modalRef.current;
      if (event.key === "Escape") {
        if (modal) {
          event.preventDefault();
          clickModalClose(modal);
          return;
        }
        const activePanel =
          document.activeElement instanceof HTMLElement
            ? document.activeElement.closest<HTMLElement>("[data-panel-id]")
            : null;
        const panel = activePanel ?? document.querySelector<HTMLElement>("[data-panel-id]");
        const panelId = panel?.dataset.panelId ?? null;
        if (isPanelId(panelId)) {
          event.preventDefault();
          useSessionUiStore.getState().setPanelMode(panelId, "closed");
          const returnTarget =
            panelReturnFocus.current ?? document.querySelector<HTMLElement>(`[data-panel-header-button='${panelId}']`);
          window.setTimeout(() => returnTarget?.focus(), 0);
        }
        return;
      }
      if (event.key !== "Tab" || !modal) return;
      const focusables = focusableWithin(modal);
      if (focusables.length === 0) return;
      const first = focusables[0];
      const last = focusables[focusables.length - 1];
      if (event.shiftKey && document.activeElement === first) {
        event.preventDefault();
        last.focus();
      } else if (!event.shiftKey && document.activeElement === last) {
        event.preventDefault();
        first.focus();
      }
    };
    window.addEventListener("click", onPointer, true);
    window.addEventListener("keydown", onKeyDown, true);
    return () => {
      window.removeEventListener("click", onPointer, true);
      window.removeEventListener("keydown", onKeyDown, true);
    };
  }, []);

  useEffect(() => {
    const handler = (event: Event) => {
      const detail = (event as CustomEvent<{ message?: string; assertive?: boolean }>).detail;
      const message = compactText(detail?.message);
      if (!message) return;
      if (detail?.assertive) setAssertiveMessage(message);
      else setPoliteMessage(message);
    };
    window.addEventListener("code-dweller:a11y-announce", handler);
    return () => window.removeEventListener("code-dweller:a11y-announce", handler);
  }, []);

  useEffect(() => {
    if (previousTasks.current && previousTasks.current !== tasksSignature) {
      setPoliteMessage("Task state changed.");
    }
    previousTasks.current = tasksSignature;
  }, [tasksSignature]);

  useEffect(() => {
    if (activePermission) {
      setAssertiveMessage(`Permission prompt: ${activePermission.description}`);
    }
  }, [activePermission?.requestId, activePermission?.description]);

  useEffect(() => {
    const previous = previousMessageStatuses.current;
    const next: Record<string, string> = {};
    for (const message of messages) {
      next[message.id] = message.status;
      if (
        message.role === "assistant" &&
        previous[message.id] === "streaming" &&
        message.status !== "streaming"
      ) {
        setPoliteMessage("Chat response complete.");
      }
    }
    previousMessageStatuses.current = next;
  }, [messages]);

  return (
    <>
      <span
        className="sr-only"
        data-accessibility-runtime="ready"
        data-streaming-announcement-policy="turn-completion"
      >
        Accessibility runtime ready
      </span>
      <span className="sr-only" aria-live="polite" aria-atomic="true" data-accessibility-announcer="polite">
        {politeMessage}
      </span>
      <span className="sr-only" aria-live="assertive" aria-atomic="true" data-accessibility-announcer="assertive">
        {assertiveMessage}
      </span>
    </>
  );
}
