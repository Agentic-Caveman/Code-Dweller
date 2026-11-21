import { useEffect } from "react";
import { create } from "zustand";
import {
  inferenceActivateSubscriptionModel,
  inferenceClearRoute,
  inferenceGetStatus,
  inferenceUnbindSessionModel,
  type InferenceStatus,
} from "../ipc/inference";

/** The key a status with no session owner is filed under.
 *
 *  Sessionless work reads the default binding (§5.2), which is a real answer —
 *  it just is not any session's. Giving it its own key keeps it from being
 *  mistaken for the displayed session's status, which is the confusion §4.2
 *  exists to prevent. */
const UNSCOPED_KEY = "\u0000unscoped";

// A status poll issued before Unbind must not reinstall its stale model after
// Unbind has completed. The backend response is authoritative, but only for
// the binding version against which it was requested.
const unbindingSessions = new Set<string>();
const bindingVersions = new Map<string, number>();
function advanceBindingVersion(key: string): void {
  bindingVersions.set(key, (bindingVersions.get(key) ?? 0) + 1);
}

function keyFor(sessionId: string | null | undefined): string {
  return sessionId && sessionId.length > 0 ? sessionId : UNSCOPED_KEY;
}

interface ActiveModelStore {
  /** Status per session. §8.1 forbids a singleton active model: two sessions
   *  may hold different models at once, and each must be told its own. */
  bySession: Record<string, InferenceStatus | null>;
  refresh: (sessionId: string | null) => Promise<InferenceStatus | null>;
  activateSubscriptionModel: (
    modelId: string,
    sessionId: string,
  ) => Promise<InferenceStatus | null>;
  clearRoute: (sessionId: string | null) => Promise<InferenceStatus | null>;
  unbind: (sessionId: string) => Promise<InferenceStatus | null>;
  forgetSession: (sessionId: string) => void;
}

// The active chat model is whatever inference_get_status resolves for a given
// session: the local sidecar when that session has no binding, or the binding
// it chose. The poll follows the displayed session.
export const useActiveModelStore = create<ActiveModelStore>((set) => ({
  bySession: {},

  refresh: async (sessionId) => {
    const owner = sessionId;
    const key = keyFor(owner);
    const observedVersion = bindingVersions.get(key) ?? 0;
    try {
      const status = await inferenceGetStatus(owner ?? undefined);
      if (unbindingSessions.has(key) || observedVersion !== (bindingVersions.get(key) ?? 0)) return null;
      set((state) => ({ bySession: { ...state.bySession, [keyFor(owner)]: status } }));
      return status;
    } catch {
      return null;
    }
  },

  activateSubscriptionModel: async (modelId, sessionId) => {
    const owner = sessionId;
    const status = await inferenceActivateSubscriptionModel(modelId, undefined, undefined, owner);
    set((state) => ({ bySession: { ...state.bySession, [keyFor(owner)]: status } }));
    return status;
  },

  clearRoute: async (sessionId) => {
    const owner = sessionId;
    try {
      const status = await inferenceClearRoute(owner);
      set((state) => ({ bySession: { ...state.bySession, [keyFor(owner)]: status } }));
      return status;
    } catch {
      return null;
    }
  },

  unbind: async (sessionId) => {
    const key = keyFor(sessionId);
    unbindingSessions.add(key);
    advanceBindingVersion(key);
    try {
      const status = await inferenceUnbindSessionModel(sessionId);
      set((state) => ({ bySession: { ...state.bySession, [key]: status } }));
      return status;
    } finally {
      unbindingSessions.delete(key);
      advanceBindingVersion(key);
    }
  },

  forgetSession: (sessionId) => {
    set((state) => {
      const next = { ...state.bySession };
      delete next[keyFor(sessionId)];
      return { bySession: next };
    });
  },
}));

/** The status for one session, or null when it has not been read yet.
 *
 *  Null means unread, not unbound — a caller must not treat it as "no model". */
export function activeModelForSession(
  state: Pick<ActiveModelStore, "bySession">,
  sessionId: string | null | undefined,
): InferenceStatus | null {
  return state.bySession[keyFor(sessionId)] ?? null;
}

/** Hook form: this surface's active model, or a named session's.
 *
 *  Subscribes to the session id rather than reading it once, so re-pointing a
 *  surface changes which binding is shown, and only that. With no argument the
 *  owner is the surface the caller is rendered in — it used to be whichever
 *  session the app-wide store pointed at, which gave a second surface the
 *  first one's model. */
export function useActiveModelStatus(sessionId: string | null): InferenceStatus | null {
  return useActiveModelStore((state) => activeModelForSession(state, sessionId));
}

let pollerInterval: number | null = null;
const pollerOwners = new Map<string, { sessionId: string | null; mounted: number }>();

/**
 * Poll one session's binding.
 *
 * The owner is required. It used to accept `undefined` and register under a
 * `__displayed__` key that resolved through the module-scope store, so a second
 * surface's indicator polled the first surface's session.
 */
export function useActiveModelPoller(sessionId: string | null) {
  useEffect(() => {
    // Reference-counted: two components polling one session used a single map
    // entry, so the first to unmount stopped the other's polling.
    const key = keyFor(sessionId);
    const entry = pollerOwners.get(key);
    pollerOwners.set(key, { sessionId, mounted: (entry?.mounted ?? 0) + 1 });
    if (!pollerInterval) {
      for (const owner of pollerOwners.values()) {
        void useActiveModelStore.getState().refresh(owner.sessionId);
      }
      pollerInterval = window.setInterval(
        () => {
          for (const owner of pollerOwners.values()) {
            void useActiveModelStore.getState().refresh(owner.sessionId);
          }
        },
        4000,
      ) as unknown as number;
    }
    return () => {
      const current = pollerOwners.get(key);
      if (current && current.mounted > 1) {
        pollerOwners.set(key, { ...current, mounted: current.mounted - 1 });
        return;
      }
      pollerOwners.delete(key);
      if (pollerOwners.size === 0 && pollerInterval) {
        window.clearInterval(pollerInterval);
        pollerInterval = null;
      }
    };
  }, [sessionId]);
}
