import { listen, emit, type UnlistenFn } from "@tauri-apps/api/event";
import { WebviewWindow } from "@tauri-apps/api/webviewWindow";
import { availableMonitors } from "@tauri-apps/api/window";
import { load, type Store } from "@tauri-apps/plugin-store";
import { panelGetRuntimePaths, type PanelRuntimePaths } from "../ipc/commands";
import { useSessionUiStore, type PersistedSessionPanelState } from "../stores/sessionUiStore";
import {
  useWorkspaceDisclosureStore,
  workspaceDisclosureFor,
  type WorkspaceDisclosure,
} from "../stores/workspaceDisclosureStore";
import {
  openSessionWorkspaceSurface,
  closeSessionWorkspaceSurface,
  type WorkspaceSurfaceKind,
} from "../stores/workspaceLayoutStore";
import { PANEL_CONFIG, PANEL_IDS, type PanelBounds, type PanelId } from "./types";

export const PANEL_DOCK_REQUESTED_EVENT = "panel-dock-requested";

let storePromise: Promise<Store | null> | null = null;
let runtimePathsPromise: Promise<PanelRuntimePaths> | null = null;
const registeredBoundsListeners = new Set<string>();
const panelStatePersistQueues = new Map<string, Promise<void>>();

function getRuntimePaths(): Promise<PanelRuntimePaths> {
  runtimePathsPromise ??= panelGetRuntimePaths();
  return runtimePathsPromise;
}

async function getPanelStore(): Promise<Store | null> {
  if (!storePromise) {
    storePromise = getRuntimePaths()
      .then((runtimePaths) =>
        load(runtimePaths.panelStorePath, {
          autoSave: false,
          defaults: {} }),
      )
      .catch(() => null);
  }
  return storePromise;
}

function sessionKey(sessionId?: string): string {
  const normalized = sessionId?.trim();
  return normalized ? normalized.replace(/[^A-Za-z0-9_-]/g, "_").slice(0, 72) : "unscoped";
}

function boundsKey(panelId: PanelId, sessionId?: string) {
  return `${panelId}.${sessionKey(sessionId)}.bounds`;
}

function panelStateKey(sessionId: string): string {
  return `session.${sessionKey(sessionId)}.state`;
}

function currentPanelState(sessionId: string): PersistedSessionPanelState | null {
  const state = useSessionUiStore.getState();
  const snapshot = state.activeSessionId === sessionId
    ? { panels: state.panels, dockOrder: state.dockOrder, planDagOpen: state.planDagOpen }
    : state.sessionStates[sessionId];
  if (!snapshot) return null;
  return { panels: snapshot.panels, dockOrder: [...snapshot.dockOrder], planDagOpen: snapshot.planDagOpen };
}

async function persistPanelSessionStateNow(sessionId: string): Promise<void> {
  const ownerSessionId = sessionId.trim();
  if (!ownerSessionId) return;
  const store = await getPanelStore();
  const snapshot = currentPanelState(ownerSessionId);
  if (!store || !snapshot) return;
  await store.set(panelStateKey(ownerSessionId), snapshot);
  await store.save();
}

export function persistPanelSessionState(sessionId: string): Promise<void> {
  const ownerSessionId = sessionId.trim();
  if (!ownerSessionId) return Promise.resolve();
  const previous = panelStatePersistQueues.get(ownerSessionId) ?? Promise.resolve();
  const next = previous.catch(() => undefined).then(() => persistPanelSessionStateNow(ownerSessionId));
  panelStatePersistQueues.set(ownerSessionId, next);
  const cleanup = () => {
    if (panelStatePersistQueues.get(ownerSessionId) === next) panelStatePersistQueues.delete(ownerSessionId);
  };
  void next.then(cleanup, cleanup);
  return next;
}

async function readBounds(panelId: PanelId, sessionId?: string): Promise<PanelBounds> {
  const store = await getPanelStore();
  const stored = await store?.get<PanelBounds>(boundsKey(panelId, sessionId));
  if (!stored) return PANEL_CONFIG[panelId].defaultBounds;
  return (await isOnScreen(stored)) ? stored : PANEL_CONFIG[panelId].defaultBounds;
}

/**
 * Would a window at these bounds be reachable?
 *
 * Geometry is saved against whatever display was attached at the time. Unplug
 * that monitor, or restart with a different arrangement, and the window is
 * restored somewhere the user cannot see or drag it back from — it is simply
 * gone. A window is treated as reachable when a meaningful part of its title
 * bar overlaps some monitor, which is what makes it grabbable.
 *
 * Fails open: if the monitor list is unavailable the saved bounds are honoured,
 * because discarding the user's layout on a transient API failure is worse than
 * the rare off-screen restore this guards against.
 */
async function isOnScreen(bounds: PanelBounds): Promise<boolean> {
  const monitors = await availableMonitors().catch(() => []);
  if (!monitors.length) return true;
  const GRAB_MARGIN = 80;
  return monitors.some((monitor) => {
    const scale = monitor.scaleFactor || 1;
    const left = monitor.position.x / scale;
    const top = monitor.position.y / scale;
    const right = left + monitor.size.width / scale;
    const bottom = top + monitor.size.height / scale;
    const overlapsHorizontally =
      bounds.x + GRAB_MARGIN > left && bounds.x + bounds.width - GRAB_MARGIN < right + bounds.width;
    const titleBarVisible = bounds.y + GRAB_MARGIN > top && bounds.y < bottom - GRAB_MARGIN;
    return overlapsHorizontally && titleBarVisible;
  });
}

async function writeBounds(panelId: PanelId, bounds: PanelBounds, sessionId?: string): Promise<void> {
  const ownerSessionId = sessionId?.trim();
  if (!ownerSessionId) return;
  const store = await getPanelStore();
  if (store) {
    await store.set(boundsKey(panelId, ownerSessionId), bounds);
    await store.set(`${panelId}.${sessionKey(ownerSessionId)}.updatedAt`, new Date().toISOString());
    await store.save();
  }
  useSessionUiStore.getState().setPanelBoundsForSession(ownerSessionId, panelId, bounds, Boolean(store));
  await persistPanelSessionState(ownerSessionId);
}

async function captureAndPersistBounds(panelId: PanelId, win: WebviewWindow, sessionId?: string): Promise<PanelBounds> {
  const position = await win.outerPosition();
  const size = await win.outerSize();
  const bounds = {
    x: position.x,
    y: position.y,
    width: size.width,
    height: size.height };
  await writeBounds(panelId, bounds, sessionId);
  return bounds;
}

function panelWindowSuffix(sessionId?: string): string {
  const normalized = sessionId?.trim();
  if (!normalized) return "";
  return `-${normalized.replace(/[^A-Za-z0-9_-]/g, "_").slice(0, 72)}`;
}

export function panelLabel(panelId: PanelId, sessionId?: string): string {
  return `${PANEL_CONFIG[panelId].label}${panelWindowSuffix(sessionId)}`;
}

function buildPanelUrl(panelId: PanelId, sessionId?: string): string {
  const url = new URL(window.location.href);
  url.searchParams.set("panel", PANEL_CONFIG[panelId].route);
  if (sessionId) url.searchParams.set("sessionId", sessionId);
  else url.searchParams.delete("sessionId");
  return url.toString();
}

async function waitForWindowCreated(win: WebviewWindow): Promise<void> {
  await new Promise<void>((resolve, reject) => {
    void win.once("tauri://created", () => resolve());
    void win.once<string>("tauri://error", (event) => reject(new Error(event.payload)));
  });
}

async function registerBoundsListeners(panelId: PanelId, sessionId: string | undefined, win: WebviewWindow): Promise<void> {
  const listenerKey = `${panelId}:${sessionKey(sessionId)}`;
  if (registeredBoundsListeners.has(listenerKey)) return;
  registeredBoundsListeners.add(listenerKey);
  void win.once("tauri://destroyed", () => registeredBoundsListeners.delete(listenerKey));
  const persist = () => {
    void captureAndPersistBounds(panelId, win, sessionId);
  };
  await win.onMoved(persist);
  await win.onResized(persist);
}

function panelStateForSession(sessionId: string, panelId: PanelId) {
  const state = useSessionUiStore.getState();
  if (state.activeSessionId === sessionId) return state.panels[panelId];
  return state.sessionStates[sessionId]?.panels[panelId];
}

/**
 * Panels the workspace split layout can host as a real surface.
 *
 * There were two layout systems fighting over the same screen. The workspace
 * store owns a split tree with tabs, dividers and drop zones; this controller
 * owns free-floating asides positioned by an inline `left` over the whole of
 * `<main>`. A "docked" artifacts panel therefore rendered at
 * `absolute; left: 270px; top: 60px; z-20` -- straddling BOTH workspace panes,
 * covering the subagent surface behind it, and covered in turn by the
 * workspace popover at z-30. Nothing was wrong with either system; they simply
 * did not know about each other.
 *
 * A panel listed here opens as a workspace surface instead, so it becomes a
 * peer in the grid: tabbable, splittable, resizable by the dividers, and
 * unable to overlap anything. `App.tsx` already renders `kind: "artifacts"`,
 * so the surface side needed nothing new.
 *
 * Every panel is listed. Leaving the window is still available and unchanged —
 * `detachPanel` opens a real `WebviewWindow` and closes the surface — but the
 * in-window shape of a panel is now always a grid surface, never an aside
 * floating over the conversation.
 *
 * Code and Live Diff map directly to their real workspace surfaces. Detached
 * windows render those same surfaces; there is no legacy multipurpose viewport.
 */
const WORKSPACE_HOSTED_PANELS = {
  files: "files",
  diff: "diff",
  artifacts: "artifacts",
  browser: "browser",
  console: "console",
  agents: "agents",
  projectRoot: "projectRoot",
} as const satisfies Partial<Record<PanelId, WorkspaceSurfaceKind>>;

/** Whether the workspace split layout hosts this panel as a surface. */
export function isWorkspaceHostedPanel(panelId: PanelId): boolean {
  return panelId in WORKSPACE_HOSTED_PANELS;
}

/** The surface kind a panel opens as, or null if it only ever floats. */
export function workspaceHostedKind(panelId: PanelId): WorkspaceSurfaceKind | null {
  return (WORKSPACE_HOSTED_PANELS as Partial<Record<PanelId, WorkspaceSurfaceKind>>)[panelId] ?? null;
}

export async function openPanelDocked(panelId: PanelId, explicitSessionId: string): Promise<void> {
  const sessionId = explicitSessionId.trim() || null;
  if (!sessionId) return;
  const hostedKind = (WORKSPACE_HOSTED_PANELS as Partial<Record<PanelId, WorkspaceSurfaceKind>>)[
    panelId
  ];
  if (hostedKind) {
    // A detached copy would otherwise keep its own window open beside the
    // surface, showing the same panel twice.
    const detached = await WebviewWindow.getByLabel(panelLabel(panelId, sessionId)).catch(() => null);
    if (detached) await detached.close().catch(() => undefined);
    useSessionUiStore.getState().setPanelModeForSession(sessionId, panelId, "closed");
    openSessionWorkspaceSurface(sessionId, {
      id: hostedKind,
      kind: hostedKind,
      title: PANEL_CONFIG[panelId].chromeTitle,
    });
    await persistPanelSessionState(sessionId);
    return;
  }
  const existing = await WebviewWindow.getByLabel(panelLabel(panelId, sessionId)).catch(() => null);
  if (existing) {
    await captureAndPersistBounds(panelId, existing, sessionId).catch(() => undefined);
    await existing.close().catch(() => undefined);
  }
  useSessionUiStore.getState().setPanelModeForSession(sessionId, panelId, "docked");
  await persistPanelSessionState(sessionId);
}

/**
 * Return a detached workspace panel to the workstation that is on screen now.
 *
 * `parentSessionId` identifies the Main agent/session this panel belongs to.
 * That relationship survives pop-out and controls what content the panel
 * renders, but it does not identify a target position or private workspace.
 * The application has one shared workstation layout that can host many Main
 * surfaces at once, so `Caveman 25 · Diff` can dock into the layout even when
 * Caveman 25 has moved, is tabbed elsewhere, or is not currently visible.
 *
 * The surface is inserted before the detached window is closed. If routing or
 * persistence fails, the user keeps the live detached panel instead of losing
 * it after a best-effort event.
 */
export async function dockDetachedPanelIntoCurrentWorkstation(
  panelId: PanelId,
  parentSessionId: string,
): Promise<void> {
  const parent = parentSessionId.trim();
  if (!parent) throw new Error("Detached panels require a parent session.");
  const hostedKind = workspaceHostedKind(panelId);
  if (!hostedKind) {
    await openPanelDocked(panelId, parent);
    return;
  }

  openSessionWorkspaceSurface(parent, {
    id: hostedKind,
    kind: hostedKind,
    title: PANEL_CONFIG[panelId].chromeTitle,
  });
  useSessionUiStore.getState().setPanelModeForSession(parent, panelId, "closed");
  await persistPanelSessionState(parent);

  const detached = await WebviewWindow.getByLabel(panelLabel(panelId, parent)).catch(() => null);
  if (detached) await detached.close().catch(() => undefined);
}

export async function closePanel(panelId: PanelId, explicitSessionId: string): Promise<void> {
  const sessionId = explicitSessionId.trim() || null;
  if (!sessionId) return;
  const existing = await WebviewWindow.getByLabel(panelLabel(panelId, sessionId)).catch(() => null);
  if (existing) {
    await captureAndPersistBounds(panelId, existing, sessionId).catch(() => undefined);
    await existing.close().catch(() => undefined);
  }
  useSessionUiStore.getState().setPanelModeForSession(sessionId, panelId, "closed");
  await persistPanelSessionState(sessionId);
}

export async function detachPanel(panelId: PanelId, explicitSessionId: string): Promise<boolean> {
  const sessionId = explicitSessionId.trim() || null;
  if (!sessionId) return false;
  const hostedKind = workspaceHostedKind(panelId);
  if (hostedKind) {
    // The window replaces the tile. Leaving the surface behind would show the
    // same panel twice, once in the grid and once in its own window.
    closeSessionWorkspaceSurface(sessionId, hostedKind);
  } else if (panelStateForSession(sessionId, panelId)?.mode !== "docked") {
    await openPanelDocked(panelId, sessionId);
  }

  const config = PANEL_CONFIG[panelId];
  const label = panelLabel(panelId, sessionId);
  const existing = await WebviewWindow.getByLabel(label).catch(() => null);
  if (existing) {
    await existing.setAlwaysOnTop(true);
    await existing.setFocus();
    const alwaysOnTop = await existing.isAlwaysOnTop();
    useSessionUiStore.getState().setPanelModeForSession(sessionId, panelId, "detached");
    useSessionUiStore.getState().setPanelAlwaysOnTopForSession(sessionId, panelId, alwaysOnTop);
    await persistPanelSessionState(sessionId);
    return alwaysOnTop;
  }

  const bounds = await readBounds(panelId, sessionId);
  const win = new WebviewWindow(label, {
    url: buildPanelUrl(panelId, sessionId),
    title: config.title,
    x: bounds.x,
    y: bounds.y,
    width: bounds.width,
    height: bounds.height,
    minWidth: config.minWidth,
    minHeight: config.minHeight,
    alwaysOnTop: true,
    decorations: true,
    focus: true,
    resizable: true,
    visible: true });

  await waitForWindowCreated(win);
  await win.setAlwaysOnTop(true);
  await registerBoundsListeners(panelId, sessionId, win);
  const persistedBounds = await captureAndPersistBounds(panelId, win, sessionId);
  const alwaysOnTop = await win.isAlwaysOnTop();

  useSessionUiStore.getState().setPanelBoundsForSession(sessionId, panelId, persistedBounds, true);
  useSessionUiStore.getState().setPanelModeForSession(sessionId, panelId, "detached");
  useSessionUiStore.getState().setPanelAlwaysOnTopForSession(sessionId, panelId, alwaysOnTop);
  await persistPanelSessionState(sessionId);
  return alwaysOnTop;
}

export async function requestDockFromDetached(panelId: PanelId, sessionId: string): Promise<void> {
  const parentSessionId = sessionId.trim();
  if (!parentSessionId) throw new Error("Detached panels require a parent session.");
  try {
    await emit(PANEL_DOCK_REQUESTED_EVENT, { panelId, parentSessionId });
  } catch (error) {
    console.warn("[panel] dock request emit failed", { panelId, error });
    throw error;
  }
  // The main window closes us only after it has inserted the panel into the
  // current workstation layout. Closing here made Dock destructive on any
  // routing failure: the detached panel vanished even though nothing docked.
}

export async function listenForPanelDockRequests(handler: (panelId: PanelId, sessionId: string) => void): Promise<UnlistenFn> {
  return listen<{ panelId: PanelId; parentSessionId?: string | null }>(PANEL_DOCK_REQUESTED_EVENT, (event) => {
    const parentSessionId = event.payload.parentSessionId?.trim();
    if (PANEL_IDS.includes(event.payload.panelId) && parentSessionId) handler(event.payload.panelId, parentSessionId);
  });
}

function workspaceDisclosureKey(sessionId: string): string {
  return `session.${sessionKey(sessionId)}.workspaceDisclosure`;
}

/** Workspace disclosure choices live beside the session's panel state. */
export async function persistWorkspaceDisclosure(sessionId: string): Promise<void> {
  const ownerSessionId = sessionId.trim();
  if (!ownerSessionId) return;
  const store = await getPanelStore();
  if (!store) return;
  await store.set(workspaceDisclosureKey(ownerSessionId), workspaceDisclosureFor(useWorkspaceDisclosureStore.getState(), ownerSessionId));
  await store.save();
}

/** Restore one session's Workspace disclosure choices after a reload. */
export async function loadWorkspaceDisclosure(sessionId: string): Promise<void> {
  const ownerSessionId = sessionId.trim();
  if (!ownerSessionId) return;
  const store = await getPanelStore();
  if (!store) return;
  const disclosure = await store.get<WorkspaceDisclosure>(workspaceDisclosureKey(ownerSessionId));
  if (disclosure && typeof disclosure === "object" && disclosure.sections && typeof disclosure.sections === "object") {
    useWorkspaceDisclosureStore.getState().hydrate(ownerSessionId, disclosure);
  }
}

export async function loadAllPanelBounds(sessionId: string): Promise<void> {
  const ownerSessionId = sessionId.trim();
  if (!ownerSessionId) return;
  const store = await getPanelStore();
  if (!store) return;
  await loadWorkspaceDisclosure(ownerSessionId);
  const saved = await store.get<PersistedSessionPanelState>(panelStateKey(ownerSessionId));
  if (saved && saved.panels && Array.isArray(saved.dockOrder)) {
    useSessionUiStore.getState().hydratePanelStateForSession(ownerSessionId, {
      panels: saved.panels,
      dockOrder: saved.dockOrder,
      planDagOpen: saved.planDagOpen === true,
    });
  }
  for (const panelId of PANEL_IDS) {
    const bounds = await store.get<PanelBounds>(boundsKey(panelId, ownerSessionId));
    if (bounds) {
      useSessionUiStore.getState().setPanelBoundsForSession(ownerSessionId, panelId, bounds, true);
    }
  }
}

/** Restore only windows the user explicitly left detached for this session. */
export async function restoreDetachedPanels(sessionId: string): Promise<void> {
  const ownerSessionId = sessionId.trim();
  if (!ownerSessionId) return;
  await loadAllPanelBounds(ownerSessionId);
  const state = useSessionUiStore.getState();
  const panels = state.activeSessionId === ownerSessionId
    ? state.panels
    : state.sessionStates[ownerSessionId]?.panels;
  if (!panels) return;
  for (const panelId of PANEL_IDS) {
    if (panels[panelId].mode !== "detached") continue;
    const existing = await WebviewWindow.getByLabel(panelLabel(panelId, ownerSessionId)).catch(() => null);
    if (existing) continue;
    await openPanelDocked(panelId, ownerSessionId);
    await detachPanel(panelId, ownerSessionId).catch(() => undefined);
  }
}

/**
 * Close every window a session owns, without disturbing its persisted state.
 *
 * Used when the session itself is going away. `closePanel` is the wrong tool
 * there: it also rewrites the persisted mode to "closed", which is meaningful
 * for a session that will be opened again and meaningless for one being
 * deleted. Other sessions' windows share the panel type but not the label, so
 * they are untouched.
 */
export async function closeSessionWindows(sessionId: string): Promise<void> {
  const ownerSessionId = sessionId.trim();
  if (!ownerSessionId) return;
  for (const panelId of PANEL_IDS) {
    const existing = await WebviewWindow.getByLabel(panelLabel(panelId, ownerSessionId)).catch(
      () => null,
    );
    if (existing) await existing.close().catch(() => undefined);
  }
}
