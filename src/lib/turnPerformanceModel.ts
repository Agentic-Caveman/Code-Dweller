// ---------------------------------------------------------------------------
// turnPerformanceModel — the per-assistant-turn performance footer.
//
// Each completed assistant turn displays one compact row, conceptually:
//
//   102 rounds | Model 21m25s · Tools 2m6s | TTFT 4s | 90 tok/s
//
// The figures and their authority (canonical model-step semantics):
//
// - ROUNDS: completed model steps of this turn — every completed provider
//   request within the turn increments it exactly once (backend-measured).
//   The row already belongs to one turn, so "1 turn" is never shown.
//
// - MODEL: Σ (stepCompleted − stepStarted) — TTFT + decode per step,
//   backend-measured. Never tool execution between steps.
//
// - TOOLS: wall-clock union of tool-execution batches (backend-measured as
//   ONE interval per batch, so concurrent tools never multiply elapsed time:
//   five parallel 30s tools read 30s, not 150s).
//
// - TTFT: mean time-to-first-token across the steps that streamed a token —
//   Σ TTFT / steps-with-a-sample, never fabricated for tokenless steps.
//
// - TOK/S: aggregate decode throughput — canonical aggregate
//   Σ outputTokens / (Σ decodeMs / 1000). The denominator is the sum of the
//   steps' decode windows (firstToken → completed per step, or the runtime's
//   own decode timing), so tool execution and inter-round gaps never dilute
//   it. A two-round turn with 5s + 5s decode and 900 output tokens reads
//   90 tok/s — not the ~20 that a whole-turn firstToken→lastToken span
//   would produce. Output tokens are provider/runtime-authoritative; the
//   character estimate is only the last fallback when none exists.
//
// Segments whose authority has no data are omitted, never shown as zeros.
// ---------------------------------------------------------------------------

import type { TurnPerformance } from "../ipc/inference";

export interface TurnPerformanceFooter {
  rounds: number;
  modelMs: number;
  toolsMs: number;
  ttftMs?: number | null;
  tokensPerSecond?: number | null;
  outputTokens?: number | null;
}

/**
 * Canonical throughput formatting: integers at 10 tok/s and above, one
 * decimal below — so 90.4 -> "90", 10.2 -> "10", 9.84 -> "9.8", 7.56 -> "7.6".
 */
export function formatTokensPerSecond(tps: number): string {
  // Non-finite (e.g. a 0/0 fallback) clamps to zero rather than rendering NaN.
  const clamped = Number.isFinite(tps) ? Math.max(0, tps) : 0;
  return clamped >= 10
    ? String(Math.round(clamped))
    : String(Math.round(clamped * 10) / 10);
}

/**
 * Canonical duration formatting: below a minute, one decimal precision
 * (2.64s -> "2.6s", 58.74s -> "58.7s"); at a minute and above, rounded whole
 * seconds as XmYs (85s -> "1m25s"). Hours keep the compact h/m form.
 */
export function formatTurnDuration(ms: number): string {
  const totalSeconds = Math.max(0, ms / 1_000);
  if (totalSeconds < 60) {
    const rounded = Math.round(totalSeconds * 10) / 10;
    return `${rounded % 1 === 0 ? String(Math.round(rounded)) : rounded.toFixed(1)}s`;
  }
  const wholeSeconds = Math.round(totalSeconds);
  const hours = Math.floor(wholeSeconds / 3_600);
  const minutes = Math.floor((wholeSeconds % 3_600) / 60);
  const seconds = wholeSeconds % 60;
  if (hours > 0) return `${hours}h${minutes}m`;
  if (minutes > 0) return `${minutes}m${seconds}s`;
  return `${seconds}s`;
}

/** Whole footers only: a turn whose backend recorded no rounds (e.g. a turn
 *  that failed before any model step completed) has nothing to report. */
export function turnPerformanceFooter(
  performance: TurnPerformance | null | undefined,
  extras?: { tokensPerSecond?: number | null; outputTokens?: number | null },
): TurnPerformanceFooter | null {
  if (!performance || !(performance.rounds > 0)) return null;
  // Output-token authority: the backend's per-step provider/runtime counts
  // first; the tracker's reading (which may be a character estimate) only
  // when the backend recorded none.
  const outputTokens =
    performance.outputTokens > 0 ? performance.outputTokens : extras?.outputTokens ?? 0;
  // Canonical decode throughput over the per-step decode windows. Only when
  // the backend recorded no decode windows (e.g. legacy payload) does the
  // tracker's own rate stand in.
  const tokensPerSecond =
    performance.decodeMs > 0 && outputTokens > 0
      ? outputTokens / (performance.decodeMs / 1_000)
      : extras?.tokensPerSecond ?? null;
  return {
    rounds: performance.rounds,
    modelMs: Math.max(0, performance.modelWaitMs || 0),
    toolsMs: Math.max(0, performance.toolPhaseMs || 0),
    ttftMs:
      performance.ttftMs != null && performance.ttftMs > 0 ? performance.ttftMs : null,
    tokensPerSecond,
    outputTokens,
  };
}

/**
 * The same figures over a WHOLE SESSION.
 *
 * Aggregated from the underlying measurements, never from the per-turn
 * footers: a mean of per-turn means silently reweights every turn to equal
 * size, so a one-round turn would count as much as a hundred-round one. Both
 * derived figures therefore keep their own numerator and denominator —
 *
 *   TTFT avg = Σ ttftTotalMs / Σ ttftSamples      (never a mean of means)
 *   tok/s    = Σ outputTokens / (Σ decodeMs / 1000)   (never a mean of rates)
 *
 * — which is the same canonical arithmetic the per-turn footer uses, just with
 * the sums taken one level up. Turns recorded before the TTFT sample fields
 * existed carry zero samples and contribute nothing rather than distorting the
 * mean. Because the input is the persisted per-turn performance of each
 * message, this survives a restart for free: no second accumulator to keep in
 * step, and no way for it to drift from the turns it summarizes.
 */
export function sessionPerformanceAggregate(
  turns: readonly (TurnPerformance | null | undefined)[],
): TurnPerformanceFooter | null {
  let rounds = 0;
  let modelMs = 0;
  let toolsMs = 0;
  let ttftTotalMs = 0;
  let ttftSamples = 0;
  let decodeMs = 0;
  let decodedTokens = 0;
  let outputTokens = 0;

  for (const turn of turns) {
    if (!turn || !(turn.rounds > 0)) continue;
    rounds += turn.rounds;
    modelMs += Math.max(0, turn.modelWaitMs || 0);
    toolsMs += Math.max(0, turn.toolPhaseMs || 0);
    outputTokens += Math.max(0, turn.outputTokens || 0);
    // Numerator and denominator move together, or neither moves. A turn whose
    // decode window was never measured — a transport that recorded no
    // first-token stamp, or a turn persisted before it did — still has output
    // tokens, and counting those against everyone else's decode time inflates
    // the rate for the whole session. Same rule as TTFT below.
    const turnDecodeMs = Math.max(0, turn.decodeMs || 0);
    if (turnDecodeMs > 0) {
      decodeMs += turnDecodeMs;
      decodedTokens += Math.max(0, turn.outputTokens || 0);
    }
    const samples = Math.max(0, turn.ttftSamples || 0);
    if (samples > 0) {
      ttftSamples += samples;
      ttftTotalMs += Math.max(0, turn.ttftTotalMs || 0);
    }
  }

  if (rounds <= 0) return null;
  return {
    rounds,
    modelMs,
    toolsMs,
    ttftMs: ttftSamples > 0 ? ttftTotalMs / ttftSamples : null,
    tokensPerSecond:
      decodeMs > 0 && decodedTokens > 0 ? decodedTokens / (decodeMs / 1_000) : null,
    outputTokens,
  };
}

/** The one-line footer. Segments with no authority are omitted; the round
 *  count is the only mandatory segment. */
export function formatTurnPerformanceFooter(footer: TurnPerformanceFooter): string {
  const segments: string[] = [`${footer.rounds} round${footer.rounds === 1 ? "" : "s"}`];
  if (footer.modelMs > 0 || footer.toolsMs > 0) {
    const buckets: string[] = [];
    if (footer.modelMs > 0) buckets.push(`Model ${formatTurnDuration(footer.modelMs)}`);
    if (footer.toolsMs > 0) buckets.push(`Tools ${formatTurnDuration(footer.toolsMs)}`);
    if (buckets.length > 0) segments.push(buckets.join(" · "));
  }
  if (footer.ttftMs != null) segments.push(`TTFT avg ${formatTurnDuration(footer.ttftMs)}`);
  if (footer.tokensPerSecond != null && footer.tokensPerSecond > 0) {
    segments.push(`${formatTokensPerSecond(footer.tokensPerSecond)} tok/s`);
  }
  return segments.join(" | ");
}
