import { describe, expect, test } from "bun:test";
import type { TurnPerformance } from "../ipc/inference";
import {
  formatTurnPerformanceFooter,
  sessionPerformanceAggregate,
  turnPerformanceFooter,
} from "./turnPerformanceModel";

/**
 * E. SESSION-WIDE PERFORMANCE.
 *
 * The same figures as the turn footer, over a whole session. The failure mode
 * this guards is arithmetic, not plumbing: averaging per-turn means reweights
 * every turn to equal size, so one round counts as much as a hundred. Both
 * derived figures keep their own numerator and denominator instead.
 */

function turn(overrides: Partial<TurnPerformance> = {}): TurnPerformance {
  return {
    rounds: 1,
    modelWaitMs: 1_000,
    toolPhaseMs: 0,
    ttftMs: null,
    ttftTotalMs: 0,
    ttftSamples: 0,
    decodeMs: 1_000,
    outputTokens: 100,
    ...overrides,
  };
}

describe("session performance aggregates the measurements, not the footers", () => {
  test("rounds, model and tools are plain sums across turns", () => {
    const footer = sessionPerformanceAggregate([
      turn({ rounds: 100, modelWaitMs: 1_260_000, toolPhaseMs: 120_000 }),
      turn({ rounds: 2, modelWaitMs: 25_000, toolPhaseMs: 6_000 }),
    ]);
    expect(footer?.rounds).toBe(102);
    expect(footer?.modelMs).toBe(1_285_000);
    expect(footer?.toolsMs).toBe(126_000);
    expect(formatTurnPerformanceFooter(footer!)).toContain("102 rounds");
    expect(formatTurnPerformanceFooter(footer!)).toContain("Model 21m25s");
    expect(formatTurnPerformanceFooter(footer!)).toContain("Tools 2m6s");
  });

  test("TTFT uses total samples, never a mean of per-turn means", () => {
    // 99 samples at 1,000ms and 1 sample at 100,000ms.
    //   correct:            (99·1000 + 100000) / 100 = 1,990ms
    //   mean-of-means:      (1000 + 100000) / 2      = 50,500ms
    const heavy = turn({ rounds: 99, ttftMs: 1_000, ttftTotalMs: 99_000, ttftSamples: 99 });
    const light = turn({ rounds: 1, ttftMs: 100_000, ttftTotalMs: 100_000, ttftSamples: 1 });

    const footer = sessionPerformanceAggregate([heavy, light]);
    expect(footer?.ttftMs).toBe(1_990);

    const meanOfMeans = ((heavy.ttftMs ?? 0) + (light.ttftMs ?? 0)) / 2;
    expect(footer?.ttftMs).not.toBe(meanOfMeans);
  });

  test("tok/s uses total decode tokens over total decode ms, never a mean of rates", () => {
    // 9,000 tokens over 90,000ms (100 tok/s) and 10 tokens over 10ms (1000 tok/s).
    //   correct:        9010 / 90.01s = 100.1 tok/s
    //   mean-of-rates:  (100 + 1000) / 2 = 550 tok/s
    const bulk = turn({ rounds: 50, decodeMs: 90_000, outputTokens: 9_000 });
    const blip = turn({ rounds: 1, decodeMs: 10, outputTokens: 10 });

    const footer = sessionPerformanceAggregate([bulk, blip]);
    expect(footer?.tokensPerSecond).toBeCloseTo(9_010 / 90.01, 3);
    expect(formatTurnPerformanceFooter(footer!)).toContain("100 tok/s");
    expect(footer?.tokensPerSecond).not.toBeCloseTo(550, 0);
  });

  test("turns with no TTFT sample contribute nothing to the mean", () => {
    // A tokenless turn must not drag the mean toward zero.
    const withSample = turn({ rounds: 3, ttftMs: 4_000, ttftTotalMs: 12_000, ttftSamples: 3 });
    const tokenless = turn({ rounds: 2, ttftMs: null, ttftTotalMs: 0, ttftSamples: 0 });
    expect(sessionPerformanceAggregate([withSample, tokenless])?.ttftMs).toBe(4_000);
  });

  test("legacy turns without the sample fields are counted but never distort TTFT", () => {
    // A turn persisted before ttftTotalMs/ttftSamples existed: its rounds and
    // decode still count, its TTFT cannot be reconstructed and is not guessed.
    const legacy = { rounds: 4, modelWaitMs: 8_000, toolPhaseMs: 1_000, decodeMs: 4_000, outputTokens: 400 } as TurnPerformance;
    const modern = turn({ rounds: 1, ttftMs: 2_000, ttftTotalMs: 2_000, ttftSamples: 1 });
    const footer = sessionPerformanceAggregate([legacy, modern]);
    expect(footer?.rounds).toBe(5);
    expect(footer?.ttftMs).toBe(2_000);
  });

  test("a turn whose decode was never measured contributes no tok/s numerator", () => {
    // The ChatGPT/xAI lane recorded no first-token stamp, so its steps had no
    // decode window — and its output tokens counted against everyone else's
    // decode time would inflate the whole session's rate.
    const measured = turn({ rounds: 1, decodeMs: 10_000, outputTokens: 1_000 });
    const unmeasured = turn({ rounds: 1, decodeMs: 0, outputTokens: 5_000 });

    const footer = sessionPerformanceAggregate([measured, unmeasured]);
    expect(footer?.tokensPerSecond).toBe(100);
    // Not 600, which is what pairing 6,000 tokens with 10s of decode gives.
    expect(footer?.tokensPerSecond).not.toBe(600);
    // The tokens still count as output; only the RATE excludes them.
    expect(footer?.outputTokens).toBe(6_000);
    expect(footer?.rounds).toBe(2);
  });

  test("empty, null and zero-round turns produce no session footer", () => {
    expect(sessionPerformanceAggregate([])).toBeNull();
    expect(sessionPerformanceAggregate([null, undefined])).toBeNull();
    expect(sessionPerformanceAggregate([turn({ rounds: 0 })])).toBeNull();
  });

  test("a single turn's session aggregate matches that turn's own footer", () => {
    const only = turn({
      rounds: 7,
      modelWaitMs: 61_000,
      toolPhaseMs: 12_500,
      ttftMs: 3_100,
      ttftTotalMs: 21_700,
      ttftSamples: 7,
      decodeMs: 39_000,
      outputTokens: 3_510,
    });
    const session = sessionPerformanceAggregate([only]);
    const single = turnPerformanceFooter(only);
    expect(session?.rounds).toBe(single?.rounds);
    expect(session?.modelMs).toBe(single?.modelMs);
    expect(session?.toolsMs).toBe(single?.toolsMs);
    expect(session?.tokensPerSecond).toBeCloseTo(single?.tokensPerSecond ?? 0, 6);
    // 21,700 / 7 = 3,100 — the same value the backend's own per-turn mean gave.
    expect(session?.ttftMs).toBe(3_100);
  });

  test("the whole session line reads like the turn line", () => {
    const footer = sessionPerformanceAggregate([
      turn({
        rounds: 102,
        modelWaitMs: 1_285_000,
        toolPhaseMs: 126_000,
        ttftMs: 4_000,
        ttftTotalMs: 408_000,
        ttftSamples: 102,
        decodeMs: 204_000,
        outputTokens: 18_402,
      }),
    ]);
    expect(formatTurnPerformanceFooter(footer!)).toBe(
      "102 rounds | Model 21m25s · Tools 2m6s | TTFT avg 4s | 90 tok/s",
    );
  });
});
