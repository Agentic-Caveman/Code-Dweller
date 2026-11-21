// ---------------------------------------------------------------------------
// sessionContextStore — one context/accounting state per SESSION.
//
// Context occupancy belongs to the session, not to whichever surface happens
// to be rendering it. That sounds obvious and the code said otherwise: the
// meter's state lived in a `useRef` inside `TokenCounter`, which the popover
// mounts conditionally, so closing the popover destroyed the session's
// accounting along with the view of it and reopening built a fresh empty one.
// Meanwhile `ContextRing` — permanently mounted in the composer footer — kept
// a second, parallel state of the same thing with the opposite merge rule
// (wholesale replace), so the two surfaces disagreed all turn.
//
// So there is exactly one state here, keyed by session id, and it outlives
// every surface:
//
//   session exists            -> its context state exists
//   popover closed            -> only the view goes away; the state keeps updating
//   popover opened            -> renders the current state on the first frame
//
// Both the ring and the popover subscribe to THIS. Neither reconstructs an
// equivalent state of its own, and neither can be fresher than the other.
//
// The merge rules are unchanged and still live in `liveRequestPressure`: an
// absent optional field means "not recomputed", so it is preserved, and only
// an explicit inactive live-request block retires the working request. What
// changed is who owns the merged result.
// ---------------------------------------------------------------------------

import { create } from "zustand";
import {
  inferenceGetStatus,
  listenTokenCount,
  type ContextComposition,
  type SessionUsagePayload,
  type TokenCountPayload,
} from "../ipc/inference";
import {
  createSessionTokenCountSeed,
  mergeTokenCountPayload,
  tokenCountPayloadBelongsToSession,
  type TokenCounterWarningEvent,
} from "./liveRequestPressure";
import { useSessionRuntimeStore } from "./sessionRuntimeStore";

export interface SessionContextEntry {
  data: TokenCountPayload;
  warningEvents: TokenCounterWarningEvent[];
}

interface SessionContextState {
  bySession: Record<string, SessionContextEntry>;
}

const useStore = create<SessionContextState>(() => ({ bySession: {} }));

/** The foreground run this session currently owns, for the attribution guard.
 *  Read from the runtime store rather than passed in, so every caller applies
 *  the same rule and no surface can widen it for itself. */
function foregroundRequestIdsFor(sessionId: string): ReadonlySet<string> {
  const requestId = useSessionRuntimeStore.getState().bySession[sessionId]?.foregroundRequestId;
  return requestId ? new Set([requestId]) : new Set<string>();
}

/** Fold one payload into the session it names. Returns false when the guard
 *  rejects it, exactly as the per-surface store did. */
export function observeSessionContextPayload(payload: TokenCountPayload): boolean {
  const sessionId = payload.sessionId ?? null;
  if (!sessionId) return false;
  if (!tokenCountPayloadBelongsToSession(payload, sessionId, foregroundRequestIdsFor(sessionId))) {
    return false;
  }
  useStore.setState((state) => {
    const previous = state.bySession[sessionId];
    const data = mergeTokenCountPayload(previous?.data ?? null, payload);
    const percent = data.max > 0 ? Math.round((data.context_size / data.max) * 100) : 0;
    let warningEvents = previous?.warningEvents ?? [];
    if (percent < 80) {
      warningEvents = [];
    } else {
      if (percent >= 80 && !warningEvents.includes(80)) warningEvents = [...warningEvents, 80];
      if (percent >= 90 && !warningEvents.includes(90)) warningEvents = [...warningEvents, 90];
    }
    return { bySession: { ...state.bySession, [sessionId]: { data, warningEvents } } };
  });
  return true;
}

/** The session's current context state, or null before anything has arrived. */
export function sessionContextEntry(
  state: SessionContextState,
  sessionId: string | null | undefined,
): SessionContextEntry | null {
  const normalized = sessionId?.trim();
  if (!normalized) return null;
  return state.bySession[normalized] ?? null;
}

export function useSessionContextEntry(
  sessionId: string | null | undefined,
): SessionContextEntry | null {
  return useStore((state) => sessionContextEntry(state, sessionId));
}

// --- the one tokenCount subscription --------------------------------------
// Module-level and reference-counted: every surface that renders occupancy
// shares it, so mounting a second one costs nothing and unmounting the last
// one stops listening. A per-component listener is how two surfaces ended up
// applying the same event under different rules.

let listenerRefCount = 0;
let unlistenTokenCount: (() => void) | null = null;
let subscribing: Promise<void> | null = null;

function acquireTokenCountSubscription(): () => void {
  listenerRefCount += 1;
  if (listenerRefCount === 1 && !subscribing) {
    subscribing = listenTokenCount((payload) => {
      observeSessionContextPayload(payload);
    })
      .then((unlisten) => {
        if (listenerRefCount > 0) {
          unlistenTokenCount = unlisten;
        } else {
          unlisten();
        }
      })
      .catch(() => undefined)
      .finally(() => {
        subscribing = null;
      });
  }
  let released = false;
  return () => {
    if (released) return;
    released = true;
    listenerRefCount = Math.max(0, listenerRefCount - 1);
    if (listenerRefCount === 0) {
      unlistenTokenCount?.();
      unlistenTokenCount = null;
    }
  };
}

/**
 * Seed a session from `inference_get_status`.
 *
 * The mount boundary: a surface appearing mid-turn has missed every event so
 * far, and status is the only place the backend can hand over what it already
 * knows — the active working request, the composition, the session usage.
 * Folded through the same merge as an event, so it can fill gaps but never
 * clobbers a fresher boundary the session already holds.
 */
export async function seedSessionContextFromStatus(
  sessionId: string | null | undefined,
): Promise<void> {
  const normalized = sessionId?.trim();
  if (!normalized) return;
  // A status request can be in flight while this session receives a newer
  // token boundary or another status snapshot. Never let its older result
  // overwrite the new context/scope (especially across model route changes).
  const entryAtRequestStart = useStore.getState().bySession[normalized];
  try {
    const status = await inferenceGetStatus(normalized);
    if (useStore.getState().bySession[normalized] !== entryAtRequestStart) return;
    const statusSessionId = status.sessionId ?? normalized;
    if (statusSessionId !== normalized) return;
    const noActiveContext = status.contextMax <= 0 && status.totalUnifiedContextCapacity == null;
    // After a restart the user may reopen a local-model session before
    // loading its GGUF. There is no active context window yet, but the
    // backend's durable usage ledgers are still valid and must be displayed.
    if (noActiveContext && !status.sessionUsage) return;
    const previous = noActiveContext ? useStore.getState().bySession[normalized]?.data : null;
    observeSessionContextPayload({
      current: previous?.current ?? status.cumulativeInferredTokens ?? 0,
      max: previous?.max ?? status.contextMax,
      context_size: previous?.context_size ?? status.contextUsed,
      frontier_cost_usd: status.frontierCostUsd ?? 0,
      sessionId: statusSessionId,
      // Only an ACTIVE working request is replayed. An explicitly inactive
      // block is the turn's own terminal signal, and a mount read is not the
      // end of a turn.
      live_request: status.liveRequest?.active ? status.liveRequest : null,
      frontier_token_usage: null,
      frontier_cost: null,
      kvMode: status.kvMode ?? null,
      activeUnifiedContextUsage: status.activeUnifiedContextUsage ?? null,
      totalUnifiedContextCapacity: status.totalUnifiedContextCapacity ?? null,
      contextScope: status.contextScope ?? null,
      unifiedConsumers: status.unifiedConsumers ?? null,
      slotConsumers: status.slotConsumers ?? null,
      slotCapacity: status.slotCapacity ?? null,
      contextComposition: status.contextComposition ?? null,
      sessionUsage: status.sessionUsage ?? null,
    });
  } catch {
    // A status read that fails leaves whatever the session already has.
  }
}

/**
 * Seed the session from what the chat store already knows, so a surface has a
 * numerator before any IPC resolves. Never overwrites a live entry — the guard
 * inside is the same "absent means not recomputed" rule as everywhere else.
 */
export function seedSessionContextFromChat(
  sessionId: string | null | undefined,
  tokenCount: number,
  contextSize: number,
  contextMax: number | null | undefined,
): void {
  const normalized = sessionId?.trim();
  if (!normalized) return;
  if (useStore.getState().bySession[normalized]) return;
  const seed = createSessionTokenCountSeed(normalized, tokenCount, contextSize, contextMax);
  if (seed) observeSessionContextPayload(seed);
}

/**
 * A first-paint entry from what the caller already knows, WITHOUT touching the
 * store.
 *
 * Effects do not run during the first render (nor at all under
 * `renderToStaticMarkup`), so a surface whose session has no entry yet would
 * render nothing for a frame. The seeding effect still populates the store;
 * this keeps render pure while giving that first frame the same figures.
 */
export function sessionContextSeedEntry(
  sessionId: string | null | undefined,
  tokenCount: number,
  contextSize: number,
  contextMax: number | null | undefined,
): SessionContextEntry | null {
  const seed = createSessionTokenCountSeed(sessionId, tokenCount, contextSize, contextMax);
  return seed ? { data: mergeTokenCountPayload(null, seed), warningEvents: [] } : null;
}

/** Everything a surface needs to display this session's occupancy: shared
 *  subscription, status seed on mount and on session change, and the entry. */
export function attachSessionContext(sessionId: string | null | undefined): () => void {
  const release = acquireTokenCountSubscription();
  void seedSessionContextFromStatus(sessionId);
  return release;
}

/**
 * Put a reopened session's saved breakdown and usage back.
 *
 * Both are updated during inference and live in memory, so on a fresh
 * process the backend has none to report and `inference_get_status` returns
 * neither — a reopened session showed a correct occupancy headline with
 * nothing underneath explaining it. These are the last values that session
 * measured; they stand until its next turn measures again, and the merge lets
 * a real boundary overwrite them the moment one arrives. Completed indexed
 * turns store retained-context composition, not temporary live-request bytes.
 *
 * Folded through the same guard as everything else, so it cannot invent an
 * entry for a session that has none.
 */
export function restoreSessionContextDetail(
  sessionId: string | null | undefined,
  contextComposition: ContextComposition | null,
  sessionUsage: SessionUsagePayload | null,
): void {
  const normalized = sessionId?.trim();
  if (!normalized) return;
  if (!contextComposition && !sessionUsage) return;
  const existing = useStore.getState().bySession[normalized];
  useStore.setState((state) => ({
    bySession: {
      ...state.bySession,
      [normalized]: {
        data: mergeTokenCountPayload(existing?.data ?? null, {
          ...(existing?.data ?? { current: 0, max: 0, context_size: 0, frontier_cost_usd: 0 }),
          sessionId: normalized,
          contextComposition,
          // A fresh backend status/usage event outranks the saved JSON
          // snapshot. On a reopened session the ledger is authoritative;
          // loading its old sessionUsage must not overwrite that result.
          sessionUsage: existing?.data?.sessionUsage ?? sessionUsage,
        }),
        warningEvents: existing?.warningEvents ?? [],
      },
    },
  }));
}

/** A session that is gone keeps no accounting. */
export function forgetSessionContext(sessionId: string): void {
  useStore.setState((state) => {
    if (!(sessionId in state.bySession)) return state;
    const bySession = { ...state.bySession };
    delete bySession[sessionId];
    return { bySession };
  });
}

export function resetSessionContextStoreForTests(): void {
  useStore.setState({ bySession: {} });
  listenerRefCount = 0;
  unlistenTokenCount?.();
  unlistenTokenCount = null;
  subscribing = null;
}

export const useSessionContextStore = useStore;
