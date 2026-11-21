import {
  loadSessionTranscriptDelta,
  type SessionMessageFingerprint,
  type SessionTranscriptDeltaMeta,
} from "../ipc/sessions";

/**
 * The renderer side of the bounded session transcript delta.
 *
 * A worker surface reconciles on every `agentRunsChanged`. Re-reading the
 * whole session each time is unbounded — a worker turn can carry hundreds of
 * thousands of reasoning characters. The backend answers with a per-message
 * fingerprint manifest contract instead: the caller sends the revision it last
 * reconciled plus the fingerprints it already holds, and receives only the
 * messages that are new or changed, page-bounded by bytes, each tagged with
 * its position in the full durable transcript.
 *
 * This client owns the renderer's half of that contract:
 *
 *  - a per-session manifest of {id -> fingerprint}, populated ONLY from
 *    backend-returned fingerprints (never computed here — one implementation);
 *  - a page walk whose request manifest and knownRevision stay FIXED from the
 *    walk's start. The backend's cursor indexes into the changed list computed
 *    against the manifest that was SENT, so mutating the manifest mid-walk
 *    shrinks that list under the cursor and silently skips the remaining
 *    records. The manifest is committed to the session state only after the
 *    whole walk succeeds;
 *  - cursor-invalidation recovery: a page that reports `full` restarts the
 *    walk with the walk-start manifest AND the walk-start revision — adopting
 *    the page's fresh revision would short-circuit the backend to an empty
 *    delta and lose everything — so replaying is idempotent and nothing is
 *    lost;
 *  - burst coalescing with NO discarded results: one walk in flight per
 *    session; triggers that arrive during it join it and schedule exactly one
 *    follow-up walk, and EVERY walk's records join the union delivered to all
 *    joiners. A follow-up's records are never committed-to-manifest and
 *    dropped — that would mark persisted updates delivered while no store ever
 *    saw them;
 *  - a fallback verdict when the backend predates the command, so the caller
 *    can use its one bounded full read instead. Any other failure propagates:
 *    the walk committed nothing, so the next event retries the delta instead
 *    of starving future recovery behind a latch.
 */

export interface WorkerTranscriptDeltaEntry {
  message: unknown;
  /** The record's position in the FULL durable transcript. Drives
   * index-anchored weaving on the renderer so a delta subset can never
   * reorder the transcript. */
  index: number;
}

export interface WorkerTranscriptDeltaPage {
  revision: number;
  messages: unknown[];
  /** Parallel to `messages`: durable transcript positions. */
  indexes: number[];
  fingerprints: SessionMessageFingerprint[];
  nextCursor: string | null;
  /** The cursor named a revision that no longer matches the file: the walk
   * restarted from index 0. Merging is idempotent by stable id. */
  full: boolean;
  meta: SessionTranscriptDeltaMeta;
}

export interface WorkerTranscriptDeltaRequest {
  sessionId: string;
  knownRevision: number | null;
  known: SessionMessageFingerprint[];
  cursor: string | null;
  maxBytes: number;
}

export type WorkerTranscriptDeltaFetcher = (
  request: WorkerTranscriptDeltaRequest,
) => Promise<WorkerTranscriptDeltaPage>;

export type WorkerTranscriptDeltaOutcome =
  | {
      kind: "delta";
      /** New or changed records across every walk of this convergence, each
       * with its durable transcript index. */
      entries: WorkerTranscriptDeltaEntry[];
      revision: number;
      meta: SessionTranscriptDeltaMeta;
    }
  | { kind: "unavailable" };

/** Page budget for one delta request. Matches the backend default. */
export const WORKER_TRANSCRIPT_DELTA_MAX_BYTES = 256 * 1024;

/** A cursor that keeps invalidating is a bug, not a loop to spin in. */
const MAX_CURSOR_RESTARTS = 4;

interface SessionDeltaState {
  revision: number | null;
  fingerprints: Map<string, string>;
  running: Promise<WorkerTranscriptDeltaOutcome> | null;
  rerun: boolean;
  unavailable: boolean;
}

export interface WorkerTranscriptDeltaClient {
  converge: (sessionId: string) => Promise<WorkerTranscriptDeltaOutcome>;
  /** Test seam: drop every cached manifest. */
  reset: () => void;
}

export function createWorkerTranscriptDeltaClient(
  fetchDelta: WorkerTranscriptDeltaFetcher,
): WorkerTranscriptDeltaClient {
  const sessions = new Map<string, SessionDeltaState>();

  const stateFor = (sessionId: string): SessionDeltaState => {
    const existing = sessions.get(sessionId);
    if (existing) return existing;
    const created: SessionDeltaState = {
      revision: null,
      fingerprints: new Map(),
      running: null,
      rerun: false,
      unavailable: false,
    };
    sessions.set(sessionId, created);
    return created;
  };

  /**
   * One page walk. Returns the walk's records with their durable indexes.
   *
   * `requestManifest` is frozen at walk start and sent on EVERY page —
   * continuations skip already-delivered records by cursor index, not by a
   * mutated manifest. `commitManifest` accumulates during the walk and is
   * adopted by the session state only after the walk completes.
   */
  const walk = async (
    sessionId: string,
    state: SessionDeltaState,
  ): Promise<{
    entries: WorkerTranscriptDeltaEntry[];
    revision: number;
    meta: SessionTranscriptDeltaMeta;
  }> => {
    const requestManifest = new Map(state.fingerprints);
    const walkStartRevision = state.revision;
    const commitManifest = new Map(requestManifest);
    let revision = walkStartRevision;
    let cursor: string | null = null;
    const collected: WorkerTranscriptDeltaEntry[] = [];
    let meta: SessionTranscriptDeltaMeta | null = null;
    let restarts = 0;
    for (;;) {
      const known: SessionMessageFingerprint[] = [...requestManifest].map(([id, fingerprint]) => ({
        id,
        fingerprint,
      }));
      const page = await fetchDelta({
        sessionId,
        knownRevision: walkStartRevision,
        known,
        cursor,
        maxBytes: WORKER_TRANSCRIPT_DELTA_MAX_BYTES,
      });
      meta = page.meta;
      if (page.full && cursor !== null) {
        // Cursor invalidation: the file moved on between pages. Restart with
        // the walk-start manifest AND the walk-start revision; adopting the
        // page's fresh revision here would short-circuit the backend to an
        // empty delta on the next page.
        restarts += 1;
        if (restarts > MAX_CURSOR_RESTARTS) {
          throw new Error("session transcript delta cursor kept invalidating");
        }
        cursor = null;
        collected.length = 0;
        commitManifest.clear();
        for (const [id, fingerprint] of requestManifest) commitManifest.set(id, fingerprint);
        continue;
      }
      if (page.indexes.length !== page.messages.length) {
        throw new Error("session transcript delta page indexes/messages mismatch");
      }
      revision = page.revision;
      for (const fingerprint of page.fingerprints) {
        commitManifest.set(fingerprint.id, fingerprint.fingerprint);
      }
      page.messages.forEach((message, index) => {
        collected.push({ message, index: page.indexes[index] });
      });
      if (!page.nextCursor) break;
      cursor = page.nextCursor;
    }
    if (!meta) throw new Error("session transcript delta walk produced no page");
    // Commit only after a complete successful walk.
    state.revision = revision;
    state.fingerprints = commitManifest;
    return { entries: collected, revision, meta };
  };

  /**
   * Drain every walk this convergence owes, delivering the UNION of their
   * records to every joiner. A trigger that arrives mid-walk schedules one
   * follow-up walk; its records land in the same union — never silently
   * committed to the manifest and dropped.
   */
  const drain = async (
    sessionId: string,
    state: SessionDeltaState,
  ): Promise<WorkerTranscriptDeltaOutcome> => {
    const collected: WorkerTranscriptDeltaEntry[] = [];
    let revision = state.revision;
    let meta: SessionTranscriptDeltaMeta | null = null;
    for (;;) {
      state.rerun = false;
      const result = await walk(sessionId, state);
      collected.push(...result.entries);
      revision = result.revision;
      meta = result.meta;
      if (!state.rerun) break;
    }
    return {
      kind: "delta",
      entries: collected,
      revision,
      meta: meta as SessionTranscriptDeltaMeta,
    };
  };

  const converge = (sessionId: string): Promise<WorkerTranscriptDeltaOutcome> => {
    const state = stateFor(sessionId);
    if (state.unavailable) return Promise.resolve({ kind: "unavailable" });
    if (state.running) {
      // Burst coalescing: join the in-flight drain; the drain's loop walks
      // again for this trigger and the union covers it.
      state.rerun = true;
      return state.running;
    }
    const run = drain(sessionId, state)
      .catch((error) => {
        // A backend that predates the delta command is permanent for this
        // session's lifetime; anything else is transient — the walk committed
        // nothing, so it propagates and the next event retries the delta.
        const text = error instanceof Error ? error.message : String(error);
        if (text.includes("load_session_transcript_delta")) {
          state.unavailable = true;
          return { kind: "unavailable" } as WorkerTranscriptDeltaOutcome;
        }
        throw error;
      })
      .finally(() => {
        state.running = null;
      });
    state.running = run;
    return run;
  };

  return {
    converge,
    reset: () => {
      sessions.clear();
    },
  };
}

/** The app-wide delta client over the real IPC command. */
export const workerTranscriptDeltaClient = createWorkerTranscriptDeltaClient(
  (request) => loadSessionTranscriptDelta(request),
);
