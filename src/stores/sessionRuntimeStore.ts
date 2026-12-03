import { create } from "zustand";

export type SessionRuntimeStatus = "idle" | "allocating" | "streaming" | "waiting_provider" | "finalizing";

export type ProviderRecoveryResult = "retrying" | "waiting" | "resuming" | "recovered" | "exhausted" | "cancelled";

export interface ProviderRecoveryProgress {
  result: ProviderRecoveryResult;
  attempt?: number;
  limit?: number;
}

export interface OwnedRunProjection {
  requestId: string;
  status: SessionRuntimeStatus;
}

export interface SessionRuntimeProjection {
  foregroundRequestId: string | null;
  status: SessionRuntimeStatus;
  streamingMessageId: string | null;
  backgroundRuns: Record<string, OwnedRunProjection>;
  providerRecovery?: ProviderRecoveryProgress;
}

export interface SessionRuntimeState {
  displayedSessionId: string | null;
  bySession: Record<string, SessionRuntimeProjection>;
}

export interface SessionRuntimeEvent {
  sessionId: string;
  requestId: string;
  status: SessionRuntimeStatus;
  background?: boolean;
  streamingMessageId?: string | null;
}

export function emptySessionRuntimeProjection(): SessionRuntimeProjection {
  return {
    foregroundRequestId: null,
    status: "idle",
    streamingMessageId: null,
    backgroundRuns: {},
  };
}

export function emptySessionRuntimeState(): SessionRuntimeState {
  return { displayedSessionId: null, bySession: {} };
}

export function foregroundRequestForSession(
  state: SessionRuntimeState,
  sessionId: string | null | undefined,
): string | null {
  const normalized = sessionId?.trim();
  if (!normalized) return null;
  return state.bySession[normalized]?.foregroundRequestId ?? null;
}

export function canStartForegroundRequest(
  state: SessionRuntimeState,
  sessionId: string | null | undefined,
): boolean {
  return foregroundRequestForSession(state, sessionId) === null;
}

export function applySessionRuntimeEvent(
  state: SessionRuntimeState,
  event: SessionRuntimeEvent,
): SessionRuntimeState {
  const sessionId = event.sessionId.trim();
  const requestId = event.requestId.trim();
  if (!sessionId || !requestId) return state;
  const current = state.bySession[sessionId] ?? emptySessionRuntimeProjection();

  if (event.background) {
    const backgroundRuns = { ...current.backgroundRuns };
    if (event.status === "idle") delete backgroundRuns[requestId];
    else backgroundRuns[requestId] = { requestId, status: event.status };
    return {
      ...state,
      bySession: { ...state.bySession, [sessionId]: { ...current, backgroundRuns } },
    };
  }

  // A request-level event may only advance the request that owns the current
  // foreground lease. A stale terminal/status event cannot retire a newer run.
  if (current.foregroundRequestId && current.foregroundRequestId !== requestId) return state;
  const next: SessionRuntimeProjection = {
    ...current,
    foregroundRequestId: event.status === "idle" ? null : requestId,
    status: event.status,
    streamingMessageId: event.streamingMessageId ?? current.streamingMessageId,
  };
  if (event.status === "idle") next.streamingMessageId = null;
  if (current.foregroundRequestId !== requestId) delete next.providerRecovery;
  return { ...state, bySession: { ...state.bySession, [sessionId]: next } };
}

/** Change only the request that owns a provider-wait event. Recovery does not
 * retire its foreground lease or its pending assistant render segment. */
export function applyProviderRecoveryEvent(
  state: SessionRuntimeState,
  requestId: string,
  waiting: boolean,
  progress?: ProviderRecoveryProgress,
): SessionRuntimeState {
  for (const [sessionId, current] of Object.entries(state.bySession)) {
    if (current.foregroundRequestId !== requestId) continue;
    const nextStatus = waiting ? "waiting_provider" : "streaming";
    const previous = current.providerRecovery;
    if (current.status === nextStatus && (!progress || (previous?.result === progress.result && previous?.attempt === progress.attempt && previous?.limit === progress.limit))) return state;
    return {
      ...state,
      bySession: { ...state.bySession, [sessionId]: { ...current, status: nextStatus, ...(progress ? { providerRecovery: progress } : {}) } },
    };
  }
  return state;
}

/**
 * Adopt the backend's claim about a DELEGATED run's own session.
 *
 * `applyEvent` models a stream this frontend started: it refuses to let a
 * stale event retire a newer request, because events can arrive out of order.
 * A delegated run is the opposite situation — nothing here started it, and the
 * roster row is a fresh read of the persisted record rather than an event, so
 * it is authoritative and replaces whatever is held.
 *
 * Without this a run session has no foreground request at all, and the
 * attribution guard on `tokenCount` — which requires a payload's request to be
 * one of the session's own foreground runs — rejected every live event a run
 * pane received about itself.
 */
export function adoptDelegatedRun(
  state: SessionRuntimeState,
  sessionId: string,
  requestId: string | null,
  streamingMessageId?: string | null,
): SessionRuntimeState {
  const normalizedSession = sessionId.trim();
  if (!normalizedSession) return state;
  const normalizedRequest = requestId?.trim() || null;
  const current = state.bySession[normalizedSession] ?? emptySessionRuntimeProjection();
  if (
    current.foregroundRequestId === normalizedRequest
    && (normalizedRequest === null || current.status === "streaming" || current.status === "waiting_provider")
  ) {
    return state;
  }
  const next: SessionRuntimeProjection = normalizedRequest
    ? {
        ...current,
        foregroundRequestId: normalizedRequest,
        status: "streaming",
        streamingMessageId: streamingMessageId ?? current.streamingMessageId,
      }
    : { ...current, foregroundRequestId: null, status: "idle", streamingMessageId: null };
  if (current.foregroundRequestId !== normalizedRequest && normalizedRequest !== null) delete next.providerRecovery;
  return { ...state, bySession: { ...state.bySession, [normalizedSession]: next } };
}

interface SessionRuntimeStore extends SessionRuntimeState {
  setDisplayedSessionId: (sessionId: string | null) => void;
  applyEvent: (event: SessionRuntimeEvent) => void;
  recordProviderRecovery: (requestId: string, waiting: boolean, progress?: ProviderRecoveryProgress) => void;
  adoptDelegatedRun: (
    sessionId: string,
    requestId: string | null,
    streamingMessageId?: string | null,
  ) => void;
  resetSession: (sessionId: string) => void;
  resetAll: () => void;
}

export const useSessionRuntimeStore = create<SessionRuntimeStore>((set) => ({
  ...emptySessionRuntimeState(),
  setDisplayedSessionId: (sessionId) => set({ displayedSessionId: sessionId }),
  applyEvent: (event) => set((state) => applySessionRuntimeEvent(state, event)),
  recordProviderRecovery: (requestId, waiting, progress) =>
    set((state) => applyProviderRecoveryEvent(state, requestId, waiting, progress)),
  adoptDelegatedRun: (sessionId, requestId, streamingMessageId) =>
    set((state) => adoptDelegatedRun(state, sessionId, requestId, streamingMessageId)),
  resetSession: (sessionId) => set((state) => {
    const displayedSessionId = state.displayedSessionId === sessionId ? null : state.displayedSessionId;
    if (!(sessionId in state.bySession)) {
      return displayedSessionId === state.displayedSessionId ? state : { displayedSessionId };
    }
    const bySession = { ...state.bySession };
    delete bySession[sessionId];
    return { bySession, displayedSessionId };
  }),
  resetAll: () => set(emptySessionRuntimeState()),
}));

export function foregroundRequestForSessionId(sessionId: string): string | null {
  return foregroundRequestForSession(useSessionRuntimeStore.getState(), sessionId);
}
