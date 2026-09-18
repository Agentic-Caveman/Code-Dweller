import { create } from "zustand";
import type { OwnedEventEnvelope } from "../lib/sessionIdentity";
import { listenSessionAttention, type AttentionKind, type AttentionRecord } from "../ipc/sessionAttention";

export type { AttentionKind, AttentionRecord };

export type AttentionRoute = "inline" | "toast" | "os";

export interface AttentionRoutingContext {
  displayedSessionId: string | null;
  ownerFocused: boolean;
  appFocused: boolean;
}

export function routeAttention(_record: AttentionRecord, context: AttentionRoutingContext): AttentionRoute {
  if (context.ownerFocused) return "inline";
  return context.appFocused ? "toast" : "os";
}

export interface SessionAttentionState {
  /** Drop everything held for a session the backend no longer has. */
  forgetSession: (sessionId: string) => void;
  recordsBySession: Record<string, AttentionRecord[]>;
  displayedSessionId: string | null;
  appFocused: boolean;
  setDisplayedSessionId: (sessionId: string | null) => void;
  setAppFocused: (focused: boolean) => void;
  applyEnvelope: (envelope: OwnedEventEnvelope<AttentionRecord>) => void;
  seedSession: (sessionId: string, records: AttentionRecord[]) => void;
  markRead: (sessionId: string, attentionId: string) => void;
  unreadForSession: (sessionId: string) => AttentionRecord[];
  unreadSessionCount: () => number;
}

export function initialSessionAttentionState(): Pick<SessionAttentionState, "recordsBySession" | "displayedSessionId" | "appFocused"> {
  return { recordsBySession: {}, displayedSessionId: null, appFocused: true };
}

export const useSessionAttentionStore = create<SessionAttentionState>((set, get) => ({
  ...initialSessionAttentionState(),

  forgetSession: (sessionId: string) =>
    set((state: SessionAttentionState) => {
      const recordsBySession = { ...state.recordsBySession };
      delete recordsBySession[sessionId];
      return {
        recordsBySession,
        displayedSessionId:
          state.displayedSessionId === sessionId ? null : state.displayedSessionId,
      };
    }),
  setDisplayedSessionId: (sessionId) => set({ displayedSessionId: sessionId }),
  setAppFocused: (focused) => set({ appFocused: focused }),
  applyEnvelope: (envelope) => {
    const sessionId = envelope.owner.sessionId;
    if (!sessionId.trim() || envelope.payload.owner.sessionId !== sessionId) return;
    set((state) => {
      const current = state.recordsBySession[sessionId] ?? [];
      const existingIndex = current.findIndex((record) => record.attentionId === envelope.payload.attentionId);
      if (existingIndex < 0) {
        return { recordsBySession: { ...state.recordsBySession, [sessionId]: [...current, envelope.payload] } };
      }
      const existing = current[existingIndex];
      if (existing.owner.sessionId !== envelope.payload.owner.sessionId) return state;
      const next = [...current];
      next[existingIndex] = envelope.payload;
      return { recordsBySession: { ...state.recordsBySession, [sessionId]: next } };
    });
  },
  seedSession: (sessionId, records) => {
    if (!sessionId.trim()) return;
    set((state) => ({ recordsBySession: { ...state.recordsBySession, [sessionId]: dedupeRecords(records) } }));
  },
  markRead: (sessionId, attentionId) => {
    set((state) => {
      const records = state.recordsBySession[sessionId];
      if (!records) return state;
      let changed = false;
      const next = records.map((record) => {
        if (record.attentionId !== attentionId || record.readAt) return record;
        changed = true;
        return { ...record, readAt: new Date().toISOString() };
      });
      return changed ? { recordsBySession: { ...state.recordsBySession, [sessionId]: next } } : state;
    });
  },
  unreadForSession: (sessionId) =>
    (get().recordsBySession[sessionId] ?? []).filter((record) => !record.readAt && !record.resolvedAt),
  unreadSessionCount: () =>
    Object.values(get().recordsBySession).filter((records) => records.some((record) => !record.readAt && !record.resolvedAt)).length,
}));

let subscriptionPromise: Promise<() => void> | null = null;

function hasTauriRuntime() {
  return Boolean((globalThis as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__);
}

/** Subscribes once; disposal is safe to call repeatedly during HMR/shutdown. */
export function ensureSessionAttentionSubscription(): Promise<() => void> {
  if (!hasTauriRuntime()) return Promise.resolve(() => undefined);
  if (subscriptionPromise) return subscriptionPromise;
  subscriptionPromise = listenSessionAttention((envelope) => {
    useSessionAttentionStore.getState().applyEnvelope(envelope);
  })
    .then((unlisten) => {
      let disposed = false;
      return () => {
        if (disposed) return;
        disposed = true;
        unlisten();
        subscriptionPromise = null;
      };
    })
    .catch((error) => {
      subscriptionPromise = null;
      console.error("[sessionAttention] subscription failed:", error);
      return () => undefined;
    });
  return subscriptionPromise;
}

function dedupeRecords(records: AttentionRecord[]) {
  const seen = new Set<string>();
  return records.filter((record) => {
    if (!record.attentionId || seen.has(record.attentionId)) return false;
    seen.add(record.attentionId);
    return true;
  });
}
