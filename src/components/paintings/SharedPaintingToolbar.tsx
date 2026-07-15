import type { ReactNode } from "react";
import {
  ArrowUpRight,
  Circle,
  Diamond,
  EyeOff,
  Minus,
  MousePointer2,
  Pencil,
  Square,
  Type,
} from "lucide-react";
import type { PaintingTool } from "./usePaintingCanvas";

/**
 * Shared drawing-tool metadata + centered rounded painting-toolbar shell.
 * Both PaintOverlay and Cave Wall consume DRAWING_TOOLS (nine tools, keys 1–9).
 * The shell owns dimensions, button sizing, active styling, shortcut labels,
 * separators, and contextual-hint placement under the tray.
 */

export type DrawingToolId = PaintingTool;

export interface DrawingToolMeta {
  tool: DrawingToolId;
  label: string;
  key: string;
  /** Stable lucide-style id for tests / inventory without mounting icons. */
  iconId: string;
}

/** The nine drawing tools shared by Cave Wall and Paint the Cave (keys 1–9). */
export const DRAWING_TOOLS: readonly DrawingToolMeta[] = [
  {
    tool: "select",
    iconId: "mouse-pointer-2",
    label: "Select / move (1)",
    key: "1",
  },
  { tool: "pen", iconId: "pencil", label: "Pen (2)", key: "2" },
  { tool: "rect", iconId: "square", label: "Rectangle (3)", key: "3" },
  { tool: "ellipse", iconId: "circle", label: "Ellipse (4)", key: "4" },
  { tool: "diamond", iconId: "diamond", label: "Diamond (5)", key: "5" },
  {
    tool: "arrow",
    iconId: "arrow-up-right",
    label:
      "Arrow (6) — drag for straight, or click-click to place bends (Enter/Esc to finish)",
    key: "6",
  },
  {
    tool: "line",
    iconId: "minus",
    label:
      "Line (7) — drag for straight, or click-click to place bends (Enter/Esc to finish)",
    key: "7",
  },
  {
    tool: "text",
    iconId: "type",
    label: "Text (8) — or double-click anywhere",
    key: "8",
  },
  {
    tool: "redact",
    iconId: "eye-off",
    label: "Redact (9) — baked opaque before send/save",
    key: "9",
  },
] as const;

export const DRAWING_TOOL_BY_KEY: Record<string, DrawingToolId> = Object.fromEntries(
  DRAWING_TOOLS.map((entry) => [entry.key, entry.tool]),
);

export const DRAWING_TOOL_ORDER: DrawingToolId[] = DRAWING_TOOLS.map((t) => t.tool);

/** Icon nodes for UI (not in pure metadata so tests stay DOM-free). */
export function drawingToolIcon(tool: DrawingToolId, size = 15): ReactNode {
  switch (tool) {
    case "select":
      return <MousePointer2 size={size} />;
    case "pen":
      return <Pencil size={size} />;
    case "rect":
      return <Square size={size} />;
    case "ellipse":
      return <Circle size={size} />;
    case "diamond":
      return <Diamond size={size} />;
    case "arrow":
      return <ArrowUpRight size={size} />;
    case "line":
      return <Minus size={size} />;
    case "text":
      return <Type size={size} />;
    case "redact":
      return <EyeOff size={size} />;
  }
}

/** Shell sizing tokens owned by the shared toolbar (not per-surface). */
export const TOOLBAR_SHELL = {
  buttonClass:
    "relative flex h-8 w-8 shrink-0 items-center justify-center rounded-[8px] transition",
  activeClass: "bg-[rgba(var(--mode-accent-rgb),0.18)] text-[var(--mode-accent)]",
  inactiveClass:
    "text-[var(--text-secondary)] hover:bg-[rgba(231,229,224,0.09)] hover:text-[var(--text-primary)]",
  shortcutClass: "absolute bottom-0.5 right-1 text-[8px] text-[var(--text-muted)]",
  separatorClass: "mx-1 h-5 w-px shrink-0 bg-[var(--glass-border)]",
  trayClass:
    "flex items-center gap-0.5 rounded-[12px] border border-[var(--glass-border-hi)] bg-[rgba(22,22,25,0.94)] px-1.5 py-1.5 shadow-[0_12px_36px_rgba(0,0,0,0.5)]",
  /** Centered under the tray; does not shift the tray. */
  hintClass:
    "mono rounded-[8px] border border-[var(--glass-border)] bg-[rgba(22,22,25,0.85)] px-2.5 py-1 text-[10px] text-[var(--text-muted)]",
  /**
   * Horizontally centered (independent of left/right clusters), attached
   * hanging BELOW the header bar — never vertically centered on it, which
   * would poke the tray above the container top where overflow-hidden and
   * the window titlebar clip it.
   */
  centerColumnClass:
    "pointer-events-none absolute left-1/2 top-full z-20 mt-2 flex -translate-x-1/2 flex-col items-center gap-1",
  centerTrayInteractiveClass: "pointer-events-auto",
} as const;

export function toolbarButtonClass(active: boolean): string {
  return `${TOOLBAR_SHELL.buttonClass} ${active ? TOOLBAR_SHELL.activeClass : TOOLBAR_SHELL.inactiveClass}`;
}

export function ToolbarSeparator() {
  return <span className={TOOLBAR_SHELL.separatorClass} aria-hidden />;
}

export interface SharedDrawingToolButtonsProps {
  activeTool: DrawingToolId | string | null;
  onSelect: (tool: DrawingToolId) => void;
  iconSize?: number;
}

/** Renders the nine shared drawing tools with shortcut badges. */
export function SharedDrawingToolButtons({
  activeTool,
  onSelect,
  iconSize = 15,
}: SharedDrawingToolButtonsProps) {
  return (
    <>
      {DRAWING_TOOLS.map(({ tool, label, key }) => (
        <button
          key={tool}
          type="button"
          title={label}
          data-drawing-tool={tool}
          data-shortcut={key}
          onClick={() => onSelect(tool)}
          className={toolbarButtonClass(activeTool === tool)}
        >
          {drawingToolIcon(tool, iconSize)}
          <span className={TOOLBAR_SHELL.shortcutClass}>{key}</span>
        </button>
      ))}
    </>
  );
}

export interface PaintingToolbarShellProps {
  /**
   * Primary tray content (tools + surface-specific controls).
   * Placed in a mathematically centered column of the header.
   */
  tray: ReactNode;
  /** Optional contextual hint chip centered under the tray. */
  hint?: ReactNode | null;
  /** Left cluster (e.g. back + title + dirty). Does not affect tray center. */
  left?: ReactNode;
  /** Optional right cluster (kept empty for Cave Wall so tray stays true-center). */
  right?: ReactNode;
  /** Extra class on the outer header region. */
  className?: string;
  /** data-testid for layout tests. */
  testId?: string;
}

/**
 * Single header region: left/right clusters + absolutely centered tray column.
 * Tray horizontal center is independent of title width (left-1/2 -translate-x-1/2).
 */
export function PaintingToolbarShell({
  tray,
  hint,
  left,
  right,
  className = "",
  testId = "painting-toolbar-shell",
}: PaintingToolbarShellProps) {
  return (
    <div
      data-testid={testId}
      className={`relative flex h-12 shrink-0 items-center border-b border-[var(--glass-border)] px-4 ${className}`}
    >
      <div
        data-testid="painting-toolbar-left"
        className="relative z-0 flex min-w-0 max-w-[min(40%,280px)] flex-1 items-center gap-2"
      >
        {left}
      </div>
      <div className={TOOLBAR_SHELL.centerColumnClass} data-testid="painting-toolbar-center">
        <div className={`${TOOLBAR_SHELL.trayClass} ${TOOLBAR_SHELL.centerTrayInteractiveClass}`} data-testid="painting-toolbar-tray">
          {tray}
        </div>
        {hint != null && hint !== false && (
          <div className={`${TOOLBAR_SHELL.hintClass} ${TOOLBAR_SHELL.centerTrayInteractiveClass}`} data-testid="painting-toolbar-hint">
            {hint}
          </div>
        )}
      </div>
      <div data-testid="painting-toolbar-right" className="relative z-0 flex min-w-0 flex-1 items-center justify-end gap-2">
        {right}
      </div>
    </div>
  );
}

/** Cave Wall left title cluster: Back, truncated editable title, dirty indicator. */
export interface CaveWallTitleClusterProps {
  title: string;
  dirty: boolean;
  onTitleChange: (value: string) => void;
  onBack: () => void;
  backIcon: ReactNode;
}

export function CaveWallTitleCluster({
  title,
  dirty,
  onTitleChange,
  onBack,
  backIcon,
}: CaveWallTitleClusterProps) {
  return (
    <>
      <button
        type="button"
        title="Back to Cave Wall"
        data-testid="cave-wall-back"
        onClick={onBack}
        className="flex h-7 w-7 shrink-0 items-center justify-center rounded-[7px] text-[var(--text-secondary)] transition hover:text-[var(--text-primary)]"
      >
        {backIcon}
      </button>
      <input
        value={title}
        data-testid="cave-wall-title"
        onChange={(event) => onTitleChange(event.target.value)}
        className="mono min-w-0 flex-1 truncate border-none bg-transparent text-[12px] font-semibold text-[var(--text-primary)] outline-none"
      />
      {dirty && (
        <span
          data-testid="cave-wall-dirty"
          className="mono shrink-0 text-[9px] uppercase tracking-[1px] text-[var(--accent-gold)]"
        >
          unsaved
        </span>
      )}
    </>
  );
}

/** Inventory of Cave Wall tray controls for layout tests (order matters). */
export const CAVE_WALL_TRAY_CONTROL_IDS = [
  "pan",
  ...DRAWING_TOOL_ORDER,
  "lock",
  "zoom-out",
  "zoom-in",
  "undo",
  "redo",
  "send",
  "save",
] as const;

/** Overlay-only controls that must not appear on Cave Wall. */
export const OVERLAY_ONLY_CONTROL_IDS = ["anchors", "hide", "close"] as const;
