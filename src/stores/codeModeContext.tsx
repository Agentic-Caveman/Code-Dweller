import { createContext, useContext, useEffect, type ReactNode } from "react";
import {
  adoptBlankCodeModeStore,
  codeModeStoreForSessionId,
  type CodeModeStoreHook,
} from "./codeModeStore";
import { blankCodeModeStoreForSurface, trackRenderedCodeModeStore } from "./surfaceFocusStore";

const CodeModeStoreContext = createContext<CodeModeStoreHook | null>(null);

export function CodeModeStoreProvider({
  store,
  children,
}: {
  store: CodeModeStoreHook;
  children: ReactNode;
}) {
  return <CodeModeStoreContext.Provider value={store}>{children}</CodeModeStoreContext.Provider>;
}

/**
 * The Code Mode runtime owned by the surface this component is rendered in.
 *
 * Throws outside a provider rather than falling back to a shared instance. A
 * silent fallback is what let Code Mode components read another session's
 * workspace, and it cannot be distinguished from correct wiring at runtime.
 */
export function useCodeModeStoreForSurface(): CodeModeStoreHook {
  const store = useContext(CodeModeStoreContext);
  if (!store) {
    throw new Error(
      "useCodeModeStoreForSurface must be used inside a CodeModeStoreProvider — " +
        "Code Mode state is owned by a session surface, not by the app.",
    );
  }
  return store;
}

/**
 * Create this surface's Code Mode runtime and keep it pointed at the session
 * the surface is showing.
 *
 * A surface with no session yet gets an unowned instance; once it adopts a
 * real session the instance registers under that id, which is what lets an
 * event for that session reach this surface and no other.
 *
 * The instance is also registered against `surfaceId`, so UI this surface owns
 * but does not render — the global docked panels — can be given the exact
 * runtime the surface is rendering rather than looking one up by session id,
 * which has no answer at all while the surface is still blank.
 */
export function useOwnedCodeModeStore(
  surfaceId: string,
  routedSessionId: string | null,
  storeSessionId: string | null = routedSessionId,
): CodeModeStoreHook {
  // Resolved from the session, not held by the surface. A surface re-pointed
  // from A to B renders B's Code Mode store; A's workspace, tree and applied
  // diffs stay in A's store rather than being discarded with the container.
  const blank = blankCodeModeStoreForSurface(surfaceId);
  useEffect(() => {
    // A blank ChatHistoryStore can mint its first real session internally on
    // send. During that one transition the route is still null but the same
    // store already owns the new session. Adopt only there; navigation to an
    // existing session arrives with a non-null route and never enters this path.
    if (routedSessionId || !storeSessionId) return;
    void adoptBlankCodeModeStore(blank, storeSessionId).catch((error) => {
      console.error("[codeMode] failed to adopt blank surface state:", error);
    });
  }, [blank, routedSessionId, storeSessionId]);
  const store = routedSessionId ? codeModeStoreForSessionId(routedSessionId) : blank;
  // From an effect, for the same reason the chat runtime is: registration wakes
  // app-level observers, and that must not happen mid-render.
  useEffect(() => {
    trackRenderedCodeModeStore(surfaceId, store);
  }, [store, surfaceId]);
  return store;
}
