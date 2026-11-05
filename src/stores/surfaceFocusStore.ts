import { useEffect } from "react";
import { create } from "zustand";
import {
  allChatHistoryStores,
  chatHistoryStoreForSessionId,
  createChatHistoryStore,
  findChatHistoryStore,
  subscribeToChatHistoryRegistry,
  uiModelActionSessionId,
  type ChatHistoryStoreHook,
} from "./chatHistoryStore";
import { createCodeModeStore, type CodeModeStoreHook } from "./codeModeStore";
import { useSessionUiStore } from "./sessionUiStore";
import { useWorkspaceLayoutStore } from "./workspaceLayoutStore";

/**
 * Which session each surface is showing, and which surface is being looked at.
 *
 * PRESENTATION AND ROUTING ONLY. Nothing here owns anything. A surface is a
 * renderer: it holds the id of the session it displays, and the store comes
 * from that session via `chatHistoryStoreForSessionId`. Switching a surface
 * from session A to session B changes which store the surface renders; it never
 * moves A's state, and A's store keeps A while B is on screen.
 *
 * Surface ids are opaque. A third, fourth or eighth surface is another id and
 * needs no new ownership concept — that is the whole reason routing lives apart
 * from ownership rather than being implied by which store a surface holds.
 *
 * The distinction from the four retired `activeSessionId` cursors: those
 * decided which session's permissions, plans, panels and viewport events were
 * real. Nothing here decides what is real. A value read from this store must
 * never be written back into session-owned state.
 */
interface SurfaceFocusStore {
  sessionBySurface: Record<string, string | null>;
  focusedSurfaceId: string | null;
  setSurfaceSession: (surfaceId: string, sessionId: string | null) => void;
  focusSurface: (surfaceId: string) => void;
  releaseSurface: (surfaceId: string) => void;
}

function canFocusSurface(
  surfaceId: string,
  sessionBySurface: Record<string, string | null>,
): boolean {
  if (!(surfaceId in sessionBySurface)) return false;
  // The primary chat surface remains a real presentation target while blank.
  // Additional panes and worker surfaces only exist while they route a session.
  return surfaceId === "surface-1" || Boolean(sessionBySurface[surfaceId]);
}

function survivingFocusedSurfaceId(
  sessionBySurface: Record<string, string | null>,
): string | null {
  if (canFocusSurface("surface-1", sessionBySurface)) return "surface-1";
  return Object.keys(sessionBySurface).find((surfaceId) => canFocusSurface(surfaceId, sessionBySurface)) ?? null;
}

export const useSurfaceFocusStore = create<SurfaceFocusStore>((set, get) => ({
  sessionBySurface: {},
  focusedSurfaceId: null,
  setSurfaceSession: (surfaceId, sessionId) => {
    // Routing adopting a real session is what finishes the blank handoff, so
    // this is where the blank slot is retired. The store having acquired a
    // session id is NOT that moment: a blank chat mints its first session
    // internally and re-renders the surface immediately, one render before this
    // runs, and the route is still null in that render. Treating the id as
    // "no longer blank" there hands that render a fresh blank store — throwing
    // away the store that just created the session, along with the id this was
    // about to adopt, and leaving Code Mode adopting a second instance.
    if (sessionId) releaseBlankSurfaceStores(surfaceId);
    set((state) => ({ sessionBySurface: { ...state.sessionBySurface, [surfaceId]: sessionId } }));
    useWorkspaceLayoutStore.getState().bindSessionSurface(surfaceId, sessionId);
    const routing = get();
    if (routing.focusedSurfaceId === surfaceId && !canFocusSurface(surfaceId, routing.sessionBySurface)) {
      const nextFocused = survivingFocusedSurfaceId(routing.sessionBySurface);
      if (nextFocused) get().focusSurface(nextFocused);
      else {
        set({ focusedSurfaceId: null });
        useSessionUiStore.getState().setActiveSessionId(null);
      }
      return;
    }
    if (routing.focusedSurfaceId === surfaceId || routing.focusedSurfaceId === null) {
      get().focusSurface(surfaceId);
    }
  },
  focusSurface: (surfaceId) => {
    if (!canFocusSurface(surfaceId, get().sessionBySurface)) return;
    set({ focusedSurfaceId: surfaceId });
    // Panel modes, drawers and widths are per-session presentation state, so the
    // projected snapshot follows the surface being looked at. One focus
    // authority, rather than a second cursor that session loads pushed around.
    useSessionUiStore.getState().setActiveSessionId(get().sessionBySurface[surfaceId] ?? null);
  },
  /**
   * Close a surface for good — the second pane being dismissed, not a view
   * change.
   *
   * A routing slot outlives the DOM. `ChatSurface` used to call this on
   * unmount, so leaving Chat for Models or Sessions emptied the routing table
   * and cleared focus: opening or creating a session from those very screens
   * then returned false, and the model centre lost its owner.
   */
  releaseSurface: (surfaceId) => {
    releaseRenderedStore(surfaceId);
    releaseRenderedCodeModeStore(surfaceId);
    releaseBlankSurfaceStores(surfaceId);
    set((state) => {
      const sessionBySurface = { ...state.sessionBySurface };
      delete sessionBySurface[surfaceId];
      const focusedSurfaceId = state.focusedSurfaceId !== surfaceId
        && state.focusedSurfaceId
        && canFocusSurface(state.focusedSurfaceId, sessionBySurface)
        ? state.focusedSurfaceId
        : survivingFocusedSurfaceId(sessionBySurface);
      return { sessionBySurface, focusedSurfaceId };
    });
    // The two presentation authorities must not disagree about what is on
    // screen after a surface goes away.
    const nextFocused = get().focusedSurfaceId;
    useSessionUiStore
      .getState()
      .setActiveSessionId(nextFocused ? get().sessionBySurface[nextFocused] ?? null : null);
  },
}));

/** The session displayed by the focused surface. Presentation only. */
export function focusedSessionId(): string | null {
  const state = useSurfaceFocusStore.getState();
  return state.focusedSurfaceId ? state.sessionBySurface[state.focusedSurfaceId] ?? null : null;
}

/** Hook form of {@link focusedSessionId}, for app-level chrome. */
export function useFocusedSessionId(): string | null {
  return useSurfaceFocusStore((state) =>
    state.focusedSurfaceId ? state.sessionBySurface[state.focusedSurfaceId] ?? null : null,
  );
}

/** The focused surface's chat store, for app chrome only. Null when none. */
export function focusedChatHistoryStore(): ChatHistoryStoreHook | null {
  return findChatHistoryStore(focusedSessionId());
}

/**
 * The store a surface should render.
 *
 * A surface showing a real session renders that session's persistent store. A
 * surface with no session yet renders an unowned temporary one, which becomes
 * that session's store the moment it creates one — so even the blank case never
 * repoints an existing session's store.
 */
export function useSurfaceChatStore(
  surfaceId: string,
  sessionId: string | null,
): ChatHistoryStoreHook {
  const store = sessionId ? chatHistoryStoreForSessionId(sessionId) : blankChatStoreForSurface(surfaceId);
  // Registered from an effect rather than during render. Registration wakes
  // app-level observers, and waking them while another component is rendering
  // is a render-phase update of a component that is not the one rendering.
  useEffect(() => {
    trackRenderedStore(surfaceId, store);
  }, [store, surfaceId]);
  return store;
}

/**
 * The runtimes a surface renders before it owns a session.
 *
 * Keyed by surface rather than memoised per component, because a logical
 * surface outlives its mount and is rendered by more than one component: the
 * workspace layout and the chat surface both resolve `surface-1`, and two
 * `useMemo` instances mint two different blank stores for one surface. "The
 * store this surface renders" would then have had two answers, and a global
 * panel could bind to the one nobody is typing into.
 *
 * A slot is held for as long as the surface's route is null — including the
 * renders after the blank chat has minted its first session and before routing
 * has adopted it, which is the whole point of the handoff. `setSurfaceSession`
 * retires the slot when routing takes that session, and a surface routed back
 * to null afterwards gets fresh runtimes rather than the ones now owned.
 */
const blankChatStoreBySurface = new Map<string, ChatHistoryStoreHook>();
const blankCodeModeStoreBySurface = new Map<string, CodeModeStoreHook>();

function blankChatStoreForSurface(surfaceId: string): ChatHistoryStoreHook {
  const existing = blankChatStoreBySurface.get(surfaceId);
  if (existing) return existing;
  const store = createChatHistoryStore();
  blankChatStoreBySurface.set(surfaceId, store);
  return store;
}

/** The Code Mode runtime a surface renders while it owns no session. */
export function blankCodeModeStoreForSurface(surfaceId: string): CodeModeStoreHook {
  const existing = blankCodeModeStoreBySurface.get(surfaceId);
  if (existing) return existing;
  const store = createCodeModeStore(null);
  blankCodeModeStoreBySurface.set(surfaceId, store);
  return store;
}

function releaseBlankSurfaceStores(surfaceId: string): void {
  blankChatStoreBySurface.delete(surfaceId);
  blankCodeModeStoreBySurface.delete(surfaceId);
}

/**
 * What a surface is rendering right now, including a blank pre-session store.
 *
 * A rendering lookup for tooling — the dev verification fixture drives the
 * first surface through it — and deliberately not an ownership answer: a real
 * session is reached by id through `findChatHistoryStore`, never by asking
 * which surface happens to be showing it.
 */
const renderedStoreBySurface = new Map<string, ChatHistoryStoreHook>();
const renderedStoreListeners = new Set<() => void>();

function notifyRenderedStoresChanged(): void {
  for (const listener of renderedStoreListeners) listener();
}

/** Track the runtime rendered by one logical surface. Unlike the persistent
 * session registry this also includes blank/incognito runtimes, and unlike the
 * old immortal factory collection it is explicitly released with the surface. */
export function trackRenderedStore(surfaceId: string, store: ChatHistoryStoreHook): void {
  if (renderedStoreBySurface.get(surfaceId) === store) return;
  renderedStoreBySurface.set(surfaceId, store);
  notifyRenderedStoresChanged();
}

export function storeRenderedBySurface(surfaceId: string): ChatHistoryStoreHook | null {
  return renderedStoreBySurface.get(surfaceId) ?? null;
}

/** Every currently live logical chat runtime, including blank/incognito ones. */
export function allLiveChatHistoryStores(): ChatHistoryStoreHook[] {
  return [...new Set([...allChatHistoryStores(), ...renderedStoreBySurface.values()])];
}

/** Resolve a live runtime identity. Persistent session ids use the ownership
 * registry; incognito runtime ids are resolved only among live rendered stores. */
export function findLiveChatHistoryStore(runtimeId: string | null): ChatHistoryStoreHook | null {
  const normalized = runtimeId?.trim();
  if (!normalized) return null;
  const persistent = findChatHistoryStore(normalized);
  if (persistent) return persistent;
  return [...renderedStoreBySurface.values()].find(
    (store) => uiModelActionSessionId(store.getState()) === normalized,
  ) ?? null;
}

/** Wake global observers when either persistent ownership or the live runtime
 * set changes, so a newly rendered blank/incognito store cannot be invisible. */
export function subscribeToLiveChatHistoryStores(listener: () => void): () => void {
  renderedStoreListeners.add(listener);
  const unsubscribePersistent = subscribeToChatHistoryRegistry(listener);
  return () => {
    renderedStoreListeners.delete(listener);
    unsubscribePersistent();
  };
}

/** Forget what a closed surface was rendering, so no stale entry survives it. */
export function releaseRenderedStore(surfaceId: string): void {
  if (renderedStoreBySurface.delete(surfaceId)) notifyRenderedStoresChanged();
}

/**
 * The same question for Code Mode: which runtime is this surface rendering?
 *
 * Deliberately not `codeModeStoreForSessionId`. That registry answers ownership
 * by session id and cannot answer for a surface that has no session yet — and
 * the blank pre-session surface is exactly the case Project Root has to work
 * in. These two registries answer different questions, as the chat pair does.
 */
const renderedCodeModeStoreBySurface = new Map<string, CodeModeStoreHook>();
const renderedCodeModeStoreListeners = new Set<() => void>();

function notifyRenderedCodeModeStoresChanged(): void {
  for (const listener of renderedCodeModeStoreListeners) listener();
}

/** Track the Code Mode runtime rendered by one logical surface, blank included. */
export function trackRenderedCodeModeStore(surfaceId: string, store: CodeModeStoreHook): void {
  if (renderedCodeModeStoreBySurface.get(surfaceId) === store) return;
  renderedCodeModeStoreBySurface.set(surfaceId, store);
  notifyRenderedCodeModeStoresChanged();
}

export function codeModeStoreRenderedBySurface(surfaceId: string): CodeModeStoreHook | null {
  return renderedCodeModeStoreBySurface.get(surfaceId) ?? null;
}

/** Forget a closed surface's Code Mode runtime, alongside its chat runtime. */
export function releaseRenderedCodeModeStore(surfaceId: string): void {
  if (renderedCodeModeStoreBySurface.delete(surfaceId)) notifyRenderedCodeModeStoresChanged();
}

export function subscribeToRenderedCodeModeStores(listener: () => void): () => void {
  renderedCodeModeStoreListeners.add(listener);
  return () => {
    renderedCodeModeStoreListeners.delete(listener);
  };
}

/**
 * Everything that can change which runtimes a given surface is rendering: the
 * two rendered registries, and — for consumers that follow the focused surface
 * — which surface is being looked at.
 *
 * A provider bridge that mounted before a blank surface registered anything
 * must be woken by that registration, or it renders nothing forever.
 */
export function subscribeToRenderedSurfaceStores(listener: () => void): () => void {
  renderedStoreListeners.add(listener);
  const unsubscribeCodeMode = subscribeToRenderedCodeModeStores(listener);
  const unsubscribeFocus = useSurfaceFocusStore.subscribe(listener);
  return () => {
    renderedStoreListeners.delete(listener);
    unsubscribeCodeMode();
    unsubscribeFocus();
  };
}

/**
 * Hook form for app-level views that configure or attach to the session on
 * screen — the model centre, the painting surfaces.
 *
 * Falls back to a stable unowned store when nothing is focused, so a view
 * opened before any session exists still renders. Not an ownership
 * substitution: there is no other session it could be confused with.
 */
let blankViewStore: ChatHistoryStoreHook | null = null;

export function useFocusedSessionStore(): ChatHistoryStoreHook {
  const sessionId = useFocusedSessionId();
  if (!sessionId) {
    blankViewStore ??= createChatHistoryStore();
    return blankViewStore;
  }
  const store = findChatHistoryStore(sessionId);
  if (!store) {
    // A focused session with no store is a wiring failure, not a case to
    // absorb: silently substituting a blank store here is how a view stopped
    // configuring the session it was showing and started editing nothing.
    throw new Error(
      `focused session ${sessionId} has no store — it was torn down without clearing routing`,
    );
  }
  return store;
}
