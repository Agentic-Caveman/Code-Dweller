import { create } from "zustand";
import {
  listAgentRuns,
  listenAgentRunsChanged,
  loadAgentRunDetail,
  type AgentRunSession,
} from "../ipc/agentRuns";
import { findChatHistoryStore } from "./chatHistoryStore";
import { useSessionRuntimeStore } from "./sessionRuntimeStore";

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

function bindAgentRunsListener() {
  if (agentRunsListenerBound) return;
  agentRunsListenerBound = true;
  if (!(globalThis as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__) return;
  void listenAgentRunsChanged((payload) => {
    // The event names the parent whose roster changed, so that parent reloads.
    // Comparing it against "the session currently open" meant a run delegated
    // by a background or second-surface session reloaded nothing.
    if (payload.parentSessionId) {
      void useAgentRunStore.getState().load(payload.parentSessionId);
    }
    const owner = findChatHistoryStore(payload.parentSessionId);
    if (owner) void owner.getState().reconcileSession(payload.parentSessionId);
  }).catch(() => {
    agentRunsListenerBound = false;
  });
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
