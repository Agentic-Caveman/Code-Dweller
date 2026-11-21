import { create } from "zustand";
import { useBrowserActivityStore } from "./browserActivityStore";
import { useWorkspaceLayoutStore } from "./workspaceLayoutStore";
import { findChatHistoryStore } from "./chatHistoryStore";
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
  type PulseUpdateInput } from "../ipc/pulse";

const PULSE_EVENTS = new Set([
  "pulseScheduled",
  "pulseTickStarted",
  "pulseTickDeferred",
  "pulseTickSkipped",
  "runDelegated",
  "pulseRunDelegated",
  "pulseRunCompleted",
  "pulseRunFailed",
  "pulsePaused",
  "pulseUpdated",
  "pulseDeleted",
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
let subscribing = false;
let snapshotRequestSerial = 0;
// A terminal event is a durable-session notification, not permission to
// replace a renderer's in-flight transcript. Coalesce repeated notifications
// and rerun after an overlapping reconcile so the last event cannot be lost.
const refreshingFinishedPulseSessions = new Map<string, { dirty: boolean; running: boolean }>();
const awaitingInitialSessionLoad = new Map<string, () => void>();
const observedTerminalPulseRuns = new Set<string>();

/** Rust flattens ExecutionEvent.payload into the event itself. There is no
 * nested `payload.sessionId` at the Tauri boundary. */
export function finishedPulseSessionId(event: ExecutionEvent): string | null {
  if (event.type !== "pulseRunCompleted" && event.type !== "pulseRunFailed") return null;
  return typeof event.sessionId === "string" && event.sessionId.trim()
    ? event.sessionId.trim()
    : null;
}

/** Reconcile an already mounted session; do not load/replace its live stream.
 * An unopened session reads the durable result when it is first opened. */
export function refreshFinishedPulseSession(sessionId: string): void {
  const owner = findChatHistoryStore(sessionId);
  if (!owner) return;
  if (owner.getState().sessionId !== sessionId) {
    // The store can have been reserved just before its initial async load.
    // A completion during that load must be re-read after hydration in case
    // the in-flight load snapshot predates the finished Pulse write.
    if (!awaitingInitialSessionLoad.has(sessionId)) {
      const stop = owner.subscribe((state) => {
        if (state.sessionId !== sessionId) return;
        awaitingInitialSessionLoad.get(sessionId)?.();
        awaitingInitialSessionLoad.delete(sessionId);
        refreshFinishedPulseSession(sessionId);
      });
      awaitingInitialSessionLoad.set(sessionId, stop);
      if (owner.getState().sessionId === sessionId) {
        stop();
        awaitingInitialSessionLoad.delete(sessionId);
        refreshFinishedPulseSession(sessionId);
      }
    }
    return;
  }
  const existing = refreshingFinishedPulseSessions.get(sessionId);
  if (existing) {
    existing.dirty = true;
    return;
  }
  const state = { dirty: true, running: true };
  refreshingFinishedPulseSessions.set(sessionId, state);
  void (async () => {
    try {
      while (state.dirty) {
        state.dirty = false;
        if (findChatHistoryStore(sessionId) !== owner || owner.getState().sessionId !== sessionId) break;
        // Unlike loadSessionById this merges missing backend records while
        // preserving active request ownership, streaming text and tool rows.
        await owner.getState().reconcileSession(sessionId);
      }
    } catch (error) {
      console.error("[Pulse] finished session reconciliation failed", error);
    } finally {
      state.running = false;
      refreshingFinishedPulseSessions.delete(sessionId);
    }
  })();
}

/** The Rust terminal events are emitted after the durable Pulse run/session
 * commit. If registration missed a completion during startup, the first
 * snapshot still contains its terminal run and can wake the mounted chat. */
function reconcileNewTerminalRuns(snapshot: { runs: PulseRun[]; pulses: Pulse[] }): void {
  const owners = new Map(snapshot.pulses.map((pulse) => [pulse.id, pulse.sessionId]));
  for (const run of snapshot.runs) {
    if (!run.finishedAt || !["completed", "needs_review", "failed", "cancelled"].includes(run.status)) continue;
    if (observedTerminalPulseRuns.has(run.id)) continue;
    observedTerminalPulseRuns.add(run.id);
    const owner = owners.get(run.pulseId);
    if (owner) refreshFinishedPulseSession(owner);
  }
  // This is only a wake-up deduplication cache, not durable history.
  if (observedTerminalPulseRuns.size > 2048) observedTerminalPulseRuns.clear();
}

export const usePulseStore = create<PulseStore>((set, get) => ({
  pulses: [],
  runs: [],
  behaviors: [],
  loaded: false,
  loading: false,
  lastError: null,

  loadSnapshot: async () => {
    const requestSerial = ++snapshotRequestSerial;
    set({ loading: true });
    try {
      const snapshot = await pulseSnapshot();
      if (requestSerial !== snapshotRequestSerial) return;
      set({
        pulses: snapshot.pulses,
        runs: snapshot.runs,
        behaviors: snapshot.behaviors,
        loaded: true,
        loading: false,
        lastError: null });
      reconcileNewTerminalRuns(snapshot);
    } catch (error) {
      if (requestSerial !== snapshotRequestSerial) return;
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
    if (result.ok && result.sessionId) {
      useBrowserActivityStore.getState().forget(result.sessionId);
      useWorkspaceLayoutStore.getState().forgetSession(result.sessionId);
    }
    await get().loadSnapshot();
    return result;
  },

  runNow: async (pulseId) => {
    const result = await pulseRunNow(pulseId);
    await get().loadSnapshot();
    return result;
  } }));

/** Native listener callback, also used by regression tests with flat events. */
export function handlePulseExecutionEvent(event: ExecutionEvent): void {
  if (!isPulseEvent(event)) return;
  const ownerId = typeof event.sessionId === "string" ? event.sessionId : null;
  const finishedSession = finishedPulseSessionId(event);
  if (finishedSession) refreshFinishedPulseSession(finishedSession);
  if (event.type === "pulseDeleted" && ownerId) {
    useBrowserActivityStore.getState().forget(ownerId);
    useWorkspaceLayoutStore.getState().forgetSession(ownerId);
  }
  void usePulseStore.getState().loadSnapshot();
}

export function ensurePulseSubscription() {
  if (subscribedUnlisten || subscribing) return;
  subscribing = true;
  if (!hasTauriRuntime()) {
    subscribing = false;
    void usePulseStore.getState().loadSnapshot();
    return;
  }
  listenExecutionEvents(handlePulseExecutionEvent).then((unlisten) => {
    subscribedUnlisten = unlisten;
    subscribing = false;
    // Register the listener before the first snapshot; otherwise a turn can
    // finish between snapshot fetch and listener registration with no further
    // event to wake the chat until manual refresh.
    void usePulseStore.getState().loadSnapshot();
  }).catch((error) => {
    subscribing = false;
    usePulseStore.setState({ lastError: errorText(error) });
  });
}


if (import.meta.hot) {
  import.meta.hot.dispose(() => {
    subscribedUnlisten?.();
    subscribedUnlisten = null;
    subscribing = false;
    for (const stop of awaitingInitialSessionLoad.values()) stop();
    awaitingInitialSessionLoad.clear();
    refreshingFinishedPulseSessions.clear();
    observedTerminalPulseRuns.clear();
  });
}
