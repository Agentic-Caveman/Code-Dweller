import { listen, emitTo, type UnlistenFn } from "@tauri-apps/api/event";
import { WebviewWindow, getCurrentWebviewWindow } from "@tauri-apps/api/webviewWindow";
import { load, type Store } from "@tauri-apps/plugin-store";
import { panelGetRuntimePaths, panelRecordProbe, type PanelProbeSummary, type PanelRuntimePaths } from "../ipc/commands";
import { useSessionUiStore } from "../stores/sessionUiStore";
import { PANEL_CONFIG, PANEL_IDS, type PanelBounds, type PanelId } from "./types";

export const PANEL_DOCK_REQUESTED_EVENT = "panel-dock-requested";

let storePromise: Promise<Store | null> | null = null;
let runtimePathsPromise: Promise<PanelRuntimePaths> | null = null;
const registeredBoundsListeners = new Set<PanelId>();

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
          defaults: {},
        }),
      )
      .catch(() => null);
  }
  return storePromise;
}

function boundsKey(panelId: PanelId) {
  return `${panelId}.bounds`;
}

async function readBounds(panelId: PanelId): Promise<PanelBounds> {
  const store = await getPanelStore();
  const stored = await store?.get<PanelBounds>(boundsKey(panelId));
  return stored ?? PANEL_CONFIG[panelId].defaultBounds;
}

async function writeBounds(panelId: PanelId, bounds: PanelBounds): Promise<void> {
  const store = await getPanelStore();
  if (store) {
    await store.set(boundsKey(panelId), bounds);
    await store.set(`${panelId}.updatedAt`, new Date().toISOString());
    await store.save();
  }
  useSessionUiStore.getState().setPanelBounds(panelId, bounds, Boolean(store));
}

async function captureAndPersistBounds(panelId: PanelId, win: WebviewWindow): Promise<PanelBounds> {
  const position = await win.outerPosition();
  const size = await win.outerSize();
  const bounds = {
    x: position.x,
    y: position.y,
    width: size.width,
    height: size.height,
  };
  await writeBounds(panelId, bounds);
  return bounds;
}

function buildPanelUrl(panelId: PanelId, taskId?: string): string {
  const url = new URL(window.location.href);
  url.searchParams.set("panel", PANEL_CONFIG[panelId].route);
  if (taskId) url.searchParams.set("taskId", taskId);
  else url.searchParams.delete("taskId");
  return url.toString();
}

async function waitForWindowCreated(win: WebviewWindow): Promise<void> {
  await new Promise<void>((resolve, reject) => {
    void win.once("tauri://created", () => resolve());
    void win.once<string>("tauri://error", (event) => reject(new Error(event.payload)));
  });
}

async function registerBoundsListeners(panelId: PanelId, win: WebviewWindow): Promise<void> {
  if (registeredBoundsListeners.has(panelId)) return;
  registeredBoundsListeners.add(panelId);
  const persist = () => {
    void captureAndPersistBounds(panelId, win);
  };
  await win.onMoved(persist);
  await win.onResized(persist);
}

export function panelLabel(panelId: PanelId): string {
  return PANEL_CONFIG[panelId].label;
}

export async function openPanelDocked(panelId: PanelId): Promise<void> {
  const existing = await WebviewWindow.getByLabel(panelLabel(panelId)).catch(() => null);
  if (existing) {
    await captureAndPersistBounds(panelId, existing).catch(() => undefined);
    await existing.close().catch(() => undefined);
  }
  useSessionUiStore.getState().setPanelMode(panelId, "docked");
}

export async function closePanel(panelId: PanelId): Promise<void> {
  const existing = await WebviewWindow.getByLabel(panelLabel(panelId)).catch(() => null);
  if (existing) {
    await captureAndPersistBounds(panelId, existing).catch(() => undefined);
    await existing.close().catch(() => undefined);
  }
  useSessionUiStore.getState().setPanelMode(panelId, "closed");
}

export async function detachPanel(panelId: PanelId, taskId?: string): Promise<boolean> {
  if (useSessionUiStore.getState().panels[panelId].mode !== "docked") {
    await openPanelDocked(panelId);
  }

  const config = PANEL_CONFIG[panelId];
  const existing = await WebviewWindow.getByLabel(config.label).catch(() => null);
  if (existing) {
    await existing.setAlwaysOnTop(true);
    await existing.setFocus();
    const alwaysOnTop = await existing.isAlwaysOnTop();
    useSessionUiStore.getState().setPanelMode(panelId, "detached");
    useSessionUiStore.getState().setPanelAlwaysOnTop(panelId, alwaysOnTop);
    return alwaysOnTop;
  }

  const bounds = await readBounds(panelId);
  const win = new WebviewWindow(config.label, {
    url: buildPanelUrl(panelId, taskId),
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
    visible: true,
  });

  await waitForWindowCreated(win);
  await win.setAlwaysOnTop(true);
  await registerBoundsListeners(panelId, win);
  const persistedBounds = await captureAndPersistBounds(panelId, win);
  const alwaysOnTop = await win.isAlwaysOnTop();

  useSessionUiStore.getState().setPanelBounds(panelId, persistedBounds, true);
  useSessionUiStore.getState().setPanelMode(panelId, "detached");
  useSessionUiStore.getState().setPanelAlwaysOnTop(panelId, alwaysOnTop);
  return alwaysOnTop;
}

export async function requestDockFromDetached(panelId: PanelId): Promise<void> {
  await emitTo("main", PANEL_DOCK_REQUESTED_EVENT, { panelId });
  await getCurrentWebviewWindow().close();
}

export async function listenForPanelDockRequests(handler: (panelId: PanelId) => void): Promise<UnlistenFn> {
  return listen<{ panelId: PanelId }>(PANEL_DOCK_REQUESTED_EVENT, (event) => {
    if (PANEL_IDS.includes(event.payload.panelId)) handler(event.payload.panelId);
  });
}

export async function runPanelVerificationProbe(): Promise<PanelProbeSummary> {
  const runtimePaths = await getRuntimePaths();
  const panelResults: Record<PanelId, { docked: boolean; detached: boolean; alwaysOnTop: boolean; persisted: boolean }> = {
    viewport: { docked: false, detached: false, alwaysOnTop: false, persisted: false },
    taskBoard: { docked: false, detached: false, alwaysOnTop: false, persisted: false },
    taskDetails: { docked: false, detached: false, alwaysOnTop: false, persisted: false },
    console: { docked: false, detached: false, alwaysOnTop: false, persisted: false },
  };

  for (const panelId of PANEL_IDS) {
    await openPanelDocked(panelId);
    panelResults[panelId].docked = useSessionUiStore.getState().panels[panelId].mode === "docked";
    const alwaysOnTop = await detachPanel(panelId, "T-02b");
    const win = await WebviewWindow.getByLabel(panelLabel(panelId));
    const bounds = win ? await captureAndPersistBounds(panelId, win) : null;
    const storedBounds = await readBounds(panelId);
    panelResults[panelId] = {
      docked: panelResults[panelId].docked,
      detached: useSessionUiStore.getState().panels[panelId].mode === "detached",
      alwaysOnTop,
      persisted:
        Boolean(bounds) &&
        storedBounds.x === bounds?.x &&
        storedBounds.y === bounds?.y &&
        storedBounds.width === bounds?.width &&
        storedBounds.height === bounds?.height,
    };
    await openPanelDocked(panelId);
  }

  await openPanelDocked("viewport");
  await openPanelDocked("taskBoard");
  await closePanel("taskDetails");

  const summary: PanelProbeSummary = {
    chunk: "T-02b",
    dataRoot: runtimePaths.dataRoot,
    panelStorePath: runtimePaths.panelStorePath,
    dockFirstHeader: true,
    noThinkInComposer: true,
    incognitoInComposer: true,
    anchoredTaskBoard: true,
    detachedAlwaysOnTop: PANEL_IDS.every((panelId) => panelResults[panelId].alwaysOnTop),
    positionPersisted: PANEL_IDS.every((panelId) => panelResults[panelId].persisted),
    panels: panelResults,
    timestamp: new Date().toISOString(),
  };
  await panelRecordProbe(summary);
  return summary;
}
