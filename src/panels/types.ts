import { Diff, FileText, Folder, Globe, Grid2X2, Terminal, type LucideIcon } from "lucide-react";

export const PANEL_IDS = ["files", "diff", "browser", "artifacts", "agents", "console", "projectRoot"] as const;
export const MAX_DOCKED_PANEL_WIDTH = 640;
export const DEFAULT_CODE_DOCKED_WIDTH = 488;

export type PanelId = (typeof PANEL_IDS)[number];
export type PanelMode = "closed" | "docked" | "detached";

/** Left edge every docked panel must leave for the chat column. */
const MIN_CHAT_COLUMN = 420;

/**
 * The 640 ceiling exists so a docked panel cannot reach a centred modal. The
 * browser is the exception: it is a page, and a page cropped to 640 is not
 * usable at the widths people actually browse. It may take the window instead,
 * which is safe because the pane stands down whenever a full-screen surface
 * claims suppression.
 */
export function maxDockedPanelWidth(panelId: PanelId): number {
  if (panelId !== "browser") return MAX_DOCKED_PANEL_WIDTH;
  const available =
    typeof window === "undefined" ? MAX_DOCKED_PANEL_WIDTH : window.innerWidth - MIN_CHAT_COLUMN;
  return Math.max(MAX_DOCKED_PANEL_WIDTH, Math.round(available));
}

export interface PanelBounds {
  x: number;
  y: number;
  width: number;
  height: number;
}

export interface PanelConfig {
  id: PanelId;
  label: string;
  route: string;
  title: string;
  chromeTitle: string;
  width: number;
  minWidth: number;
  minHeight: number;
  icon: LucideIcon;
  tone: "accent" | "blue" | "gold";
  defaultBounds: PanelBounds;
}

export interface PanelRuntimeState {
  mode: PanelMode;
  bounds: PanelBounds;
  alwaysOnTop: boolean;
  persisted: boolean;
}

export const PANEL_CONFIG: Record<PanelId, PanelConfig> = {
  files: {
    id: "files",
    label: "panel-files",
    route: "files",
    title: "Code - Code Dweller",
    chromeTitle: "Code",
    width: DEFAULT_CODE_DOCKED_WIDTH,
    minWidth: 320,
    minHeight: 220,
    icon: FileText,
    tone: "accent",
    defaultBounds: { x: 980, y: 120, width: 760, height: 560 } },
  diff: {
    id: "diff",
    label: "panel-live-diff",
    route: "diff",
    title: "Live Diff - Code Dweller",
    chromeTitle: "Live Diff",
    width: DEFAULT_CODE_DOCKED_WIDTH,
    minWidth: 360,
    minHeight: 220,
    icon: Diff,
    tone: "accent",
    defaultBounds: { x: 960, y: 120, width: 820, height: 620 } },
  browser: {
    id: "browser",
    label: "panel-browser",
    route: "browser",
    title: "Browser - Code Dweller",
    chromeTitle: "Browser",
    // A browser opens at a width you can actually read a page in, not at the
    // code panel's column width.
    width: 760,
    minWidth: 360,
    minHeight: 240,
    icon: Globe,
    tone: "blue",
    defaultBounds: { x: 900, y: 120, width: 900, height: 700 } },
  artifacts: {
    id: "artifacts",
    label: "panel-artifacts",
    route: "artifacts",
    title: "Artifacts - Code Dweller",
    chromeTitle: "Artifacts",
    // Wide enough to read a document in without being a second viewport.
    width: 520,
    minWidth: 380,
    minHeight: 280,
    icon: FileText,
    tone: "gold",
    defaultBounds: { x: 940, y: 130, width: 720, height: 640 } },
  agents: {
    id: "agents",
    label: "panel-agent-runs",
    route: "agents",
    title: "Subagents - Code Dweller",
    chromeTitle: "Subagents",
    width: 288,
    minWidth: 288,
    minHeight: 300,
    icon: Grid2X2,
    tone: "blue",
    defaultBounds: { x: 1040, y: 140, width: 440, height: 620 } },
  console: {
    id: "console",
    label: "panel-console",
    route: "console",
    title: "Console - Code Dweller",
    chromeTitle: "Console",
    width: 488,
    minWidth: 420,
    minHeight: 300,
    icon: Terminal,
    tone: "accent",
    defaultBounds: { x: 920, y: 180, width: 760, height: 440 } },
  projectRoot: {
    id: "projectRoot",
    label: "panel-project-root",
    route: "projectRoot",
    title: "Project Folder - Code Dweller",
    chromeTitle: "Project Folder",
    width: 288,
    minWidth: 288,
    minHeight: 300,
    icon: Folder,
    tone: "gold",
    defaultBounds: { x: 80, y: 140, width: 360, height: 620 } } };

export function isPanelId(value: string | null): value is PanelId {
  return PANEL_IDS.includes(value as PanelId);
}
