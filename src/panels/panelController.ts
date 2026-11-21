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
import { codeModeStoreForSessionId } from "../stores/codeModeStore";
import { browserPaneSetTransferTarget } from "../ipc/browserPane";
import { fitPanelBoundsToWorkArea, physicalBoundsToLogical } from "./panelBounds";

export const PANEL_DOCK_REQUESTED_EVENT = "panel-dock-requested";
const PANEL_DOCK_RESULT_EVENT = "panel-dock-result";
const BROWSER_HOST_READY_EVENT = "browser-panel-host-ready";
const BROWSER_HOST_FAILED_EVENT = "browser-panel-host-failed";
const BROWSER_RETRY_OPEN_EVENT = "browser-panel-retry-open";

let storePromise: Promise<Store | null> | null = null;
let runtimePathsPromise: Promise<PanelRuntimePaths> | null = null;
const registeredBoundsListeners = new Set<string>();
const panelStatePersistQueues = new Map<string, Promise<void>>();
const restorationAttemptedSessions = new Set<string>();

/** The new window must own the native browser before its previous host leaves. */
async function waitForBrowserHost(paneId: string, windowLabel: string) {
  let resolveReady!: () => void;
  let rejectReady!: (reason: Error) => void;
  const ready = new Promise<void>((resolve, reject) => {
    resolveReady = resolve;
    rejectReady = reject;
  });
  let done = false;
  let timeout: ReturnType<typeof setTimeout> | null = null;
  let unlistenFailure: UnlistenFn | null = null;
  const unlistenReady = await listen<{ paneId: string; windowLabel: string }>(
    BROWSER_HOST_READY_EVENT, ({ payload }) => {
      if (done || payload?.paneId !== paneId || payload.windowLabel !== windowLabel) return;
      done = true;
      if (timeout) clearTimeout(timeout);
      unlistenReady();
      unlistenFailure?.();
      resolveReady();
    },
  );
  unlistenFailure = await listen<{ paneId: string; windowLabel: string; error: string }>(
    BROWSER_HOST_FAILED_EVENT, ({ payload }) => {
      if (done || payload?.paneId !== paneId || payload.windowLabel !== windowLabel) return;
      done = true;
      if (timeout) clearTimeout(timeout);
      unlistenReady();
      unlistenFailure?.();
      rejectReady(new Error(`Browser could not transfer: ${payload.error}`));
    },
  );
  timeout = setTimeout(() => {
    if (done) return;
    done = true;
    unlistenReady();
    unlistenFailure?.();
    rejectReady(new Error(`Browser did not become ready in ${windowLabel}; its previous host was preserved.`));
  }, 15_000);
  return {
    ready,
    cancel() {
      if (done) return;
      done = true;
      if (timeout) clearTimeout(timeout);
      unlistenReady();
      unlistenFailure?.();
    },
  };
}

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

const PANEL_BOUNDS_UNITS = "logical-v1";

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
  const monitors = await availableMonitors().catch(() => []);
  const config = PANEL_CONFIG[panelId];
  if (!monitors.length) {
    // Legacy values are physical pixels; without a display scale, they
    // cannot be interpreted safely as window-constructor logical pixels.
    const units = await store?.get<string>(`${boundsKey(panelId, sessionId)}.units`);
    return stored && units === PANEL_BOUNDS_UNITS ? stored : config.defaultBounds;
  }
  const units = await store?.get<string>(`${boundsKey(panelId, sessionId)}.units`);
  const legacy = Boolean(stored && units !== PANEL_BOUNDS_UNITS);
  const matching = monitors.find((monitor) => {
    const scale = monitor.scaleFactor || 1;
    const x = !stored ? undefined : legacy ? stored.x : stored.x * scale;
    const y = !stored ? undefined : legacy ? stored.y : stored.y * scale;
    return x != null && y != null &&
      x >= monitor.position.x && x < monitor.position.x + monitor.size.width &&
      y >= monitor.position.y && y < monitor.position.y + monitor.size.height;
  });
  // A disconnected display or invalid old coordinates must not resurrect an
  // invisible or oversized window. In that case use the ordinary default.
  const monitor = matching ?? monitors[0];
  const requested = !stored || !matching ? config.defaultBounds
    : legacy ? physicalBoundsToLogical(stored, monitor.scaleFactor) : stored;
  const workArea = monitor.workArea;
  const workAreaLogical = physicalBoundsToLogical({
    x: workArea.position.x,
    y: workArea.position.y,
    width: workArea.size.width,
    height: workArea.size.height,
  }, monitor.scaleFactor);
  const fitted = fitPanelBoundsToWorkArea(requested, workAreaLogical, {
    width: config.minWidth,
    height: config.minHeight,
  });
  if (stored && (legacy || !sameBounds(stored, fitted))) {
    await writeBounds(panelId, fitted, sessionId);
  }
  return fitted;
}

function sameBounds(a: PanelBounds, b: PanelBounds): boolean {
  return a.x === b.x && a.y === b.y && a.width === b.width && a.height === b.height;
}

async function writeBounds(panelId: PanelId, bounds: PanelBounds, sessionId?: string): Promise<void> {
  const ownerSessionId = sessionId?.trim();
  if (!ownerSessionId) return;
  const store = await getPanelStore();
  if (store) {
    await store.set(boundsKey(panelId, ownerSessionId), bounds);
    await store.set(`${boundsKey(panelId, ownerSessionId)}.units`, PANEL_BOUNDS_UNITS);
    await store.set(`${panelId}.${sessionKey(ownerSessionId)}.updatedAt`, new Date().toISOString());
    await store.save();
  }
  useSessionUiStore.getState().setPanelBoundsForSession(ownerSessionId, panelId, bounds, Boolean(store));
  await persistPanelSessionState(ownerSessionId);
}

async function captureAndPersistBounds(panelId: PanelId, win: WebviewWindow, sessionId?: string): Promise<PanelBounds> {
  const [position, size, scaleFactor] = await Promise.all([
    win.outerPosition(), win.outerSize(), win.scaleFactor(),
  ]);
  const logicalPosition = position.toLogical(scaleFactor);
  const logicalSize = size.toLogical(scaleFactor);
  const bounds = {
    x: logicalPosition.x,
    y: logicalPosition.y,
    width: logicalSize.width,
    height: logicalSize.height };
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
  // Each Tauri window has a separate JS heap; the detached Files view needs
  // the exact selected file that the parent was displaying at pop-out time.
  if (panelId === "files" && sessionId) {
    const filePath = codeModeStoreForSessionId(sessionId).getState().activeFilePath;
    if (filePath) url.searchParams.set("filePath", filePath);
    else url.searchParams.delete("filePath");
  } else {
    url.searchParams.delete("filePath");
  }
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
  void win.once("tauri://destroyed", () => {
    registeredBoundsListeners.delete(listenerKey);
    const owner = sessionId?.trim();
    if (!owner) return;
    if (panelStateForSession(owner, panelId)?.mode !== "detached") return;
    // Native title-bar X closes a real Tauri window, bypassing closePanel().
    // Persist its absence so switching/creating sessions cannot revive it.
    useSessionUiStore.getState().setPanelModeForSession(owner, panelId, "closed");
    void persistPanelSessionState(owner).catch((error) => {
      console.error("[panel] could not persist native window close", { panelId, owner, error });
    });
  });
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

  const detached = await WebviewWindow.getByLabel(panelLabel(panelId, parent)).catch(() => null);
  if (panelId === "browser" && detached) {
    const waiter = await waitForBrowserHost(parent, "main");
    let transferred = false;
    try {
      // Freeze native ownership before creating the replacement React surface.
      // Without this, an old main-window browserPaneOpen can reclaim the pane
      // while the detached window is handling its own close/visibility effects.
      await browserPaneSetTransferTarget(parent, "main");
      // Hide the outgoing browser before mounting the new one. There must
      // never be two visible copies while WebView2 rehosts the native tabs.
      await detached.hide();
      openSessionWorkspaceSurface(parent, {
        id: hostedKind,
        kind: hostedKind,
        title: PANEL_CONFIG[panelId].chromeTitle,
      });
      // If a stale Browser tile survived an earlier failed detach it may
      // already be mounted and won't run its mount-only open effect again.
      // Force an ownership refresh in that existing surface. A newly mounted
      // surface also opens itself normally, so either case can acknowledge.
      await emit(BROWSER_RETRY_OPEN_EVENT, { paneId: parent, windowLabel: "main" });
      await waiter.ready;
      transferred = true;
      useSessionUiStore.getState().setPanelModeForSession(parent, panelId, "closed");
      await persistPanelSessionState(parent);
      await detached.close();
    } catch (error) {
      waiter.cancel();
      if (!transferred) {
        closeSessionWorkspaceSurface(parent, "browser");
        await browserPaneSetTransferTarget(parent, panelLabel("browser", parent)).catch(() => undefined);
        await detached.show().catch(() => undefined);
        await emit(BROWSER_RETRY_OPEN_EVENT, { paneId: parent, windowLabel: panelLabel("browser", parent) }).catch(console.error);
      } else {
        // Ownership has already moved; never resurrect the old window just
        // because persisting or closing its shell encountered an error.
        await detached.close().catch(() => undefined);
      }
      throw error;
    }
    return;
  }
  openSessionWorkspaceSurface(parent, {
    id: hostedKind,
    kind: hostedKind,
    title: PANEL_CONFIG[panelId].chromeTitle,
  });
  useSessionUiStore.getState().setPanelModeForSession(parent, panelId, "closed");
  await persistPanelSessionState(parent);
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
  if (hostedKind && panelId !== "browser") {
    // The window replaces the tile. Leaving the surface behind would show the
    // same panel twice, once in the grid and once in its own window.
    closeSessionWorkspaceSurface(sessionId, hostedKind);
  } else if (panelId !== "browser" && panelStateForSession(sessionId, panelId)?.mode !== "docked") {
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
  const browserWaiter = panelId === "browser" ? await waitForBrowserHost(sessionId, label) : null;
  if (browserWaiter) {
    try {
      await browserPaneSetTransferTarget(sessionId, label);
    } catch (error) {
      browserWaiter.cancel();
      throw error;
    }
  }
  const win = new WebviewWindow(label, {
    url: buildPanelUrl(panelId, sessionId),
    title: config.title,
    x: bounds.x,
    y: bounds.y,
    width: bounds.width,
    height: bounds.height,
    preventOverflow: true,
    minWidth: config.minWidth,
    minHeight: config.minHeight,
    alwaysOnTop: true,
    decorations: true,
    focus: true,
    resizable: true,
    // Tauri/WebView2 does not reliably mount the detached React pane while
    // its native window is hidden. Waiting for its ready event with
    // visible:false deadlocks Detach; show it so it can initialize/rehost.
    visible: true });

  try {
    await waitForWindowCreated(win);
    if (browserWaiter) {
      await browserWaiter.ready;
      closeSessionWorkspaceSurface(sessionId, "browser");
    }
    await win.setAlwaysOnTop(true);
    await registerBoundsListeners(panelId, sessionId, win);
    const persistedBounds = await captureAndPersistBounds(panelId, win, sessionId);
    const alwaysOnTop = await win.isAlwaysOnTop();

    useSessionUiStore.getState().setPanelBoundsForSession(sessionId, panelId, persistedBounds, true);
    useSessionUiStore.getState().setPanelModeForSession(sessionId, panelId, "detached");
    useSessionUiStore.getState().setPanelAlwaysOnTopForSession(sessionId, panelId, alwaysOnTop);
    await persistPanelSessionState(sessionId);
    return alwaysOnTop;
  } catch (error) {
    browserWaiter?.cancel();
    if (browserWaiter) {
      await browserPaneSetTransferTarget(sessionId, "main").catch(() => undefined);
      await emit(BROWSER_RETRY_OPEN_EVENT, { paneId: sessionId, windowLabel: "main" }).catch(console.error);
    }
    await win.close().catch(() => undefined);
    throw error;
  }
}

export async function requestDockFromDetached(panelId: PanelId, sessionId: string, filePath?: string | null): Promise<void> {
  const parentSessionId = sessionId.trim();
  if (!parentSessionId) throw new Error("Detached panels require a parent session.");
  const requestId = `dock-${Date.now()}-${Math.random().toString(36).slice(2)}`;
  let timeout: ReturnType<typeof setTimeout> | null = null;
  let unlisten: UnlistenFn | null = null;
  let finish!: (error?: string) => void;
  const result = new Promise<void>((resolve, reject) => {
    finish = (error) => error ? reject(new Error(error)) : resolve();
  });
  try {
    unlisten = await listen<{ requestId: string; error?: string }>(PANEL_DOCK_RESULT_EVENT, ({ payload }) => {
      if (payload.requestId !== requestId) return;
      finish(payload.error);
    });
    timeout = setTimeout(() => finish("Dock did not complete; the detached Browser remains available."), 20_000);
    await emit(PANEL_DOCK_REQUESTED_EVENT, {
      panelId, parentSessionId, requestId,
      filePath: panelId === "files" ? filePath ?? null : null,
    });
    await result;
  } catch (error) {
    console.warn("[panel] dock request emit failed", { panelId, error });
    throw error;
  } finally {
    if (timeout) clearTimeout(timeout);
    unlisten?.();
  }
  // The main window closes us only after it has inserted the panel into the
  // current workstation layout. Closing here made Dock destructive on any
  // routing failure: the detached panel vanished even though nothing docked.
}

export async function listenForPanelDockRequests(handler: (panelId: PanelId, sessionId: string, filePath?: string | null) => Promise<void>): Promise<UnlistenFn> {
  return listen<{ panelId: PanelId; parentSessionId?: string | null; filePath?: string | null; requestId?: string }>(PANEL_DOCK_REQUESTED_EVENT, (event) => {
    const parentSessionId = event.payload.parentSessionId?.trim();
    if (!PANEL_IDS.includes(event.payload.panelId) || !parentSessionId) return;
    void handler(event.payload.panelId, parentSessionId, event.payload.filePath).then(
      () => { if (event.payload.requestId) void emit(PANEL_DOCK_RESULT_EVENT, { requestId: event.payload.requestId }).catch(console.error); },
      (error: unknown) => {
        console.error("[panel] dock failed", { parentSessionId, panelId: event.payload.panelId, error });
        if (event.payload.requestId) void emit(PANEL_DOCK_RESULT_EVENT, {
          requestId: event.payload.requestId,
          error: error instanceof Error ? error.message : String(error),
        }).catch(console.error);
      },
    );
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
  // Restoring on *every* chat focus change raced a native X and an old saved
  // snapshot, reopening closed windows one by one. Restore at most once per
  // session for this application process; subsequent detach/dock is explicit.
  if (restorationAttemptedSessions.has(ownerSessionId)) return;
  restorationAttemptedSessions.add(ownerSessionId);
  await (panelStatePersistQueues.get(ownerSessionId) ?? Promise.resolve()).catch(() => undefined);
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
    // A Dock or native X may have completed while the async restore loop was
    // querying an earlier window. The captured panel snapshot is then stale.
    if (panelStateForSession(ownerSessionId, panelId)?.mode !== "detached") continue;
    await detachPanel(panelId, ownerSessionId).catch(() => undefined);
  }
}

/**
 * Close every window a session owns when its workspace closes. Also persist
 * the closed state: retaining "detached" resurrected these windows later,
 * sometimes one at a time while navigating unrelated sessions.
 * Other sessions' windows share panel types but not their session IDs.
 */
export async function closeSessionWindows(sessionId: string): Promise<void> {
  const ownerSessionId = sessionId.trim();
  if (!ownerSessionId) return;
  for (const panelId of PANEL_IDS) {
    const existing = await WebviewWindow.getByLabel(panelLabel(panelId, ownerSessionId)).catch(
      () => null,
    );
    if (existing) await closePanel(panelId, ownerSessionId);
  }
}
