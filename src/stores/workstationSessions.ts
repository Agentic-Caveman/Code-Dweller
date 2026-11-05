import { createChatHistoryStore, openSessionStore } from "./chatHistoryStore";
import { useSurfaceFocusStore } from "./surfaceFocusStore";
import {
  MAIN_WORKSPACE_SURFACE,
  WORKSTATION_LAYOUT_ID,
  closeWorkspaceSurface,
  createWorkspaceTabGroup,
  defaultWorkspaceLayout,
  openWorkspaceSurface,
  sessionSurfaceRoutingId,
  useWorkspaceLayoutStore,
  workstationPanelRoutingId,
  workspaceGroups,
  workspaceSurfaces,
  type WorkspaceSurface,
} from "./workspaceLayoutStore";

let initializing: Promise<void> | undefined;

/** Restore presentation and hydrate its existing sessions; never create sessions. */
export function initializeWorkstation(): Promise<void> {
  if (initializing) return initializing;
  initializing = (async () => {
    const layout = useWorkspaceLayoutStore.getState().restoreWorkstation();
    const owners = new Set(workspaceSurfaces(layout).flatMap((surface) => surface.ownerSessionId ? [surface.ownerSessionId] : []));
    for (const owner of owners) {
      try { await openSessionStore(owner); }
      catch { useWorkspaceLayoutStore.getState().forgetSession(owner); }
    }
    for (const surface of workspaceSurfaces(currentLayout())) {
      if (surface.kind === "subagent" && surface.resourceId) {
        try { await openSessionStore(surface.resourceId); }
        catch { closeWorkstationView(surface); }
      }
    }
    for (const surface of workspaceSurfaces(layout)) {
      if (surface.kind !== "main" || !workspaceSurfaces(currentLayout()).some((tab) => tab.id === surface.id)) continue;
      const routingId = sessionSurfaceRoutingId(surface.id);
      const sessionId = surface.resourceId ?? useSurfaceFocusStore.getState().sessionBySurface[routingId] ?? null;
      try {
        if (sessionId) await openSessionStore(sessionId);
        useSurfaceFocusStore.getState().setSurfaceSession(routingId, sessionId);
      } catch {
        closeWorkstationView(surface);
      }
    }
    const restored = currentLayout();
    const visible = workspaceGroups(restored)
      .map((group) => group.tabs.find((surface) => surface.id === group.activeId) ?? group.tabs[0])
      .find((surface): surface is WorkspaceSurface => Boolean(surface));
    if (visible) focusWorkstationView(visible);
  })();
  return initializing;
}

function currentLayout() {
  return useWorkspaceLayoutStore.getState().layoutsBySession[WORKSTATION_LAYOUT_ID] ?? defaultWorkspaceLayout();
}

function replaceWorkstationWithSession(sessionId: string, title: string): void {
  const routing = useSurfaceFocusStore.getState();
  for (const surface of workspaceSurfaces(currentLayout())) {
    const routingId = surface.kind === "main" ? sessionSurfaceRoutingId(surface.id)
      : surface.kind === "subagent" ? `run:${surface.resourceId}`
      : surface.ownerSessionId ? workstationPanelRoutingId(surface.id)
      : null;
    if (routingId && routingId in routing.sessionBySurface) routing.releaseSurface(routingId);
  }

  const surface: WorkspaceSurface = {
    ...MAIN_WORKSPACE_SURFACE,
    resourceId: sessionId,
    title: title || "New session",
  };
  useWorkspaceLayoutStore
    .getState()
    .replaceLayout(WORKSTATION_LAYOUT_ID, createWorkspaceTabGroup([surface]));
  routing.setSurfaceSession(sessionSurfaceRoutingId(surface.id), sessionId);
  focusWorkstationView(surface);
}

export function focusWorkstationView(surface: WorkspaceSurface): void {
  useWorkspaceLayoutStore.getState().activateSurface(WORKSTATION_LAYOUT_ID, surface.id);
  const routing = useSurfaceFocusStore.getState();
  const routingId = surface.kind === "main" ? sessionSurfaceRoutingId(surface.id)
    : surface.kind === "subagent" ? `run:${surface.resourceId}`
    : surface.ownerSessionId ? workstationPanelRoutingId(surface.id)
    : null;
  if (routingId && surface.kind === "subagent" && surface.resourceId
    && routing.sessionBySurface[routingId] !== surface.resourceId) {
    routing.setSurfaceSession(routingId, surface.resourceId);
  }
  if (routingId && surface.kind !== "main" && surface.kind !== "subagent" && surface.ownerSessionId
    && routing.sessionBySurface[routingId] !== surface.ownerSessionId) {
    routing.setSurfaceSession(routingId, surface.ownerSessionId);
  }
  if (routingId) routing.focusSurface(routingId);
}

/** Close only the presentation slot. Its session, live work and saved data survive. */
export function closeWorkstationView(surface: WorkspaceSurface): void {
  const before = currentLayout();
  const group = workspaceGroups(before).find((candidate) => candidate.tabs.some((tab) => tab.id === surface.id));
  const routing = useSurfaceFocusStore.getState();
  const routingId = surface.kind === "main" ? sessionSurfaceRoutingId(surface.id)
    : surface.kind === "subagent" ? `run:${surface.resourceId}`
    : surface.ownerSessionId ? workstationPanelRoutingId(surface.id)
    : null;
  const wasFocused = Boolean(routingId && routing.focusedSurfaceId === routingId);
  let layout = closeWorkspaceSurface(before, surface.id);
  if (!workspaceSurfaces(layout).some((tab) => tab.kind === "main")) {
    layout = openWorkspaceSurface(layout, MAIN_WORKSPACE_SURFACE);
  }
  useWorkspaceLayoutStore.getState().replaceLayout(WORKSTATION_LAYOUT_ID, layout);
  if (routingId && routingId in routing.sessionBySurface) routing.releaseSurface(routingId);
  const remaining = workspaceSurfaces(layout);
  const blank = remaining.find((tab) => tab.kind === "main" && !tab.resourceId);
  if (blank) routing.setSurfaceSession(sessionSurfaceRoutingId(blank.id), null);
  const survivingGroup = workspaceGroups(layout).find((candidate) => candidate.id === group?.id);
  const next = survivingGroup?.tabs.find((tab) => tab.id === survivingGroup.activeId)
    ?? remaining.find((tab) => tab.kind === "main");
  if (next && wasFocused) focusWorkstationView(next);
}

/** Shared lifecycle for newly created sessions and the library's existing sessions. */
export async function openSessionInWorkstation(sessionId: string): Promise<void> {
  await initializeWorkstation();
  const store = await openSessionStore(sessionId);
  // Re-read after hydration so simultaneous opens cannot create duplicate views.
  const routing = useSurfaceFocusStore.getState();
  const existing = workspaceSurfaces(currentLayout()).find((surface) => surface.kind === "main"
    && (surface.resourceId === sessionId || routing.sessionBySurface[sessionSurfaceRoutingId(surface.id)] === sessionId));
  if (existing) {
    focusWorkstationView(existing);
    return;
  }
  const surface: WorkspaceSurface = {
    id: `session:${sessionId}`,
    kind: "main",
    resourceId: sessionId,
    title: store.getState().sessionTitle || "New session",
  };
  useWorkspaceLayoutStore.getState().openSurface(WORKSTATION_LAYOUT_ID, surface);
  routing.setSurfaceSession(surface.id, sessionId);
  focusWorkstationView(surface);
}

export async function createSessionInWorkstation(workspaceRoot?: string | null): Promise<void> {
  await initializeWorkstation();
  const store = createChatHistoryStore();
  await store.getState().createNewSession(workspaceRoot ?? undefined);
  const sessionId = store.getState().sessionId;
  if (!sessionId) throw new Error("The new session could not be created.");
  await openSessionInWorkstation(sessionId);
}

/**
 * Start a brand-new chat as a brand-new workspace.
 *
 * Unlike createSessionInWorkstation(), this is intentionally destructive only
 * to presentation: every currently open workspace panel is dismissed and the
 * new session becomes the sole chat surface. Saved sessions and their data are
 * untouched and remain available from the session catalog.
 */
export async function createSessionInCleanWorkstation(workspaceRoot?: string | null): Promise<void> {
  await initializeWorkstation();
  const store = createChatHistoryStore();
  await store.getState().createNewSession(workspaceRoot ?? undefined);
  const sessionId = store.getState().sessionId;
  if (!sessionId) throw new Error("The new session could not be created.");
  replaceWorkstationWithSession(sessionId, store.getState().sessionTitle);
}

/** Open a saved session as a clean workspace, preserving every saved session and its data. */
export async function openSessionInCleanWorkstation(sessionId: string): Promise<void> {
  await initializeWorkstation();
  const store = await openSessionStore(sessionId);
  replaceWorkstationWithSession(sessionId, store.getState().sessionTitle);
}
