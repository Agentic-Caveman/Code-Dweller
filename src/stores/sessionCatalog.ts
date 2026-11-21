import { deleteAllSessions, deleteSession, listSessions } from "../ipc/sessions";
import type { SessionMetadata, DeleteSessionResult, DeleteAllSessionsResult } from "../ipc/sessions";
import {
  allChatHistoryStores,
  createChatHistoryStore,
  findChatHistoryStore,
  openSessionStore,
  subscribeToChatHistoryRegistry,
} from "./chatHistoryStore";
import { forgetAllSessions, forgetSessionEverywhere } from "./sessionTeardown";
import { useSyncExternalStore } from "react";
import { useSurfaceFocusStore } from "./surfaceFocusStore";
import { inferenceCancel, inferenceForgetSessionAccounting } from "../ipc/inference";
import { closeSessionWindows } from "../panels/panelController";
import { foregroundRequestForSession, useSessionRuntimeStore } from "./sessionRuntimeStore";
import { useSessionUiStore } from "./sessionUiStore";
import { WORKSTATION_LAYOUT_ID, isWorkstationPanelRoutingId, sessionSurfaceRoutingId, useWorkspaceLayoutStore, workspaceSurfaces } from "./workspaceLayoutStore";

// Keep the last completed catalog for immediate drawer remounts. The backend
// remains authoritative: every opening revalidates in the background, and
// explicit changes invalidate the snapshot.
let lastSessionCatalog: SessionMetadata[] | null = null;

export function cachedSessionCatalog(): SessionMetadata[] | null {
  return lastSessionCatalog;
}

let catalogRefreshToken = 0;
const catalogRefreshListeners = new Set<() => void>();

function bumpCatalogRefreshToken(): void {
  catalogRefreshToken += 1;
  for (const listener of catalogRefreshListeners) listener();
}

/**
 * App-level session management: the catalogue of all sessions, and the actions
 * that open one into the surface the user is looking at.
 *
 * These are deliberately NOT session-owned. Listing every session, deleting one
 * by id, and opening one are questions about the set of sessions rather than
 * about any single session's state, so they take no owner. The views that use
 * them — the sessions drawer, the dashboard, the sessions view — render outside
 * every surface and previously reached for the module-scope chat store to get
 * at them, which is what made "the current session" look like a real concept.
 *
 * Opening and creating do have a target, and it is a presentation choice: the
 * session opens into the surface on screen. Where there is no surface, these
 * report failure rather than substituting one.
 */
export function listSessionCatalog(): Promise<SessionMetadata[]> {
  return listSessions().then((sessions) => {
    lastSessionCatalog = sessions;
    return sessions;
  });
}

/** Ordinary session navigation can target ordinary chat surfaces only. Worker
 * surfaces have fixed run identities and cannot consume a routed replacement. */
export function sessionCatalogTargetSurfaceId(): string | null {
  const routing = useSurfaceFocusStore.getState();
  const focused = routing.focusedSurfaceId;
  if (focused && !focused.startsWith("run:") && !isWorkstationPanelRoutingId(focused) && focused in routing.sessionBySurface) {
    return focused;
  }
  return "surface-1" in routing.sessionBySurface ? "surface-1"
    : Object.keys(routing.sessionBySurface).find((id) => !id.startsWith("run:") && !isWorkstationPanelRoutingId(id)) ?? null;
}

/** Delegated-run surfaces have fixed worker identities. They cannot consume an
 * ordinary `/new` route without creating a session no visible surface owns. */
export function assertCanCreateOrdinarySessionFromSurface(kind: "subagent" | null): void {
  if (kind === "subagent") {
    throw new Error("/new is not available inside a delegated-run surface; close the worker view or use the main chat surface.");
  }
}

/** Re-read every surface's session list. A cross-session invalidation. */
export function invalidateSessionCatalog(): void {
  lastSessionCatalog = null;
  bumpCatalogRefreshToken();
}

/**
 * Open a session in the focused surface.
 *
 * Resolves the session's own persistent store and routes the surface to it. The
 * previously displayed session keeps its store, its messages and its live runs;
 * nothing is loaded into a store that belongs to another session.
 */
export async function openSessionInFocusedSurface(
  sessionId: string,
  options: { refreshFromDisk?: boolean } = {},
): Promise<boolean> {
  const workstation = useWorkspaceLayoutStore.getState().layoutsBySession[WORKSTATION_LAYOUT_ID];
  const mounted = workstation && workspaceSurfaces(workstation).find((surface) =>
    surface.kind === "main" && surface.resourceId === sessionId);
  const surfaceId = mounted ? sessionSurfaceRoutingId(mounted.id) : sessionCatalogTargetSurfaceId();
  if (!surfaceId) return false;
  // Pulse runs can finish while their persistent session store is mounted but
  // the user is in Cave Workshop. Its transcript was appended by the backend,
  // not by that already-hydrated frontend store. Reopen Pulse explicitly from
  // disk to pick up new turns and their durable tool-call recovery.
  const existing = findChatHistoryStore(sessionId);
  if (options.refreshFromDisk && existing?.getState().sessionId === sessionId) {
    await existing.getState().loadSessionById(sessionId);
  } else {
    await openSessionStore(sessionId);
  }
  const routing = useSurfaceFocusStore.getState();
  routing.setSurfaceSession(surfaceId, sessionId);
  routing.focusSurface(surfaceId);
  const layout = useWorkspaceLayoutStore.getState().layoutsBySession[WORKSTATION_LAYOUT_ID];
  const view = layout && workspaceSurfaces(layout).find((surface) =>
    surface.kind === "main" && sessionSurfaceRoutingId(surface.id) === surfaceId);
  if (view) useWorkspaceLayoutStore.getState().activateSurface(WORKSTATION_LAYOUT_ID, view.id);
  return true;
}

/**
 * Start a new session in the focused surface.
 *
 * The surface's current store creates it only when that store owns no session
 * yet — the blank case. Otherwise a fresh store is created for the new session,
 * so the session being replaced on screen keeps everything it had.
 */
export async function createSessionInFocusedSurface(workspaceRoot?: string | null): Promise<boolean> {
  const surfaceId = sessionCatalogTargetSurfaceId();
  if (!surfaceId) return false;
  const routedSessionId = useSurfaceFocusStore.getState().sessionBySurface[surfaceId] ?? null;
  const displayed = routedSessionId ? findChatHistoryStore(routedSessionId) : null;
  const store = displayed && !displayed.getState().sessionId ? displayed : createChatHistoryStore();
  await store.getState().createNewSession(workspaceRoot ?? undefined);
  const created = store.getState().sessionId;
  if (created) {
    const routing = useSurfaceFocusStore.getState();
    routing.setSurfaceSession(surfaceId, created);
    routing.focusSurface(surfaceId);
  }
  return true;
}

/**
 * Delete a session by id.
 *
 * Addressed by id, not by owner, but it has to run through a store because it
 * also tears down that session's runtime and detached windows. Any live store
 * performs it identically; where none exists there is nothing running to tear
 * down either, so the catalogue delete is reported as not performed.
 */
export async function deleteSessionFromCatalog(sessionId: string): Promise<DeleteSessionResult | null> {
  const normalized = sessionId.trim();
  if (!normalized) return null;
  const foregroundRequestId = foregroundRequestForSession(
    useSessionRuntimeStore.getState(),
    normalized,
  );
  if (foregroundRequestId) {
    await inferenceCancel(foregroundRequestId, normalized).catch(() => false);
  }
  await closeSessionWindows(normalized).catch(() => undefined);
  const result = await deleteSession(normalized);
  await inferenceForgetSessionAccounting(normalized);
  forgetSessionEverywhere(normalized);
  invalidateSessionCatalog();
  void useSessionUiStore.getState().triggerHint("session_deleted", "surface:session-delete");
  return result;
}

export async function deleteAllSessionsFromCatalog(): Promise<DeleteAllSessionsResult | null> {
  const sessions = await listSessions();
  for (const session of sessions) {
    const foregroundRequestId = foregroundRequestForSession(
      useSessionRuntimeStore.getState(),
      session.sessionId,
    );
    if (foregroundRequestId) {
      await inferenceCancel(foregroundRequestId, session.sessionId).catch(() => false);
    }
    await closeSessionWindows(session.sessionId).catch(() => undefined);
  }
  const result = await deleteAllSessions();
  await inferenceForgetSessionAccounting(null);
  forgetAllSessions();
  invalidateSessionCatalog();
  void useSessionUiStore.getState().triggerHint("session_deleted", "surface:session-delete-all");
  return result;
}

/**
 * A value that changes whenever the session catalogue is invalidated.
 *
 * Views outside a surface still need to re-list when a session is created,
 * deleted or restored. They subscribe to every live store rather than to one
 * chosen store, so no view depends on which session happens to be open.
 */
export function useSessionListRefreshToken(): number {
  return useSyncExternalStore(
    (onChange) => {
      let unsubscribes = allChatHistoryStores().map((store) => store.subscribe(onChange));
      catalogRefreshListeners.add(onChange);
      const unsubscribeRegistry = subscribeToChatHistoryRegistry(() => {
        unsubscribes.forEach((unsubscribe) => unsubscribe());
        unsubscribes = allChatHistoryStores().map((store) => store.subscribe(onChange));
        onChange();
      });
      return () => {
        catalogRefreshListeners.delete(onChange);
        unsubscribeRegistry();
        unsubscribes.forEach((unsubscribe) => unsubscribe());
      };
    },
    () => catalogRefreshToken
      + allChatHistoryStores().reduce((sum, store) => sum + store.getState().sessionListRefreshToken, 0),
  );
}
