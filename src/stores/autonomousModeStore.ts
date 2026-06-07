import { create } from "zustand";
import {
  autonomousGetState,
  autonomousSetState,
  type AutonomousStateSnapshot,
} from "../ipc/autonomous";

/// The three user-facing permission modes surfaced in the chat pill and Settings.
export type PermissionMode = "ask" | "autonomous" | "fafo";

export function deriveMode(snapshot: AutonomousStateSnapshot | null): PermissionMode {
  if (!snapshot) return "ask";
  if (snapshot.fafo) return "fafo";
  if (snapshot.enabled && !snapshot.paused) return "autonomous";
  return "ask";
}

interface AutonomousModeStore {
  snapshot: AutonomousStateSnapshot | null;
  loaded: boolean;
  load: () => Promise<void>;
  setEnabled: (enabled: boolean) => Promise<void>;
  setFafo: (fafo: boolean) => Promise<void>;
  setMode: (mode: PermissionMode) => Promise<void>;
}

/// Shared so the composer pill and the Danger Zone toggles always reflect the
/// same backend autonomous state. setState has no dev fallback, so writes are
/// swallowed in the non-Tauri shell.
export const useAutonomousModeStore = create<AutonomousModeStore>((set) => ({
  snapshot: null,
  loaded: false,

  load: async () => {
    try {
      set({ snapshot: await autonomousGetState(), loaded: true });
    } catch {
      // Non-Tauri dev shell: leave defaults.
    }
  },

  setEnabled: async (enabled) => {
    try {
      set({ snapshot: await autonomousSetState({ enabled }), loaded: true });
    } catch {
      /* ignore in dev shell */
    }
  },

  setFafo: async (fafo) => {
    try {
      set({ snapshot: await autonomousSetState({ fafo }), loaded: true });
    } catch {
      /* ignore in dev shell */
    }
  },

  setMode: async (mode) => {
    const patch =
      mode === "ask"
        ? { enabled: false }
        : mode === "autonomous"
          ? { enabled: true, fafo: false }
          : { fafo: true };
    try {
      set({ snapshot: await autonomousSetState(patch), loaded: true });
    } catch {
      /* ignore in dev shell */
    }
  },
}));
