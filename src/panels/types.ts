import { Code2, Diff, Eye, Folder, Grid2X2, Terminal, type LucideIcon } from "lucide-react";

export const PANEL_IDS = ["agentViewport", "codeViewport", "taskBoard", "taskDetails", "console", "projectRoot"] as const;
export const MAX_DOCKED_PANEL_WIDTH = 640;
export const DEFAULT_VIEWPORT_DOCKED_WIDTH = 488;

export type PanelId = (typeof PANEL_IDS)[number];
export type PanelMode = "closed" | "docked" | "detached";

export function maxDockedPanelWidth(_panelId: PanelId): number {
  return MAX_DOCKED_PANEL_WIDTH;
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
  tone: "cyan" | "blue" | "gold";
  defaultBounds: PanelBounds;
}

export interface PanelRuntimeState {
  mode: PanelMode;
  bounds: PanelBounds;
  alwaysOnTop: boolean;
  persisted: boolean;
}

export const PANEL_CONFIG: Record<PanelId, PanelConfig> = {
  agentViewport: {
    id: "agentViewport",
    label: "panel-agent-viewport",
    route: "agentViewport",
    title: "Agentic Viewport - Code Dweller",
    chromeTitle: "Agentic Viewport",
    width: DEFAULT_VIEWPORT_DOCKED_WIDTH,
    minWidth: 320,
    minHeight: 220,
    icon: Eye,
    tone: "cyan",
    defaultBounds: { x: 980, y: 120, width: 760, height: 560 } },
  codeViewport: {
    id: "codeViewport",
    label: "panel-code-viewport",
    route: "codeViewport",
    title: "Code Viewport - Code Dweller",
    chromeTitle: "Code Viewport",
    width: DEFAULT_VIEWPORT_DOCKED_WIDTH,
    minWidth: 320,
    minHeight: 220,
    icon: Diff,
    tone: "gold",
    defaultBounds: { x: 980, y: 120, width: 760, height: 560 } },
  taskBoard: {
    id: "taskBoard",
    label: "panel-task-board",
    route: "taskBoard",
    title: "Task Board - Code Dweller",
    chromeTitle: "Task Board",
    width: 288,
    minWidth: 288,
    minHeight: 300,
    icon: Grid2X2,
    tone: "blue",
    defaultBounds: { x: 1040, y: 140, width: 440, height: 620 } },
  taskDetails: {
    id: "taskDetails",
    label: "panel-task-details",
    route: "taskDetails",
    title: "Task Details - Code Dweller",
    chromeTitle: "Task Details",
    width: 360,
    minWidth: 360,
    minHeight: 420,
    icon: Code2,
    tone: "gold",
    defaultBounds: { x: 1120, y: 180, width: 560, height: 520 } },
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
    tone: "cyan",
    defaultBounds: { x: 920, y: 180, width: 760, height: 440 } },
  projectRoot: {
    id: "projectRoot",
    label: "panel-project-root",
    route: "projectRoot",
    title: "Project Root - Code Dweller",
    chromeTitle: "Project Root",
    width: 288,
    minWidth: 288,
    minHeight: 300,
    icon: Folder,
    tone: "gold",
    defaultBounds: { x: 80, y: 140, width: 360, height: 620 } } };

export function isPanelId(value: string | null): value is PanelId {
  return PANEL_IDS.includes(value as PanelId);
}
