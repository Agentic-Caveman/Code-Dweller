import { create } from "zustand";
import {
  autonomousGetState,
  autonomousSetState,
  type AutonomousStateSnapshot,
} from "../ipc/autonomous";
import { useChatHistoryStoreForSurface } from "./chatHistoryContext";

/// The three user-facing permission modes surfaced in the chat pill and Settings.
export type PermissionMode = "ask" | "autonomous" | "fafo";

export function deriveMode(snapshot: AutonomousStateSnapshot | null): PermissionMode {
  if (!snapshot) return "ask";
  if (snapshot.fafo) return "fafo";
  if (snapshot.enabled && !snapshot.paused) return "autonomous";
  return "ask";
}

/// Key for a snapshot with no session owner — the default a new session is
/// seeded with (§5.2), which is a real answer but nobody's current mode.
const UNSCOPED_KEY = " unscoped";

function keyFor(sessionId: string | null | undefined): string {
  return sessionId && sessionId.length > 0 ? sessionId : UNSCOPED_KEY;
}

export function autonomousStatePatchForMode(mode: PermissionMode) {
  return mode === "ask"
    ? { enabled: false, paused: false, fafo: false }
    : mode === "autonomous"
      ? { enabled: true, paused: false, fafo: false }
      : { enabled: true, paused: false, fafo: true };
}

interface AutonomousModeStore {
  /// Mode per session. §8.1 forbids a singleton autonomous mode: one session
  /// running in FAFO must not put every other session in FAFO too.
  bySession: Record<string, AutonomousStateSnapshot | null>;
  loadedSessions: Record<string, boolean>;
  load: (sessionId?: string | null) => Promise<void>;
  setEnabled: (enabled: boolean, sessionId: string | null) => Promise<void>;
  setFafo: (fafo: boolean, sessionId: string | null) => Promise<void>;
  setMode: (mode: PermissionMode, sessionId: string | null) => Promise<void>;
  forgetSession: (sessionId: string) => void;
}

/// Shared so the composer pill and the Danger Zone toggles always reflect the
/// same backend autonomous state for the session they belong to. setState has
/// no dev fallback, so writes are swallowed in the non-Tauri shell.
export const useAutonomousModeStore = create<AutonomousModeStore>((set) => {
  const apply = (sessionId: string | null, snapshot: AutonomousStateSnapshot) =>
    set((state) => ({
      bySession: { ...state.bySession, [keyFor(sessionId)]: snapshot },
      loadedSessions: { ...state.loadedSessions, [keyFor(sessionId)]: true },
    }));
  const owner = (sessionId: string | null | undefined) =>
    sessionId ?? null;

  return {
    bySession: {},
    loadedSessions: {},

    load: async (sessionId) => {
      const session = owner(sessionId);
      try {
        apply(session, await autonomousGetState(session));
      } catch {
        // Non-Tauri dev shell: leave defaults.
      }
    },

    setEnabled: async (enabled, sessionId) => {
      const session = owner(sessionId);
      try {
        apply(session, await autonomousSetState({ enabled }, session));
      } catch {
        /* ignore in dev shell */
      }
    },

    setFafo: async (fafo, sessionId) => {
      const session = owner(sessionId);
      try {
        apply(session, await autonomousSetState({ fafo }, session));
      } catch {
        /* ignore in dev shell */
      }
    },

    setMode: async (mode, sessionId) => {
      const session = owner(sessionId);
      const patch = autonomousStatePatchForMode(mode);
      try {
        apply(session, await autonomousSetState(patch, session));
      } catch {
        /* ignore in dev shell */
      }
    },

    forgetSession: (sessionId) => {
      set((state) => {
        const bySession = { ...state.bySession };
        const loadedSessions = { ...state.loadedSessions };
        delete bySession[keyFor(sessionId)];
        delete loadedSessions[keyFor(sessionId)];
        return { bySession, loadedSessions };
      });
    },
  };
});

export function autonomousSnapshotForSession(
  state: Pick<AutonomousModeStore, "bySession">,
  sessionId: string | null | undefined,
): AutonomousStateSnapshot | null {
  return state.bySession[keyFor(sessionId)] ?? null;
}

/// The displayed session's mode. Subscribes to the session id, so switching
/// what is shown changes which mode is read and nothing else (§4.2).
export function useAutonomousSnapshot(): AutonomousStateSnapshot | null {
  const chatStore = useChatHistoryStoreForSurface();
  const sessionId = chatStore(
    (state) => (state.incognito ? null : state.sessionId) ?? state.incognitoSessionId,
  );
  return useAutonomousModeStore((state) => autonomousSnapshotForSession(state, sessionId));
}

export function useAutonomousLoaded(): boolean {
  const chatStore = useChatHistoryStoreForSurface();
  const sessionId = chatStore(
    (state) => (state.incognito ? null : state.sessionId) ?? state.incognitoSessionId,
  );
  return useAutonomousModeStore((state) => state.loadedSessions[keyFor(sessionId)] ?? false);
}
