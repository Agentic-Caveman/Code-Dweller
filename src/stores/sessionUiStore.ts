import { create } from "zustand";
import { instrumentSessionUiSet, instrumentSessionUiStoreSetState } from "../diagnostics/transitionInstrumentation";

import { browserStateSnapshot, type BrowserViewportState } from "../ipc/browserController";


import {
  hintsDisableAll,
  hintsDismiss,
  hintsGetState,
  hintsMarkFired,
  hintsResetAll,
  hintsSetGlobalEnabled,
  type HintId,
  type HintRecord,
  type HintStateSnapshot } from "../ipc/hints";

import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { listenExecutionEvents, type ExecutionEvent } from "../ipc/executionStream";
import type { CodeModeStoreHook } from "./codeModeStore";
import {
  CONSOLE_OUTPUT_EVENT_NAME,
  consoleGetPreferences,
  consoleResize,
  consoleSetPreferences,
  consoleStart,
  consoleStateSnapshot,
  consoleStop,
  consoleSubmitCommand,
  consoleWrite,
  type ConsoleCommandRecord,
  type ConsolePreferences,
  type ConsoleShell,
  type ConsoleStateSnapshot } from "../ipc/console";
import { consoleCdCommand, exitMarkerCommand } from "../lib/consoleCommands";
import { maxDockedPanelWidth, PANEL_CONFIG, PANEL_IDS, type PanelBounds, type PanelId, type PanelMode, type PanelRuntimeState } from "../panels/types";

interface ConsoleOutputEvent {
  sessionId: string;
  chunk: string;
}




function isBrowserEvent(event: ExecutionEvent) {
  return (
    typeof event.type === "string" &&
    (event.type.startsWith("browser") || event.type.startsWith("debug"))
  );
}
let browserExecutionUnlisten: (() => void) | null = null;

function isConsoleExecutionEvent(event: ExecutionEvent) {
  return typeof event.type === "string" && event.type.startsWith("console");
}

let consoleOutputUnlisten: UnlistenFn | null = null;
let consoleExecutionUnlisten: UnlistenFn | null = null;
let consoleSubscribing = false;
let consoleWorkspaceUnsubscribe: (() => void) | null = null;

async function ensureConsoleSubscriptions(load: () => Promise<ConsoleStateSnapshot>, bumpOutputVersion: () => void) {
  if (!hasTauriRuntime() || consoleSubscribing || (consoleOutputUnlisten && consoleExecutionUnlisten)) return;
  consoleSubscribing = true;
  try {
    consoleOutputUnlisten ??= await listen<ConsoleOutputEvent>(CONSOLE_OUTPUT_EVENT_NAME, (event) => {
      useSessionUiStore.setState((state) => {
        if (!state.consoleSnapshot) return { consoleOutputVersion: state.consoleOutputVersion + 1 };
        return {
          consoleOutputVersion: state.consoleOutputVersion + 1,
          consoleSnapshot: {
            ...state.consoleSnapshot,
            output: `${state.consoleSnapshot.output}${event.payload.chunk}` } };
      });
      bumpOutputVersion();
    });
    consoleExecutionUnlisten ??= await listenExecutionEvents((event) => {
      if (isConsoleExecutionEvent(event)) void load().catch(() => undefined);
    });
  } finally {
    consoleSubscribing = false;
  }
}

function currentCodeWorkspaceRoot(codeMode: CodeModeStoreHook): string | undefined {
  return codeMode.getState().workspaceRoot ?? undefined;
}

function updateConsoleSnapshotCwd(cwd: string) {
  useSessionUiStore.setState((state) => {
    if (!state.consoleSnapshot) return state;
    return {
      consoleSnapshot: {
        ...state.consoleSnapshot,
        cwd,
      },
    };
  });
}

async function softCdConsoleToWorkspaceRoot(root: string) {
  const snapshot = useSessionUiStore.getState().consoleSnapshot;
  if (!snapshot?.running || !root || snapshot.cwd === root) return;
  const shell = snapshot.shell;
  const command = consoleCdCommand(shell, root);
  await useSessionUiStore.getState().submitConsole(command);
  const sessionId = useSessionUiStore.getState().activeSessionId;
  await consoleWrite({ data: `${command}\n${exitMarkerCommand(shell)}`, sessionId });
  updateConsoleSnapshotCwd(root);
}

function ensureConsoleWorkspaceSubscription(codeMode: CodeModeStoreHook) {
  if (consoleWorkspaceUnsubscribe) consoleWorkspaceUnsubscribe();
  consoleWorkspaceUnsubscribe = codeMode.subscribe((state, previous) => {
    if (state.workspaceRoot === previous.workspaceRoot || !state.workspaceRoot) return;
    void softCdConsoleToWorkspaceRoot(state.workspaceRoot).catch((error: unknown) => {
      useSessionUiStore.setState({ consoleError: errorText(error) });
    });
  });
}

export type { HintId, HintRecord, HintStateSnapshot };

export interface HintDefinition {
  id: HintId;
  title: string;
  body: string;
  targetSelector: string;
}

export interface ActiveHint extends HintDefinition {
  triggeredAt: number;
  source: string;
}

const HINT_DEFINITIONS: Record<HintId, HintDefinition> = {
  model_loaded: {
    id: "model_loaded",
    title: "Tune offload after loading",
    body: "This slider is where you trade speed, VRAM, and stability after a local model is ready.",
    targetSelector: "[data-layer-offload-slider], [data-offload-slider]" },
  context_compact: {
    id: "context_compact",
    title: "Compact before the window gets tight",
    body: "When context grows, compaction preserves the useful trail and keeps the next request grounded.",
    targetSelector: "[data-compact-behavior-target], [data-token-counter='composer']" },
  frontier_connected: {
    id: "frontier_connected",
    title: "Frontier models join the same switcher",
    body: "Connected providers show up here alongside local routing, so model choice stays in one place.",
    targetSelector: "[data-model-switcher], [data-model-control-tab='Frontier']" },
  autonomous_enabled: {
    id: "autonomous_enabled",
    title: "Autonomous is powerful, FAFO is louder",
    body: "Autonomous mode can act without the usual rhythm. Keep the hard-boundary prompts in mind.",
    targetSelector: "[data-autonomous-mode-target], [data-autonomous-preapproval-panel]" },
  incognito_enabled: {
    id: "incognito_enabled",
    title: "Private sessions stay private",
    body: "Incognito blocks durable memory writes and keeps the session from becoming long-term context.",
    targetSelector: "[data-composer-toggle='incognito']" },
  session_deleted: {
    id: "session_deleted",
    title: "Deleted sessions go through trash",
    body: "Session deletion is staged for recovery first; permanent cleanup belongs to the trash flow.",
    targetSelector: "[data-session-delete], [data-session-delete-all]" } };

const DEFAULT_RECORD: HintRecord = {
  enabled: true,
  fired: false,
  firedAt: null,
  dismissedAt: null };


function hasTauriRuntime() {
  return Boolean((globalThis as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__);
}

function normalizeRecords(snapshot: HintStateSnapshot): Record<HintId, HintRecord> {
  const records = {} as Record<HintId, HintRecord>;
  for (const hintId of Object.keys(HINT_DEFINITIONS) as HintId[]) {
    records[hintId] = snapshot.hints[hintId] ?? { ...DEFAULT_RECORD };
  }
  return records;
}

function errorText(error: unknown) {
  if (error instanceof Error) return error.message;
  return String(error);
}

/** Panels with a docked resize edge; see `PanelChrome`. */
const RESIZABLE_DOCKED_PANELS = new Set<PanelId>(["files", "diff", "agents", "browser", "artifacts"]);

export function clampPanelWidth(panelId: PanelId, width: number): number {
  const minWidth = PANEL_CONFIG[panelId].minWidth;
  return Math.min(maxDockedPanelWidth(panelId), Math.max(minWidth, Math.round(width)));
}

function percentFromEvent(event: ExecutionEvent): number {
  const max = Number(event.max ?? event.contextMax ?? 0);
  const contextSize = Number(event.context_size ?? event.contextSize ?? event.current ?? 0);
  return max > 0 ? Math.round((contextSize / max) * 100) : 0;
}

function hintForExecutionEvent(event: ExecutionEvent): HintId | null {
  if (event.type === "modelLoaded") return "model_loaded";
  if (event.type === "compactFired") return "context_compact";
  if (event.type === "tokenCount" && percentFromEvent(event) >= 70) return "context_compact";
  return null;
}


const createInitialPanels = (): Record<PanelId, PanelRuntimeState> => ({
  files: {
    mode: "closed",
    bounds: PANEL_CONFIG.files.defaultBounds,
    alwaysOnTop: false,
    persisted: false },
  diff: {
    mode: "closed",
    bounds: PANEL_CONFIG.diff.defaultBounds,
    alwaysOnTop: false,
    persisted: false },
  browser: {
    mode: "closed",
    bounds: PANEL_CONFIG.browser.defaultBounds,
    alwaysOnTop: false,
    persisted: false },
  artifacts: {
    mode: "closed",
    bounds: PANEL_CONFIG.artifacts.defaultBounds,
    alwaysOnTop: false,
    persisted: false },
  agents: {
    mode: "closed",
    bounds: PANEL_CONFIG.agents.defaultBounds,
    alwaysOnTop: false,
    persisted: false },
  console: {
    mode: "closed",
    bounds: PANEL_CONFIG.console.defaultBounds,
    alwaysOnTop: false,
    persisted: false },
  projectRoot: {
    mode: "closed",
    bounds: PANEL_CONFIG.projectRoot.defaultBounds,
    alwaysOnTop: false,
    persisted: false } });

export interface SessionUiSnapshot {
  panels: Record<PanelId, PanelRuntimeState>;
  dockOrder: PanelId[];
  planDagOpen: boolean;
  openDrawer: "chat" | null;
  noThink: boolean;
  incognito: boolean;
}

export type PersistedSessionPanelState = Pick<SessionUiSnapshot, "panels" | "dockOrder" | "planDagOpen">;

function clonePanels(panels: Record<PanelId, PanelRuntimeState>): Record<PanelId, PanelRuntimeState> {
  return Object.fromEntries(
    Object.entries(panels).map(([panelId, panel]) => [panelId, {
      ...panel,
      bounds: { ...panel.bounds },
    }]),
  ) as Record<PanelId, PanelRuntimeState>;
}

function freshSessionUiSnapshot(): SessionUiSnapshot {
  return {
    panels: createInitialPanels(),
    dockOrder: [],
    planDagOpen: false,
    openDrawer: null,
    noThink: false,
    incognito: false,
  };
}

function sessionUiKey(sessionId: string | null): string {
  return sessionId?.trim() || "\u0000unscoped";
}

function snapshotFromState(state: Pick<SessionUiStore, "panels" | "dockOrder" | "planDagOpen" | "openDrawer" | "noThink" | "incognito">): SessionUiSnapshot {
  return {
    panels: clonePanels(state.panels),
    dockOrder: [...state.dockOrder],
    planDagOpen: state.planDagOpen,
    openDrawer: state.openDrawer,
    noThink: state.noThink,
    incognito: state.incognito,
  };
}

interface SessionUiStore {
  /**
   * PRESENTATION ONLY: the surface whose UI snapshot is currently projected
   * into the flat fields below. Driven by `surfaceFocusStore`, never by a
   * session load. Panel modes, drawers and widths for every session live in
   * `sessionStates`; read another session's with `sessionUiSnapshotForSession`.
   */
  activeSessionId: string | null;
  /** Drop everything held for a session the backend no longer has. */
  forgetSession: (sessionId: string) => void;
  sessionStates: Record<string, SessionUiSnapshot>;
  setActiveSessionId: (sessionId: string | null) => void;
  setPanelModeForSession: (sessionId: string, panelId: PanelId, mode: PanelMode) => void;
  setPanelBoundsForSession: (sessionId: string, panelId: PanelId, bounds: PanelBounds, persisted: boolean) => void;
  setPanelAlwaysOnTopForSession: (sessionId: string, panelId: PanelId, alwaysOnTop: boolean) => void;
  setPanelWidthForSession: (sessionId: string, panelId: PanelId, width: number) => void;
  hydratePanelStateForSession: (sessionId: string, snapshot: PersistedSessionPanelState) => void;
  setPlanDagOpenForSession: (sessionId: string, open: boolean) => void;
  panels: Record<PanelId, PanelRuntimeState>;
  // Chronological docked-open order; the most recently opened panel docks
  // closest to the right edge. Panels leave the list when closed/detached.
  dockOrder: PanelId[];
  planDagOpen: boolean;
  openDrawer: "chat" | null;
  noThink: boolean;
  incognito: boolean;
  setPanelMode: (panelId: PanelId, mode: PanelMode) => void;
  setPanelBounds: (panelId: PanelId, bounds: PanelBounds, persisted: boolean) => void;
  setPanelWidth: (panelId: PanelId, width: number) => void;
  panelDockWidth: (panelId: PanelId) => number;
  setPanelAlwaysOnTop: (panelId: PanelId, alwaysOnTop: boolean) => void;
  setPlanDagOpen: (open: boolean) => void;
  setOpenDrawer: (drawer: "chat" | null) => void;
  toggleOpenDrawer: (drawer: "chat") => void;
  toggleNoThink: () => void;
  toggleNoThinkForSession: (sessionId: string | null) => void;
  toggleIncognito: () => void;

  // Console State
  consoleSnapshot: ConsoleStateSnapshot | null;
  consolePreferences: ConsolePreferences | null;
  consoleLoaded: boolean;
  consoleLoading: boolean;
  consoleError: string | null;
  consoleOutputVersion: number;
  loadConsole: (codeMode: CodeModeStoreHook) => Promise<ConsoleStateSnapshot>;
  startConsole: (codeMode: CodeModeStoreHook, shell?: ConsoleShell) => Promise<ConsoleStateSnapshot>;
  stopConsole: () => Promise<ConsoleStateSnapshot>;
  writeConsole: (data: string) => Promise<void>;
  submitConsole: (command: string) => Promise<ConsoleCommandRecord>;
  resizeConsole: (cols: number, rows: number) => Promise<void>;
  setConsolePreferences: (preferences: ConsolePreferences) => Promise<ConsolePreferences>;

  // Hint State
  hintsGlobalEnabled: boolean;
  hintRecords: Record<HintId, HintRecord>;
  activeHint: ActiveHint | null;
  helpMode: boolean;
  hintsInitialized: boolean;
  hintEventSubscriptionActive: boolean;
  hintLastError: string | null;
  lastShowMeAroundSource: string | null;
  hintTriggeredIds: HintId[];
  hintDefinitions: Record<HintId, HintDefinition>;
  initializeHints: () => Promise<HintStateSnapshot>;
  hydrateHints: (snapshot: HintStateSnapshot) => void;
  triggerHint: (hintId: HintId, source?: string) => Promise<boolean>;
  acceptExecutionEvent: (event: ExecutionEvent) => Promise<HintId | null>;
  dismissActiveHint: (reason?: "manual" | "auto") => Promise<void>;
  disableAllHints: () => Promise<void>;
  setHintsGlobalEnabled: (enabled: boolean) => Promise<void>;
  resetAllHints: () => Promise<void>;
  showMeAround: (source: string) => Promise<void>;
  toggleHelpMode: () => void;
  setHelpMode: (enabled: boolean) => void;

  // Browser State
  browserState: BrowserViewportState | null;
  browserLoaded: boolean;
  browserLoading: boolean;
  browserError: string | null;
  loadBrowser: () => Promise<BrowserViewportState>;
}

export const useSessionUiStore = instrumentSessionUiStoreSetState(create<SessionUiStore>((set, get) => {
  const instrumentedSet = instrumentSessionUiSet<SessionUiStore>(set);
  return {
  activeSessionId: null,
  sessionStates: {},

  forgetSession: (sessionId: string) =>
    instrumentedSet((state) => {
      const sessionStates = { ...state.sessionStates };
      delete sessionStates[sessionUiKey(sessionId)];
      return {
        sessionStates,
        // The projection cannot go on describing a session that is gone.
        ...(state.activeSessionId === sessionId
          ? { activeSessionId: null, ...freshSessionUiSnapshot() }
          : {}),
      };
    }),
  panels: createInitialPanels(),
  dockOrder: [],
  planDagOpen: false,
  openDrawer: null,
  noThink: false,
  incognito: false,
  setActiveSessionId: (sessionId) =>
    instrumentedSet((state) => {
      const normalized = sessionId?.trim() || null;
      if (state.activeSessionId === normalized) return state;
      const sessionStates = { ...state.sessionStates };
      sessionStates[sessionUiKey(state.activeSessionId)] = snapshotFromState(state);
      const next = sessionStates[sessionUiKey(normalized)] ?? freshSessionUiSnapshot();
      return {
        activeSessionId: normalized,
        sessionStates,
        panels: clonePanels(next.panels),
        dockOrder: [...next.dockOrder],
        planDagOpen: next.planDagOpen,
        openDrawer: next.openDrawer,
        noThink: next.noThink,
        incognito: next.incognito,
      };
    }),
  setPanelModeForSession: (sessionId, panelId, mode) =>
    instrumentedSet((state) => {
      const normalized = sessionId.trim();
      if (!normalized) return state;
      if (state.activeSessionId === normalized) {
        const panel = state.panels[panelId];
        const panels = {
          ...state.panels,
          [panelId]: { ...panel, mode, alwaysOnTop: mode === "detached" ? panel.alwaysOnTop : false },
        };
        const dockOrder = mode === "docked"
          ? state.dockOrder.includes(panelId) ? state.dockOrder : [...state.dockOrder, panelId]
          : state.dockOrder.filter((id) => id !== panelId);
        return { panels, dockOrder };
      }
      const key = sessionUiKey(normalized);
      const current = state.sessionStates[key] ?? freshSessionUiSnapshot();
      const panel = current.panels[panelId];
      const panels = {
        ...current.panels,
        [panelId]: { ...panel, mode, alwaysOnTop: mode === "detached" ? panel.alwaysOnTop : false },
      };
      const dockOrder = mode === "docked"
        ? current.dockOrder.includes(panelId) ? current.dockOrder : [...current.dockOrder, panelId]
        : current.dockOrder.filter((id) => id !== panelId);
      return {
        sessionStates: {
          ...state.sessionStates,
          [key]: { ...current, panels, dockOrder },
        },
      };
    }),
  setPanelBoundsForSession: (sessionId, panelId, bounds, persisted) =>
    instrumentedSet((state) => {
      const normalized = sessionId.trim();
      if (!normalized) return state;
      if (state.activeSessionId === normalized) {
        return {
          panels: {
            ...state.panels,
            [panelId]: { ...state.panels[panelId], bounds: { ...bounds }, persisted },
          },
        };
      }
      const key = sessionUiKey(normalized);
      const current = state.sessionStates[key] ?? freshSessionUiSnapshot();
      return {
        sessionStates: {
          ...state.sessionStates,
          [key]: {
            ...current,
            panels: {
              ...current.panels,
              [panelId]: { ...current.panels[panelId], bounds: { ...bounds }, persisted },
            },
          },
        },
      };
    }),
  setPanelWidthForSession: (sessionId, panelId, width) =>
    instrumentedSet((state) => {
      const normalized = sessionId.trim();
      if (!normalized) return state;
      const nextWidth = clampPanelWidth(panelId, width);
      const update = (snapshot: SessionUiSnapshot): SessionUiSnapshot => ({
        ...snapshot,
        panels: {
          ...snapshot.panels,
          [panelId]: {
            ...snapshot.panels[panelId],
            bounds: { ...snapshot.panels[panelId].bounds, width: nextWidth },
            persisted: true,
          },
        },
      });
      if (state.activeSessionId === normalized) {
        const next = update(snapshotFromState(state));
        return { panels: next.panels };
      }
      const key = sessionUiKey(normalized);
      const current = state.sessionStates[key] ?? freshSessionUiSnapshot();
      return { sessionStates: { ...state.sessionStates, [key]: update(current) } };
    }),
  hydratePanelStateForSession: (sessionId, snapshot) =>
    instrumentedSet((state) => {
      const normalized = sessionId.trim();
      if (!normalized) return state;
      const apply = (current: SessionUiSnapshot): SessionUiSnapshot => {
        const panels = clonePanels(current.panels);
        for (const panelId of PANEL_IDS) {
          const persisted = snapshot.panels[panelId];
          if (!persisted) continue;
          panels[panelId] = {
            ...panels[panelId],
            mode: persisted.mode,
            bounds: { ...persisted.bounds },
            alwaysOnTop: persisted.alwaysOnTop,
            persisted: true,
          };
        }
        const dockOrder = [...new Set(snapshot.dockOrder.filter((panelId) => PANEL_IDS.includes(panelId)))]
          .filter((panelId) => panels[panelId].mode === "docked");
        for (const panelId of PANEL_IDS) {
          if (panels[panelId].mode === "docked" && !dockOrder.includes(panelId)) dockOrder.push(panelId);
        }
        return { ...current, panels, dockOrder, planDagOpen: snapshot.planDagOpen === true };
      };
      if (state.activeSessionId === normalized) {
        const next = apply(snapshotFromState(state));
        return { panels: next.panels, dockOrder: next.dockOrder, planDagOpen: next.planDagOpen };
      }
      const key = sessionUiKey(normalized);
      const current = state.sessionStates[key] ?? freshSessionUiSnapshot();
      return { sessionStates: { ...state.sessionStates, [key]: apply(current) } };
    }),
  setPanelAlwaysOnTopForSession: (sessionId, panelId, alwaysOnTop) =>
    instrumentedSet((state) => {
      const normalized = sessionId.trim();
      if (!normalized) return state;
      if (state.activeSessionId === normalized) {
        return {
          panels: {
            ...state.panels,
            [panelId]: { ...state.panels[panelId], alwaysOnTop },
          },
        };
      }
      const key = sessionUiKey(normalized);
      const current = state.sessionStates[key] ?? freshSessionUiSnapshot();
      return {
        sessionStates: {
          ...state.sessionStates,
          [key]: {
            ...current,
            panels: {
              ...current.panels,
              [panelId]: { ...current.panels[panelId], alwaysOnTop },
            },
          },
        },
      };
    }),
  setPlanDagOpenForSession: (sessionId, open) =>
    instrumentedSet((state) => {
      const normalized = sessionId.trim();
      if (!normalized) return state;
      if (state.activeSessionId === normalized) return { planDagOpen: open };
      const key = sessionUiKey(normalized);
      const current = state.sessionStates[key] ?? freshSessionUiSnapshot();
      return {
        sessionStates: {
          ...state.sessionStates,
          [key]: { ...current, planDagOpen: open },
        },
      };
    }),
  setPanelMode: (panelId, mode) =>
    instrumentedSet((state) => {
      const panels = {
        ...state.panels,
        [panelId]: {
          ...state.panels[panelId],
          mode,
          alwaysOnTop: mode === "detached" ? state.panels[panelId].alwaysOnTop : false } };
      const dockOrder =
        mode === "docked"
          ? state.dockOrder.includes(panelId)
            ? state.dockOrder
            : [...state.dockOrder, panelId]
          : state.dockOrder.filter((id) => id !== panelId);
      return { panels, dockOrder };
    }),
  setPanelBounds: (panelId, bounds, persisted) =>
    instrumentedSet((state) => ({
      panels: {
        ...state.panels,
        [panelId]: { ...state.panels[panelId], bounds, persisted } } })),
  setPanelWidth: (panelId, width) => {
    // No owner here: this is the pre-session projection. A panel belonging to a
    // real session is resized through `setPanelWidthForSession` by the surface
    // that owns it, which is what PanelChrome now calls.
    const nextWidth = clampPanelWidth(panelId, width);
    instrumentedSet((state) => ({
      panels: {
        ...state.panels,
        [panelId]: {
          ...state.panels[panelId],
          bounds: { ...state.panels[panelId].bounds, width: nextWidth },
          persisted: true } } }));
  },
  panelDockWidth: (panelId) => {
    const panel = get().panels[panelId];
    // Only the panels that carry a drag edge read their width back from the
    // store. For the rest, `bounds.width` is the detached window's size and has
    // nothing to say about how wide they dock.
    if (RESIZABLE_DOCKED_PANELS.has(panelId) && panel.persisted) {
      return clampPanelWidth(panelId, panel.bounds.width);
    }
    return PANEL_CONFIG[panelId].width;
  },
  setPanelAlwaysOnTop: (panelId, alwaysOnTop) =>
    instrumentedSet((state) => ({
      panels: {
        ...state.panels,
        [panelId]: { ...state.panels[panelId], alwaysOnTop } } })),
  setPlanDagOpen: (open) => instrumentedSet({ planDagOpen: open }),
  setOpenDrawer: (drawer) => instrumentedSet({ openDrawer: drawer }),
  toggleOpenDrawer: (drawer) =>
    instrumentedSet((state) => ({ openDrawer: state.openDrawer === drawer ? null : drawer })),
  toggleNoThink: () => instrumentedSet((state) => ({ noThink: !state.noThink })),
  toggleNoThinkForSession: (sessionId) =>
    instrumentedSet((state) => {
      const normalized = sessionId?.trim() || null;
      if (state.activeSessionId === normalized) return { noThink: !state.noThink };
      const key = sessionUiKey(normalized);
      const current = state.sessionStates[key] ?? freshSessionUiSnapshot();
      return {
        sessionStates: {
          ...state.sessionStates,
          [key]: { ...current, noThink: !current.noThink },
        },
      };
    }),
  toggleIncognito: () => instrumentedSet((state) => ({ incognito: !state.incognito })),

  browserState: null,
  browserLoaded: false,
  browserLoading: false,
  browserError: null,
  loadBrowser: async () => {
    instrumentedSet({ browserLoading: true, browserError: null });
    try {
      const snapshot = await browserStateSnapshot();
      instrumentedSet({ browserState: snapshot, browserLoaded: true, browserLoading: false, browserError: null });
      if (!browserExecutionUnlisten) {
        browserExecutionUnlisten = await listenExecutionEvents((event) => {
          if (isBrowserEvent(event)) void get().loadBrowser().catch(() => undefined);
        });
      }
      return snapshot;
    } catch (error) {
      const message = error instanceof Error ? error.message : "browser controller unavailable";
      instrumentedSet({ browserLoading: false, browserError: message });
      throw error;
    }
  },


  consoleSnapshot: null,
  consolePreferences: null,
  consoleLoaded: false,
  consoleLoading: false,
  consoleError: null,
  consoleOutputVersion: 0,
  loadConsole: async (codeMode) => {
    instrumentedSet({ consoleLoading: true, consoleError: null });
    try {
      const [snapshot, preferences] = await Promise.all([consoleStateSnapshot(), consoleGetPreferences()]);
      instrumentedSet({ consoleSnapshot: snapshot, consolePreferences: preferences, consoleLoaded: true, consoleLoading: false, consoleError: null });
      await ensureConsoleSubscriptions(() => get().loadConsole(codeMode), () => undefined);
      ensureConsoleWorkspaceSubscription(codeMode);
      return snapshot;
    } catch (error) {
      const message = error instanceof Error ? error.message : "console unavailable";
      instrumentedSet({ consoleLoading: false, consoleError: message });
      throw error;
    }
  },
  startConsole: async (codeMode, shell) => {
    instrumentedSet({ consoleLoading: true, consoleError: null });
    try {
      const cwd = currentCodeWorkspaceRoot(codeMode);
      const sessionId = get().activeSessionId;
      const snapshot = await consoleStart({ shell, cwd, sessionId, cols: 100, rows: 28 });
      instrumentedSet({ consoleSnapshot: snapshot, consoleLoaded: true, consoleLoading: false, consoleError: null });
      await ensureConsoleSubscriptions(() => get().loadConsole(codeMode), () => undefined);
      ensureConsoleWorkspaceSubscription(codeMode);
      return snapshot;
    } catch (error) {
      const message = error instanceof Error ? error.message : "console start failed";
      instrumentedSet({ consoleLoading: false, consoleError: message });
      throw error;
    }
  },
  stopConsole: async () => {
    const snapshot = await consoleStop();
    instrumentedSet({ consoleSnapshot: snapshot });
    return snapshot;
  },
  writeConsole: (data) => consoleWrite({ data, sessionId: get().activeSessionId }),
  submitConsole: async (command) => {
    const record = await consoleSubmitCommand({
      command,
      sessionId: get().activeSessionId,
    });
    instrumentedSet((state) => {
      if (!state.consoleSnapshot) return state;
      return {
        consoleSnapshot: {
          ...state.consoleSnapshot,
          commands: [...state.consoleSnapshot.commands, record] } };
    });
    return record;
  },
  resizeConsole: (cols, rows) => consoleResize({ cols, rows }),
  setConsolePreferences: async (preferences) => {
    const nextPreferences = await consoleSetPreferences(preferences);
    instrumentedSet({ consolePreferences: nextPreferences });
    return nextPreferences;
  },

  hintsGlobalEnabled: true,
  hintRecords: Object.fromEntries(
    (Object.keys(HINT_DEFINITIONS) as HintId[]).map((hintId) => [hintId, { ...DEFAULT_RECORD }]),
  ) as Record<HintId, HintRecord>,
  activeHint: null,
  helpMode: false,
  hintsInitialized: false,
  hintEventSubscriptionActive: false,
  hintLastError: null,
  lastShowMeAroundSource: null,
  hintTriggeredIds: [],
  hintDefinitions: HINT_DEFINITIONS,

  initializeHints: async () => {
    const snapshot = await hintsGetState();
    get().hydrateHints(snapshot);
    ensureHintEngineSubscription();
    return snapshot;
  },

  hydrateHints: (snapshot) => {
    instrumentedSet({
      hintsGlobalEnabled: snapshot.globalEnabled,
      hintRecords: normalizeRecords(snapshot),
      hintsInitialized: true,
      hintLastError: null });
  },

  triggerHint: async (hintId, source = "surface") => {
    if (!get().hintsInitialized) {
      await get().initializeHints().catch((error: unknown) => {
        instrumentedSet({ hintLastError: errorText(error) });
      });
    }
    const state = get();
    const record = state.hintRecords[hintId] ?? DEFAULT_RECORD;
    if (!state.hintsGlobalEnabled || !record.enabled || record.fired || state.activeHint) return false;
    const definition = state.hintDefinitions[hintId];
    const snapshot = await hintsMarkFired(hintId, source);
    instrumentedSet({
      hintsGlobalEnabled: snapshot.globalEnabled,
      hintRecords: normalizeRecords(snapshot),
      activeHint: { ...definition, triggeredAt: Date.now(), source },
      hintTriggeredIds: [...state.hintTriggeredIds, hintId],
      hintLastError: null });
    return true;
  },

  acceptExecutionEvent: async (event) => {
    const hintId = hintForExecutionEvent(event);
    if (!hintId) return null;
    const fired = await get().triggerHint(hintId, `execution:${event.type}`);
    return fired ? hintId : null;
  },

  dismissActiveHint: async () => {
    const active = get().activeHint;
    if (!active) return;
    instrumentedSet({ activeHint: null });
    const snapshot = await hintsDismiss(active.id);
    get().hydrateHints(snapshot);
  },

  disableAllHints: async () => {
    const snapshot = await hintsDisableAll();
    instrumentedSet({ activeHint: null });
    get().hydrateHints(snapshot);
  },

  setHintsGlobalEnabled: async (enabled) => {
    const snapshot = await hintsSetGlobalEnabled(enabled);
    get().hydrateHints(snapshot);
  },

  resetAllHints: async () => {
    const snapshot = await hintsResetAll();
    instrumentedSet({ activeHint: null, hintTriggeredIds: [] });
    get().hydrateHints(snapshot);
  },

  showMeAround: async (source) => {
    const snapshot = await hintsResetAll();
    instrumentedSet({ activeHint: null, hintTriggeredIds: [], lastShowMeAroundSource: source });
    get().hydrateHints(snapshot);
  },

  toggleHelpMode: () => instrumentedSet((state) => ({ helpMode: !state.helpMode })),
  setHelpMode: (enabled) => instrumentedSet({ helpMode: enabled }) };
}));

export function sessionUiSnapshotForSession(
  state: Pick<SessionUiStore, "activeSessionId" | "sessionStates" | "panels" | "dockOrder" | "planDagOpen" | "openDrawer" | "noThink" | "incognito">,
  sessionId: string | null,
): SessionUiSnapshot {
  const normalized = sessionId?.trim() || null;
  return state.activeSessionId === normalized
    ? snapshotFromState(state)
    : state.sessionStates[sessionUiKey(normalized)] ?? freshSessionUiSnapshot();
}


let hintExecutionUnlisten: (() => void) | null = null;
export function ensureHintEngineSubscription() {
  if (hintExecutionUnlisten) return;

  if (hasTauriRuntime()) {
    void listenExecutionEvents((event) => {
      void useSessionUiStore.getState().acceptExecutionEvent(event);
    })
      .then((unlisten) => {
        hintExecutionUnlisten = unlisten;
        useSessionUiStore.setState({ hintEventSubscriptionActive: true });
      })
      .catch((error) => {
        useSessionUiStore.setState({ hintLastError: errorText(error), hintEventSubscriptionActive: false });
      });
  }
}


if (import.meta.hot) {
  import.meta.hot.dispose(() => {
    consoleOutputUnlisten?.();
    consoleExecutionUnlisten?.();
    browserExecutionUnlisten?.();
    hintExecutionUnlisten?.();
  });
}
