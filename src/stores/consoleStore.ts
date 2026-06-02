import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { create } from "zustand";
import { listenExecutionEvents, type ExecutionEvent } from "../ipc/executionStream";
import {
  CONSOLE_OUTPUT_EVENT_NAME,
  consoleGetPreferences,
  consoleResize,
  consoleSetPreferences,
  consoleStart,
  consoleStateSnapshot,
  consoleStop,
  consoleSubmitCommand,
  consoleWrite,
  type ConsoleCommandRecord,
  type ConsolePreferences,
  type ConsoleShell,
  type ConsoleStateSnapshot,
} from "../ipc/console";

interface ConsoleOutputEvent {
  sessionId: string;
  chunk: string;
}

interface ConsoleStore {
  snapshot: ConsoleStateSnapshot | null;
  preferences: ConsolePreferences | null;
  loaded: boolean;
  loading: boolean;
  error: string | null;
  outputVersion: number;
  load: () => Promise<ConsoleStateSnapshot>;
  start: (shell?: ConsoleShell) => Promise<ConsoleStateSnapshot>;
  stop: () => Promise<ConsoleStateSnapshot>;
  write: (data: string) => Promise<void>;
  submit: (command: string) => Promise<ConsoleCommandRecord>;
  resize: (cols: number, rows: number) => Promise<void>;
  setPreferences: (preferences: ConsolePreferences) => Promise<ConsolePreferences>;
}

function hasTauriRuntime() {
  return Boolean((globalThis as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__);
}

function isConsoleExecutionEvent(event: ExecutionEvent) {
  return typeof event.type === "string" && event.type.startsWith("console");
}

let outputUnlisten: UnlistenFn | null = null;
let executionUnlisten: UnlistenFn | null = null;
let subscribing = false;

async function ensureSubscriptions(load: () => Promise<ConsoleStateSnapshot>, bumpOutputVersion: () => void) {
  if (!hasTauriRuntime() || subscribing || (outputUnlisten && executionUnlisten)) return;
  subscribing = true;
  try {
    outputUnlisten ??= await listen<ConsoleOutputEvent>(CONSOLE_OUTPUT_EVENT_NAME, (event) => {
      useConsoleStore.setState((state) => {
        if (!state.snapshot) return { outputVersion: state.outputVersion + 1 };
        return {
          outputVersion: state.outputVersion + 1,
          snapshot: {
            ...state.snapshot,
            output: `${state.snapshot.output}${event.payload.chunk}`,
          },
        };
      });
      bumpOutputVersion();
    });
    executionUnlisten ??= await listenExecutionEvents((event) => {
      if (isConsoleExecutionEvent(event)) void load().catch(() => undefined);
    });
  } finally {
    subscribing = false;
  }
}

export const useConsoleStore = create<ConsoleStore>((set, get) => ({
  snapshot: null,
  preferences: null,
  loaded: false,
  loading: false,
  error: null,
  outputVersion: 0,
  load: async () => {
    set({ loading: true, error: null });
    try {
      const [snapshot, preferences] = await Promise.all([consoleStateSnapshot(), consoleGetPreferences()]);
      set({ snapshot, preferences, loaded: true, loading: false, error: null });
      await ensureSubscriptions(get().load, () => undefined);
      return snapshot;
    } catch (error) {
      const message = error instanceof Error ? error.message : "console unavailable";
      set({ loading: false, error: message });
      throw error;
    }
  },
  start: async (shell) => {
    set({ loading: true, error: null });
    try {
      const snapshot = await consoleStart({ shell, cols: 100, rows: 28 });
      set({ snapshot, loaded: true, loading: false, error: null });
      await ensureSubscriptions(get().load, () => undefined);
      return snapshot;
    } catch (error) {
      const message = error instanceof Error ? error.message : "console start failed";
      set({ loading: false, error: message });
      throw error;
    }
  },
  stop: async () => {
    const snapshot = await consoleStop();
    set({ snapshot });
    return snapshot;
  },
  write: (data) => consoleWrite({ data }),
  submit: async (command) => {
    const record = await consoleSubmitCommand({ command });
    set((state) => {
      if (!state.snapshot) return state;
      return {
        snapshot: {
          ...state.snapshot,
          commands: [...state.snapshot.commands, record],
        },
      };
    });
    return record;
  },
  resize: (cols, rows) => consoleResize({ cols, rows }),
  setPreferences: async (preferences) => {
    const nextPreferences = await consoleSetPreferences(preferences);
    set({ preferences: nextPreferences });
    return nextPreferences;
  },
}));
