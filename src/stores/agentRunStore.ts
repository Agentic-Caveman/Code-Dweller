import { create } from "zustand";
import {
  listAgentRuns,
  listenAgentRunsChanged,
  loadAgentRunDetail,
  type AgentRunSession,
} from "../ipc/agentRuns";
import { findChatHistoryStore } from "./chatHistoryStore";
import { useSessionRuntimeStore } from "./sessionRuntimeStore";
import { convergeWorkerTranscript } from "../lib/workerTranscriptReconciliation";

/** Statuses in which a run's `activeRequestId` names a request that is live. */
const RUN_IS_INFERRING = new Set(["working", "correcting"]);

/**
 * Tell the runtime store which request owns each run session's foreground.
 *
 * A delegated run streams from the backend, so nothing in the frontend's own
 * stream lifecycle ever registered it — and the `tokenCount` attribution guard
 * admits a payload only when its request is one of that session's foreground
 * runs. A run pane therefore rejected every live event about its own run and
 * showed a frozen meter until the turn ended.
 *
 * The roster is where the frontend learns this, and it reloads on every
 * `agentRunsChanged`, so projecting it here keeps the two in step by
 * construction rather than by a second subscription that could drift.
 */
function projectRunsToRuntime(runs: AgentRunSession[]): void {
  const runtime = useSessionRuntimeStore.getState();
  for (const session of runs) {
    const { run } = session;
    const requestId = RUN_IS_INFERRING.has(run.status) ? run.activeRequestId ?? null : null;
    runtime.adoptDelegatedRun(session.sessionId, requestId, run.activeAssistantMessageId ?? null);
  }
}

let agentRunsListenerBound = false;

/**
 * Reconcile every registered worker transcript store under this parent.
 *
 * A run session is a chat session of its own, with its own transcript store —
 * reconciling only the parent left a worker pane converging on the parent's
 * transcript while its OWN durable transcript (the one it renders) drifted.
 * The event carries only the parent id, so the run ids come from the roster;
 * `reconcileSession` refuses a foreign session id, so a stale or mismatched
 * registration cannot pour one run's transcript into another's store.
 */
function reconcileWorkerTranscripts(parentSessionId: string): void {
  for (const session of agentRunsFor(useAgentRunStore.getState(), parentSessionId)) {
    const workerStore = findChatHistoryStore(session.sessionId);
    // The bounded delta convergence, not the store's full-read reconcile: a
    // worker transcript can carry hundreds of thousands of reasoning
    // characters, and this runs on every roster event.
    if (workerStore) void convergeWorkerTranscript(workerStore, session.sessionId);
  }
}

function bindAgentRunsListener() {
  if (agentRunsListenerBound) return;
  agentRunsListenerBound = true;
  if (!(globalThis as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__) return;
  void listenAgentRunsChanged((payload) => {
    // The event names the parent whose roster changed, so that parent reloads.
    // Comparing it against "the session currently open" meant a run delegated
    // by a background or second-surface session reloaded nothing.
    if (payload.parentSessionId) {
      const parentSessionId = payload.parentSessionId;
      const owner = findChatHistoryStore(parentSessionId);
      if (owner) void owner.getState().reconcileSession(parentSessionId);
      // ONE roster read per event serves both consumers: the reload keeps the
      // parent's roster fresh, and the worker's own transcript converges once
      // that read names its runs — the run ids are only authoritative after it.
      void useAgentRunStore
        .getState()
        .load(parentSessionId)
        .catch(() => undefined)
        .then(() => reconcileWorkerTranscripts(parentSessionId));
    }
  }).catch(() => {
    agentRunsListenerBound = false;
  });
}

/** Test seam: the agentRunsChanged listener binds once per process, so a test
 * that clears its mock handler registry cannot receive events again. Reset the
 * flag so the next `load` re-arms the listener against the fresh registry. */
export function rebindAgentRunsListenerForTests(): void {
  agentRunsListenerBound = false;
}

/** One parent session's delegated runs. */
export interface AgentRunRoster {
  runs: AgentRunSession[];
  loading: boolean;
  lastError: string | null;
}

/**
 * Every parent session's run roster, keyed by parent session id.
 *
 * A genuine cross-session registry: two parent sessions can render their run
 * surfaces at once, and the roster panel answers about a parent other than the
 * one on screen. It is keyed rather than instanced for that reason.
 *
 * It used to be flat — one `runs` list, one `parentSessionId`, one `loading`
 * and one `lastError` for the whole app — so `load(B)` overwrote A's roster and
 * A's surface silently started showing B's runs.
 */
interface AgentRunSlice {
  rostersBySession: Record<string, AgentRunRoster>;
  load: (parentSessionId: string) => Promise<void>;
  /** Hydrate one visible run's depth-gated detail (including validation). */
  loadDetail: (parentSessionId: string, runId: string) => Promise<void>;
  /** Drop a deleted parent's roster. */
  forgetSession: (sessionId: string) => void;
}

const EMPTY_ROSTER: AgentRunRoster = { runs: [], loading: false, lastError: null };

/** This parent session's roster. Stable identity when it has none. */
export function agentRunRosterFor(
  state: Pick<AgentRunSlice, "rostersBySession">,
  parentSessionId: string | null,
): AgentRunRoster {
  if (!parentSessionId) return EMPTY_ROSTER;
  return state.rostersBySession[parentSessionId] ?? EMPTY_ROSTER;
}

/** This parent session's runs. Stable identity when it has none. */
export function agentRunsFor(
  state: Pick<AgentRunSlice, "rostersBySession">,
  parentSessionId: string | null,
): AgentRunSession[] {
  return agentRunRosterFor(state, parentSessionId).runs;
}

/**
 * Resolve restored child-owned panel identities without ever treating the
 * unresolved run id as a parent roster id. Callers supply only parent sessions
 * already proven to be Main Agents (mounted Main surfaces or persisted Main
 * metadata). Each candidate roster is loaded in turn until every requested run
 * is found or the bounded candidate list is exhausted.
 */
export async function resolveRunOwnersFromMainRosters(
  runSessionIds: Iterable<string>,
  mainParentSessionIds: Iterable<string>,
): Promise<Map<string, AgentRunSession>> {
  const remaining = new Set(
    [...runSessionIds]
      .map((id) => id.trim())
      .filter(Boolean),
  );
  const resolved = new Map<string, AgentRunSession>();
  if (remaining.size === 0) return resolved;

  const capture = (runs: AgentRunSession[]) => {
    for (const session of runs) {
      if (!remaining.has(session.sessionId)) continue;
      resolved.set(session.sessionId, session);
      remaining.delete(session.sessionId);
    }
  };

  const candidates = [...new Set(
    [...mainParentSessionIds]
      .map((id) => id.trim())
      .filter(Boolean),
  )];
  const currentRosters = useAgentRunStore.getState().rostersBySession;
  for (const parentSessionId of candidates) {
    const roster = currentRosters[parentSessionId];
    if (!roster) continue;
    capture(roster.runs);
    if (remaining.size === 0) return resolved;
  }

  for (const parentSessionId of candidates) {
    if (remaining.size === 0) break;
    // Owner discovery must never refresh the same roster repeatedly. A load
    // patches this bucket *before* its IPC begins; subsequent render effects
    // must neither start a duplicate in-flight read nor retry a negative
    // result forever. Actual agent-run changes refresh through the event.
    if (useAgentRunStore.getState().rostersBySession[parentSessionId]) continue;
    await useAgentRunStore.getState().load(parentSessionId);
    capture(agentRunsFor(useAgentRunStore.getState(), parentSessionId));
  }
  return resolved;
}

function describe(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

function sameAgentRuns(left: AgentRunSession[], right: AgentRunSession[]): boolean {
  if (left.length !== right.length) return false;
  return left.every((session, index) => {
    const other = right[index];
    return other?.sessionId === session.sessionId
      && JSON.stringify(other.run) === JSON.stringify(session.run);
  });
}

export const useAgentRunStore = create<AgentRunSlice>((set, get) => ({
  rostersBySession: {},

  forgetSession: (sessionId) =>
    set((state) => {
      const rostersBySession = { ...state.rostersBySession };
      delete rostersBySession[sessionId];
      return { rostersBySession };
    }),

  async loadDetail(parentSessionId, runId) {
    if (!parentSessionId || !runId) return;
    const detail = await loadAgentRunDetail(runId, parentSessionId);
    set((state) => {
      const roster = state.rostersBySession[parentSessionId];
      if (!roster) return state;
      let changed = false;
      const runs = roster.runs.map((session) => {
        if (session.sessionId !== runId) return session;
        changed = true;
        return {
          ...session,
          run: {
            ...session.run,
            detail,
          },
        };
      });
      if (!changed) return state;
      return {
        rostersBySession: {
          ...state.rostersBySession,
          [parentSessionId]: { ...roster, runs },
        },
      };
    });
  },

  async load(parentSessionId) {
    bindAgentRunsListener();
    if (!parentSessionId) return;
    const patch = (roster: Partial<AgentRunRoster>) =>
      set((state) => ({
        rostersBySession: {
          ...state.rostersBySession,
          [parentSessionId]: {
            ...(state.rostersBySession[parentSessionId] ?? EMPTY_ROSTER),
            ...roster,
          },
        },
      }));

    patch({ loading: true, lastError: null });
    try {
      const runs = await listAgentRuns(parentSessionId);
      projectRunsToRuntime(runs);
      // Only this parent's bucket is written, so a slow load for A landing
      // after a fast load for B cannot replace B's roster.
      const current = agentRunsFor(get(), parentSessionId);
      // A visible run may already have its depth-gated detail hydrated. The
      // roster intentionally omits validation for hot-path cost, so remember
      // which current rows need a fresh deep projection after this roster
      // refresh rather than silently dropping validation from an open panel.
      const hydrateAgain = current
        .filter((session) => session.run.detail?.validation !== undefined)
        .map((session) => session.sessionId);
      patch({ runs: sameAgentRuns(current, runs) ? current : runs, loading: false, lastError: null });
      if (hydrateAgain.length > 0) {
        await Promise.allSettled(
          hydrateAgain.map((runId) => get().loadDetail(parentSessionId, runId)),
        );
      }
    } catch (error) {
      patch({ loading: false, lastError: describe(error) });
    }
  },
}));
