import { useCallback, useSyncExternalStore, type ReactNode } from "react";
import { ChatHistoryStoreProvider } from "./chatHistoryContext";
import { CodeModeStoreProvider } from "./codeModeContext";
import { codeModeStoreForSessionId } from "./codeModeStore";
import { findChatHistoryStore, subscribeToChatHistoryRegistry } from "./chatHistoryStore";
import {
  codeModeStoreRenderedBySurface,
  storeRenderedBySurface,
  subscribeToRenderedSurfaceStores,
  useSurfaceFocusStore,
} from "./surfaceFocusStore";
import { isWorkstationPanelRoutingId } from "./workspaceLayoutStore";

/**
 * Providers for UI a surface owns but does not render.
 *
 * The docked panels — Project Root, Viewport, Browser, Console and the chrome
 * around them — read chat and Code Mode through the surface hooks, but they are
 * drawn by an app-level overlay that sits outside every `ChatSurface`, so they
 * had no provider above them and threw on the first render. The overlay has to
 * be app-level: a panel stays on screen while the user is on Models or
 * Sessions, and it cannot be nested inside a subtree that unmounts.
 *
 * So the panels are re-attached to their owner instead of being moved. The
 * surface publishes the exact runtimes it renders; this bridge reads that
 * registration and re-provides them, which is why it can serve a surface that
 * is blank — a surface with no session still renders real runtimes, and the
 * session-id registries have nothing to say about it.
 *
 * Nothing here substitutes a store. When a surface has published nothing there
 * is no owner to hand down and the children do not render, rather than reading
 * a session they have no relationship to.
 */
export function SurfacePanelProviders({
  surfaceId,
  children,
}: {
  surfaceId: string | null;
  children: ReactNode;
}) {
  // A store hook is a stable identity, so each subscription is its own snapshot
  // and no cached tuple is needed. Both hooks run unconditionally: the stores
  // they return are used as provider values, never called as hooks here.
  const chatStore = useSyncExternalStore(
    subscribeToRenderedSurfaceStores,
    useCallback(() => (surfaceId ? storeRenderedBySurface(surfaceId) : null), [surfaceId]),
    useCallback(() => (surfaceId ? storeRenderedBySurface(surfaceId) : null), [surfaceId]),
  );
  const codeModeStore = useSyncExternalStore(
    subscribeToRenderedSurfaceStores,
    useCallback(() => (surfaceId ? codeModeStoreRenderedBySurface(surfaceId) : null), [surfaceId]),
    useCallback(() => (surfaceId ? codeModeStoreRenderedBySurface(surfaceId) : null), [surfaceId]),
  );

  if (!surfaceId || !chatStore || !codeModeStore) return null;

  return (
    <ChatHistoryStoreProvider store={chatStore}>
      <CodeModeStoreProvider store={codeModeStore}>{children}</CodeModeStoreProvider>
    </ChatHistoryStoreProvider>
  );
}

/**
 * The same bridge for panels that follow whichever surface is being looked at.
 *
 * The global dock is one set of panels shared by every surface, so focusing the
 * second pane must repoint the open panel at that pane's session — presentation
 * following focus, exactly as the panel modes and widths already do.
 */
export function FocusedSurfacePanelProviders({ children }: { children: ReactNode }) {
  const focusedSurfaceId = useSurfaceFocusStore((state) => state.focusedSurfaceId);
  const focusedPanelSessionId = useSurfaceFocusStore((state) =>
    state.focusedSurfaceId && isWorkstationPanelRoutingId(state.focusedSurfaceId)
      ? state.sessionBySurface[state.focusedSurfaceId] ?? null
      : null,
  );
  if (focusedPanelSessionId) {
    return <SessionPanelProviders sessionId={focusedPanelSessionId}>{children}</SessionPanelProviders>;
  }
  return <SurfacePanelProviders surfaceId={focusedSurfaceId}>{children}</SurfacePanelProviders>;
}

/** A workstation panel keeps its named owner even after that owner's chat tab closes. */
export function SessionPanelProviders({ sessionId, children }: { sessionId: string | null; children: ReactNode }) {
  const chatStore = useSyncExternalStore(
    subscribeToChatHistoryRegistry,
    useCallback(() => sessionId ? findChatHistoryStore(sessionId) : null, [sessionId]),
  );
  if (!sessionId || !chatStore) return null;
  return (
    <ChatHistoryStoreProvider store={chatStore}>
      <CodeModeStoreProvider store={codeModeStoreForSessionId(sessionId)}>{children}</CodeModeStoreProvider>
    </ChatHistoryStoreProvider>
  );
}
