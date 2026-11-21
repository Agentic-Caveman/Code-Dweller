import { useLayoutEffect, useRef, useState, type KeyboardEvent as ReactKeyboardEvent } from "react";
import { createPortal } from "react-dom";
import { Check, ChevronRight, Clipboard, Code2, Copy, Languages, Redo2, Scissors, Search, Smile, Undo2 } from "lucide-react";
import { getPortalCoordinateSystem, normalizeViewportCoordinates } from "../../utils/contextMenuGeometry";
import { displayNativeMenuLabel, type NativeComposerItem, type NativeComposerRequest } from "./composerNativeTypes";

/** Position in viewport-rendered pixels (same coordinate space as pointer
 * clientX/Y and getBoundingClientRect). The visualViewport width/height can be
 * layout pixels under Code Dweller's root zoom and must not be mixed with
 * rendered rects: that previously clamped the menu hundreds of pixels above
 * the right click. Flip next to the pointer when the menu is tall. */
export function nativeComposerMenuAnchor(
  point: { x: number; y: number },
  size: { width: number; height: number },
  viewport: { width: number; height: number },
  gap = 4,
) {
  const margin = 4;
  const fit = (value: number, extent: number, limit: number) =>
    Math.max(margin, Math.min(value, Math.max(margin, limit - extent - margin)));
  const left = point.x + gap + size.width <= viewport.width - margin
    ? point.x + gap : point.x - gap - size.width;
  const top = point.y + gap + size.height <= viewport.height - margin
    ? point.y + gap : point.y - gap - size.height;
  return {
    x: fit(left, size.width, viewport.width),
    y: fit(top, size.height, viewport.height),
  };
}

// Submenus must be portalled: keeping them inside the scrollable main menu
// clips Writing direction, More tools, and nested spelling suggestions.
function NativeSubmenu({ anchor, label, children, onKeyDown }: {
  anchor: HTMLElement | null;
  label: string;
  children: React.ReactNode;
  onKeyDown: (event: ReactKeyboardEvent<HTMLDivElement>) => void;
}) {
  const menu = useRef<HTMLDivElement>(null);
  const [point, setPoint] = useState({ left: 0, top: 0 });
  useLayoutEffect(() => {
    if (!anchor || !menu.current) return;
    const bounds = anchor.getBoundingClientRect();
    const width = menu.current.getBoundingClientRect().width;
    const height = menu.current.getBoundingClientRect().height;
    setPoint({
      left: bounds.right + width > window.innerWidth ? Math.max(4, bounds.left - width + 4) : bounds.right - 4,
      top: Math.max(4, Math.min(bounds.top, window.innerHeight - height - 4)),
    });
  }, [anchor]);
  const element = <div ref={menu} role="menu" aria-label={label} data-native-composer-submenu="true"
    onKeyDown={onKeyDown}
    style={point}
    className="fixed z-[301] min-w-[190px] max-w-[min(300px,80vw)] max-h-[min(70vh,520px)] overflow-y-auto rounded-surface border border-[var(--glass-border-hi)] bg-[rgba(24,24,27,0.98)] p-1 text-[12px] leading-[16px] text-[var(--text-secondary)] shadow-[0_16px_40px_rgba(0,0,0,0.55)]"
  >{children}</div>;
  return typeof document === "undefined" ? element : createPortal(element, document.body);
}

function iconForNativeItem(item: NativeComposerItem) {
  // Name is the unlocalized WebView2 command identity; label is user-facing
  // localized text and must not be parsed for command semantics.
  switch (item.name.toLowerCase()) {
    case "emoji": return Smile;
    case "undo": return Undo2;
    case "redo": return Redo2;
    case "cut": return Scissors;
    case "copy": return Copy;
    case "paste": case "pasteandmatchstyle": return Clipboard;
    case "writingdirection": return Languages;
    case "inspectelement": return Code2;
    case "selectall": return Search;
    default: return null;
  }
}

/** The native commands belong to WebView2; only the presentation is ours. */
export function NativeComposerMenu({ request, point, onSelect, onClose }: {
  request: NativeComposerRequest;
  point: { x: number; y: number };
  onSelect: (commandId: number) => void;
  onClose: () => void;
}) {
  const container = useRef<HTMLDivElement>(null);
  const anchors = useRef(new Map<string, HTMLButtonElement>());
  const [expanded, setExpanded] = useState<number[]>([]);
  const [position, setPosition] = useState(() =>
    typeof document === "undefined" ? { left: point.x + 4, top: point.y + 4 }
      : normalizeViewportCoordinates(point, getPortalCoordinateSystem(document.body, document.documentElement)));

  useLayoutEffect(() => {
    const element = container.current;
    if (!element) return;
    const place = () => {
      const rendered = element.getBoundingClientRect();
      const anchored = nativeComposerMenuAnchor(point, rendered, {
        width: window.innerWidth, height: window.innerHeight,
      });
      const next = normalizeViewportCoordinates(anchored,
        getPortalCoordinateSystem(document.body, document.documentElement), 0);
      setPosition((current) => current.left === next.left && current.top === next.top ? current : next);
    };
    place();
    window.addEventListener("resize", place);
    return () => window.removeEventListener("resize", place);
  }, [point.x, point.y]);

  const onKeyDown = (event: ReactKeyboardEvent<HTMLDivElement>) => {
    if (event.key === "Escape") { event.preventDefault(); onClose(); return; }
    if (event.key === "ArrowLeft") { event.preventDefault(); setExpanded((current) => current.slice(0, -1)); return; }
    const buttons = [...event.currentTarget.querySelectorAll<HTMLButtonElement>("button[role='menuitem']:not(:disabled)")]
      .filter((button) => button.offsetParent !== null);
    if (["ArrowUp", "ArrowDown", "Home", "End"].includes(event.key)) {
      if (!buttons.length) return;
      event.preventDefault();
      const index = buttons.indexOf(document.activeElement as HTMLButtonElement);
      const next = event.key === "Home" ? 0 : event.key === "End" ? buttons.length - 1
        : event.key === "ArrowDown" ? (index + 1) % buttons.length
          : (index - 1 + buttons.length) % buttons.length;
      buttons[next]?.focus();
    } else if (event.key === "ArrowRight" || event.key === "Enter") {
      const current = document.activeElement as HTMLButtonElement | null;
      if (current?.dataset.nativeSubmenu) {
        event.preventDefault();
        const id = Number(current.dataset.nativeSubmenu);
        setExpanded((levels) => [...levels, id]);
      }
    }
  };

  const renderItems = (items: NativeComposerItem[], depth: number): React.ReactNode => items.map((item, index) => {
    if (item.kind === "separator") return <div key={`separator-${depth}-${index}`} role="separator" className="mx-1 my-1 border-t border-[var(--glass-border-hi)]" />;
    const submenu = item.kind === "submenu";
    const open = expanded[depth] === index;
    const Icon = iconForNativeItem(item);
    const label = displayNativeMenuLabel(item.label);
    const anchorKey = `${depth}:${index}`;
    return <div key={`${item.id}-${index}`} className="relative" onMouseEnter={() => {
      setExpanded((levels) => submenu ? [...levels.slice(0, depth), index] : levels.slice(0, depth));
    }}>
      <button
        type="button"
        role="menuitem"
        aria-haspopup={submenu ? "menu" : undefined}
        aria-expanded={submenu ? open : undefined}
        data-native-submenu={submenu ? index : undefined}
        data-native-command-id={submenu ? undefined : item.id}
        ref={(node) => { if (node) anchors.current.set(anchorKey, node); else anchors.current.delete(anchorKey); }}
        disabled={!item.enabled}
        onMouseDown={(event) => event.preventDefault()}
        onClick={() => submenu ? setExpanded((levels) => [...levels.slice(0, depth), index]) : onSelect(item.id)}
        className="flex min-h-[30px] w-full items-center gap-2 rounded-control px-2 py-1 text-left text-[12px] leading-[16px] hover:bg-[rgba(231,229,224,0.1)] hover:text-[var(--text-primary)] focus-visible:outline focus-visible:outline-2 focus-visible:outline-[var(--mode-accent)] disabled:cursor-not-allowed disabled:opacity-50"
      >
        {(item.kind === "checkbox" || item.kind === "radio") && item.checked
          ? <Check size={14} className="shrink-0" />
          : Icon ? <Icon size={14} className="shrink-0" />
            : <span aria-hidden="true" className="w-[14px] shrink-0" />}
        <span className="min-w-0 flex-1 truncate">{label}</span>
        {item.shortcut && <span className="shrink-0 text-[11px] text-[var(--text-muted)]">{item.shortcut}</span>}
        {submenu && <ChevronRight size={14} />}
      </button>
      {submenu && open && <NativeSubmenu anchor={anchors.current.get(anchorKey) ?? null}
        label={label} onKeyDown={onKeyDown}>{renderItems(item.children, depth + 1)}</NativeSubmenu>}
    </div>;
  });

  const menu = <div ref={container} role="menu" data-context-menu="true" data-context-menu-target="native-composer"
    aria-label="Composer context menu"
    tabIndex={-1}
    onKeyDown={onKeyDown}
    onContextMenu={(event) => event.preventDefault()}
    onPointerDown={(event) => event.stopPropagation()}
    style={{ left: position.left, top: position.top }}
    className="fixed z-[300] flex min-w-[190px] max-w-[min(300px,95vw)] max-h-[min(70vh,520px)] flex-col gap-0.5 overflow-y-auto rounded-surface border border-[var(--glass-border-hi)] bg-[rgba(24,24,27,0.98)] p-1 text-[12px] leading-[16px] text-[var(--text-secondary)] shadow-[0_16px_40px_rgba(0,0,0,0.55)]"
  >{renderItems(request.items, 0)}</div>;
  return typeof document === "undefined" ? menu : createPortal(menu, document.body);
}
