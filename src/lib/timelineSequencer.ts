// ---------------------------------------------------------------------------
// timelineSequencer (TIMELINE-ORDER-001)
//
// Backend stamps a per-run, contiguous `seq` on every timeline-relevant event
// across BOTH the inference-token and execution-event channels. Those channels
// can be delivered to the webview out of cross-channel order, so this module
// re-orders work per run id before it runs: a submitted action is held until
// every lower-seq action for the same run has run.
//
// It is deliberately content-agnostic — callers pass a `run` closure (append a
// token, ingest a tool event, …). That keeps ordering logic in one tested place
// and lets the token path and the tool path share a single ordered queue per
// run, which is what guarantees pre-tool prose is applied before the
// ToolCallStarted that should flush it.
// ---------------------------------------------------------------------------

interface RunState {
  nextSeq: number;
  buffer: Map<number, () => void>;
  gapTimer: ReturnType<typeof setTimeout> | null;
}

const runs = new Map<string, RunState>();

function drain(state: RunState): void {
  while (state.buffer.has(state.nextSeq)) {
    const run = state.buffer.get(state.nextSeq)!;
    state.buffer.delete(state.nextSeq);
    state.nextSeq += 1;
    run();
  }
}

function forceAdvance(runId: string): void {
  const state = runs.get(runId);
  if (!state || state.buffer.size === 0) return;
  if (state.gapTimer) {
    clearTimeout(state.gapTimer);
    state.gapTimer = null;
  }
  // Skip the missing seq and resume from the lowest buffered one.
  state.nextSeq = Math.min(...state.buffer.keys());
  drain(state);
}

function scheduleGapAdvance(runId: string, state: RunState): void {
  if (state.gapTimer || state.buffer.size === 0) return;
  state.gapTimer = setTimeout(() => {
    const latest = runs.get(runId);
    if (!latest) return;
    latest.gapTimer = null;
    forceAdvance(runId);
    if (latest.buffer.size > 0) scheduleGapAdvance(runId, latest);
  }, 0);
}

/**
 * Run `action` in per-run seq order.
 *
 * - `seq` undefined/non-finite → run immediately (backward compatible with any
 *   event the backend has not stamped).
 * - `seq` below what has already run → stale/duplicate; run immediately and let
 *   the downstream guard (e.g. the reducer's seq guard) decide.
 * - otherwise buffer and drain only when all earlier seqs have run.
 */
export function submitOrdered(runId: string, seq: number | undefined, action: () => void): void {
  if (seq === undefined || !Number.isFinite(seq)) {
    action();
    return;
  }
  let state = runs.get(runId);
  if (!state) {
    // The backend per-run counter is contiguous starting at 1, so a new run
    // expects seq 1 first — NOT whatever seq happened to arrive first. This is
    // what makes an early-delivered tool event wait for its preceding tokens.
    state = { nextSeq: 1, buffer: new Map(), gapTimer: null };
    runs.set(runId, state);
  }
  if (seq < state.nextSeq) {
    action();
    return;
  }
  state.buffer.set(seq, action);
  drain(state);
  scheduleGapAdvance(runId, state);
}

/** Flush all buffered work immediately and clear state (tests / teardown). */
export function resetTimelineSequencer(): void {
  for (const state of runs.values()) {
    if (state.gapTimer) clearTimeout(state.gapTimer);
  }
  runs.clear();
}

/** Force any pending buffered actions for a run to run now and clear its state. */
export function flushTimelineRun(runId: string): void {
  const state = runs.get(runId);
  if (!state) return;
  if (state.gapTimer) {
    clearTimeout(state.gapTimer);
    state.gapTimer = null;
  }
  while (state.buffer.size > 0) {
    forceAdvance(runId);
  }
  runs.delete(runId);
}
