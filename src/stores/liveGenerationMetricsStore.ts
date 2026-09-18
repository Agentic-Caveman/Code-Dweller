import { create } from "zustand";

/**
 * The in-flight turn's timing readout.
 *
 * Kept out of `chatHistoryStore` deliberately: this updates on every chunk while
 * a turn streams, and history is persisted state that should not be rewritten at
 * that rate. Only the metrics row subscribes, so the churn stays local to it.
 *
 * `startedAt` is published rather than an elapsed figure — the row runs its own
 * one-second tick off it, so the clock keeps moving during the long stretches
 * when no chunk arrives at all (tool execution, waiting on a permission prompt).
 * A frozen clock there would read as a dead run.
 */
export interface LiveGenerationMetrics {
  sessionId: string | null;
  messageId: string;
  startedAt: number;
  outputTokens: number;
  tokensPerSecond?: number;
}

interface LiveGenerationMetricsState {
  bySession: Record<string, LiveGenerationMetrics>;
  unscopedByMessage: Record<string, LiveGenerationMetrics>;
  forgetSession: (sessionId: string) => void;
  start: (sessionId: string | null, messageId: string, startedAt: number) => void;
  publish: (
    sessionId: string | null,
    messageId: string,
    metrics: { outputTokens: number; tokensPerSecond?: number },
  ) => void;
  clear: (sessionId: string | null, messageId: string) => void;
  /** Rebind the live readout to a new render segment after a steer roll. */
  reroute: (sessionId: string | null, priorMessageId: string, messageId: string) => void;
}

export function metricsForSession(
  state: Pick<LiveGenerationMetricsState, "bySession" | "unscopedByMessage">,
  sessionId: string | null | undefined,
  messageId: string,
): LiveGenerationMetrics | null {
  const normalized = sessionId?.trim();
  if (normalized) {
    const metrics = state.bySession[normalized];
    return metrics?.messageId === messageId ? metrics : null;
  }
  return state.unscopedByMessage[messageId] ?? null;
}

export const useLiveGenerationMetricsStore = create<LiveGenerationMetricsState>((set) => ({
  bySession: {},
  unscopedByMessage: {},
  forgetSession: (sessionId) => set((state) => {
    const normalized = sessionId.trim();
    if (!normalized || !(normalized in state.bySession)) return state;
    const bySession = { ...state.bySession };
    delete bySession[normalized];
    return { bySession };
  }),
  start: (sessionId, messageId, startedAt) => set((state) => {
    const metrics: LiveGenerationMetrics = { sessionId, messageId, startedAt, outputTokens: 0 };
    if (sessionId) return { bySession: { ...state.bySession, [sessionId]: metrics } };
    return { unscopedByMessage: { ...state.unscopedByMessage, [messageId]: metrics } };
  }),
  publish: (sessionId, messageId, metrics) =>
    set((state) => {
      if (sessionId) {
        const live = state.bySession[sessionId];
        return live?.messageId === messageId
          ? { bySession: { ...state.bySession, [sessionId]: { ...live, ...metrics } } }
          : state;
      }
      const live = state.unscopedByMessage[messageId];
      return live
        ? { unscopedByMessage: { ...state.unscopedByMessage, [messageId]: { ...live, ...metrics } } }
        : state;
    }),
  // Guarded by id so a run finishing late cannot clear the readout of the run
  // that replaced it.
  clear: (sessionId, messageId) => set((state) => {
    if (sessionId) {
      if (state.bySession[sessionId]?.messageId !== messageId) return state;
      const bySession = { ...state.bySession };
      delete bySession[sessionId];
      return { bySession };
    }
    if (!(messageId in state.unscopedByMessage)) return state;
    const unscopedByMessage = { ...state.unscopedByMessage };
    delete unscopedByMessage[messageId];
    return { unscopedByMessage };
  }),
  // Rebind the live readout to a new Assistant render segment after a
  // PostToolBatch Human steer roll, preserving the accumulated figures.
  reroute: (sessionId, priorMessageId, messageId) => set((state) => {
    if (sessionId) {
      const live = state.bySession[sessionId];
      if (live?.messageId !== priorMessageId) return state;
      return { bySession: { ...state.bySession, [sessionId]: { ...live, messageId } } };
    }
    const live = state.unscopedByMessage[priorMessageId];
    if (!live) return state;
    const { [priorMessageId]: _prior, ...rest } = state.unscopedByMessage;
    return {
      unscopedByMessage: { ...rest, [messageId]: { ...live, messageId } },
    };
  }),
}));
