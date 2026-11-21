import { createPortal } from "react-dom";
import { useLayoutEffect, useRef, useState, type KeyboardEvent as ReactKeyboardEvent, type RefObject } from "react";
import { clampMeasuredMenuPosition, getPortalCoordinateSystem, getVisualViewportBounds, normalizeViewportCoordinates } from "../../utils/contextMenuGeometry";
import { dispatchContextMenuAction, resolveContextMenuActions } from "./registry";
import { describeError } from "../../lib/describeError";
import type { ContextMenuOpenOptions, ContextMenuTarget } from "./types";

interface MenuState extends ContextMenuOpenOptions {
  id: number;
  target: ContextMenuTarget;
}

export function ContextMenuRenderer({
  menu, menuRef, onClose,
}: {
  menu: MenuState;
  menuRef: RefObject<HTMLDivElement | null>;
  onClose: () => void;
}) {
  const localMenuRef = useRef<HTMLDivElement | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [position, setPosition] = useState(() => {
    if (typeof document === "undefined") return { left: menu.x + 4, top: menu.y + 4 };
    return normalizeViewportCoordinates({ x: menu.x, y: menu.y }, getPortalCoordinateSystem(document.body, document.documentElement));
  });
  const actions = resolveContextMenuActions(menu.target);
  const setMenuElement = (element: HTMLDivElement | null) => {
    localMenuRef.current = element;
    menuRef.current = element;
  };

  useLayoutEffect(() => {
    const element = localMenuRef.current;
    if (!element || typeof document === "undefined" || typeof window === "undefined") return;
    const placeMenu = () => {
      const coordinateSystem = getPortalCoordinateSystem(document.body, document.documentElement);
      const viewport = getVisualViewportBounds(window.visualViewport ?? null, { width: window.innerWidth, height: window.innerHeight });
      const renderedMenu = element.getBoundingClientRect();
      setPosition((current) => clampMeasuredMenuPosition({
        pointer: { x: menu.x, y: menu.y }, currentPosition: current, renderedMenu, viewport, coordinateSystem,
      }));
    };
    placeMenu();
    if (menu.focusFirst) element.querySelector<HTMLButtonElement>("button:not([disabled])")?.focus();
    window.addEventListener("resize", placeMenu);
    window.visualViewport?.addEventListener("resize", placeMenu);
    window.visualViewport?.addEventListener("scroll", placeMenu);
    return () => {
      window.removeEventListener("resize", placeMenu);
      window.visualViewport?.removeEventListener("resize", placeMenu);
      window.visualViewport?.removeEventListener("scroll", placeMenu);
    };
  }, [menu.focusFirst, menu.x, menu.y]);

  const runAction = async (id: string) => {
    if (busy) return;
    setBusy(true);
    setError(null);
    try {
      await dispatchContextMenuAction(menu.target, id);
      setBusy(false);
      onClose();
    } catch (cause) {
      setError(describeError(cause));
      setBusy(false);
    }
  };

  const onMenuKeyDown = (event: ReactKeyboardEvent<HTMLDivElement>) => {
    if (event.key === "Escape") {
      event.preventDefault();
      onClose();
      return;
    }
    if (!( ["ArrowDown", "ArrowUp", "Home", "End"].includes(event.key))) return;
    const buttons = [...event.currentTarget.querySelectorAll<HTMLButtonElement>("button[role=menuitem]:not([disabled])")];
    if (!buttons.length) return;
    event.preventDefault();
    const current = typeof document === "undefined" ? -1 : buttons.indexOf(document.activeElement as HTMLButtonElement);
    const next = event.key === "Home" ? 0
      : event.key === "End" ? buttons.length - 1
        : event.key === "ArrowDown" ? current < 0 ? 0 : (current + 1) % buttons.length
          : current < 0 ? buttons.length - 1 : (current - 1 + buttons.length) % buttons.length;
    buttons[next].focus();
  };

  const element = (
    <div
      ref={setMenuElement}
      data-context-menu="true"
      data-context-menu-target={menu.target.kind}
      role="menu"
      aria-label="Context menu"
      aria-orientation="vertical"
      tabIndex={-1}
      className="fixed z-[300] flex min-w-[190px] max-w-[min(300px,95vw)] max-h-[min(70vh,520px)] flex-col gap-0.5 overflow-y-auto rounded-surface border border-[var(--glass-border-hi)] bg-[rgba(24,24,27,0.98)] p-1 text-[12px] leading-[16px] text-[var(--text-secondary)] shadow-[0_16px_40px_rgba(0,0,0,0.55)]"
      style={{ left: position.left, top: position.top }}
      onKeyDown={onMenuKeyDown}
      onContextMenu={(event) => event.preventDefault()}
      onPointerDown={(event) => event.stopPropagation()}
    >
      {actions.map((action) => <button
        key={action.id}
        type="button"
        role="menuitem"
        data-context-menu-action={action.id}
        disabled={busy || !action.enabled}
        title={!action.enabled ? action.disabledReason : undefined}
        onClick={() => void runAction(action.id)}
        className="flex min-h-[30px] w-full items-center gap-2 rounded-control px-2 py-1 text-left text-[12px] leading-[16px] hover:bg-[rgba(231,229,224,0.1)] hover:text-[var(--text-primary)] focus-visible:outline focus-visible:outline-2 focus-visible:outline-[var(--mode-accent)] disabled:cursor-not-allowed disabled:opacity-50"
      >
        <action.icon size={14} className="shrink-0" />
        <span className="min-w-0 flex-1 truncate">{action.label}</span>
        {action.shortcut && <span className="shrink-0 text-[11px] text-[var(--text-muted)]">{action.shortcut}</span>}
      </button>)}
      {error && <div role="alert" className="max-w-[350px] whitespace-normal px-2 py-2 text-micro text-[var(--accent-red,#d9534f)]">{error}</div>}
    </div>
  );

  return typeof document === "undefined" ? element : createPortal(element, document.body);
}
