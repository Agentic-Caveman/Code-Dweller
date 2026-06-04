import { create } from "zustand";
import { listenExecutionEvents, type ExecutionEvent } from "../ipc/executionStream";
import {
  pulseCreate,
  pulseDelete,
  pulseRunNow,
  pulseSetEnabled,
  pulseSnapshot,
  pulseUpdate,
  type Pulse,
  type PulseBehaviorDescriptor,
  type PulseCreateInput,
  type PulseMutationResult,
  type PulseRun,
  type PulseUpdateInput,
} from "../ipc/pulse";

const PULSE_EVENTS = new Set([
  "pulseScheduled",
  "pulseTickStarted",
  "pulseTickDeferred",
  "pulseTickSkipped",
  "pulseTaskQueued",
  "pulseRunCompleted",
  "pulseRunFailed",
  "pulsePaused",
  "pulseUpdated",
  "pulseDeleted",
  "taskBoardUpdated",
]);

interface PulseStore {
  pulses: Pulse[];
  runs: PulseRun[];
  behaviors: PulseBehaviorDescriptor[];
  loaded: boolean;
  loading: boolean;
  lastError: string | null;
  loadSnapshot: () => Promise<void>;
  createPulse: (input: PulseCreateInput) => Promise<PulseMutationResult>;
  updatePulse: (pulseId: string, patch: PulseUpdateInput) => Promise<PulseMutationResult>;
  setEnabled: (pulseId: string, enabled: boolean) => Promise<PulseMutationResult>;
  deletePulse: (pulseId: string) => Promise<PulseMutationResult>;
  runNow: (pulseId: string) => Promise<PulseMutationResult>;
}

function errorText(error: unknown): string {
  if (error instanceof Error) return error.message;
  return String(error);
}

function isPulseEvent(event: ExecutionEvent): boolean {
  return PULSE_EVENTS.has(String(event.type));
}

function hasTauriRuntime() {
  return Boolean((globalThis as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__);
}

let subscribedUnlisten: (() => void) | null = null;

export const usePulseStore = create<PulseStore>((set, get) => ({
  pulses: [],
  runs: [],
  behaviors: [],
  loaded: false,
  loading: false,
  lastError: null,

  loadSnapshot: async () => {
    set({ loading: true });
    try {
      const snapshot = await pulseSnapshot();
      set({
        pulses: snapshot.pulses,
        runs: snapshot.runs,
        behaviors: snapshot.behaviors,
        loaded: true,
        loading: false,
        lastError: null,
      });
    } catch (error) {
      set({ loading: false, lastError: errorText(error) });
    }
  },

  createPulse: async (input) => {
    const result = await pulseCreate(input);
    await get().loadSnapshot();
    return result;
  },

  updatePulse: async (pulseId, patch) => {
    const result = await pulseUpdate(pulseId, patch);
    await get().loadSnapshot();
    return result;
  },

  setEnabled: async (pulseId, enabled) => {
    const result = await pulseSetEnabled(pulseId, enabled);
    await get().loadSnapshot();
    return result;
  },

  deletePulse: async (pulseId) => {
    const result = await pulseDelete(pulseId);
    await get().loadSnapshot();
    return result;
  },

  runNow: async (pulseId) => {
    const result = await pulseRunNow(pulseId);
    await get().loadSnapshot();
    return result;
  },
}));

export function ensurePulseSubscription() {
  if (subscribedUnlisten) return;
  void usePulseStore.getState().loadSnapshot();
  if (!hasTauriRuntime()) return;
  listenExecutionEvents((event) => {
    if (!isPulseEvent(event)) return;
    void usePulseStore.getState().loadSnapshot();
  }).then((unlisten) => {
    subscribedUnlisten = unlisten;
  }).catch((error) => {
    usePulseStore.setState({ lastError: errorText(error) });
  });
}


if (import.meta.hot) {
  import.meta.hot.dispose(() => {
    subscribedUnlisten?.();
  });
}
