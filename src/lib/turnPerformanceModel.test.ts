import { describe, expect, test } from "bun:test";
import type { TurnPerformance } from "../ipc/inference";
import {
  formatTokensPerSecond,
  formatTurnDuration,
  formatTurnPerformanceFooter,
  turnPerformanceFooter,
} from "./turnPerformanceModel";

function performance(overrides: Partial<TurnPerformance>): TurnPerformance {
  return {
    rounds: 1,
    modelWaitMs: 0,
    toolPhaseMs: 0,
    decodeMs: 0,
    outputTokens: 0,
    ...overrides,
  };
}

describe("per-turn performance footer", () => {
  test("renders the full line: rounds | Model · Tools | TTFT | tok/s", () => {
    const footer = turnPerformanceFooter(
      performance({
        rounds: 102,
        modelWaitMs: 21 * 60 * 1000 + 25 * 1000,
        toolPhaseMs: 2 * 60 * 1000 + 6 * 1000,
        ttftMs: 4_000,
        decodeMs: 44 * 1000,
        outputTokens: 3_960,
      }),
    );
    expect(footer).not.toBeNull();
    expect(formatTurnPerformanceFooter(footer!)).toBe(
      "102 rounds | Model 21m25s · Tools 2m6s | TTFT avg 4s | 90 tok/s",
    );
  });

  test("counts rounds, never turns", () => {
    const footer = turnPerformanceFooter(performance({ rounds: 1, modelWaitMs: 900, decodeMs: 1_000, outputTokens: 40 }));
    expect(formatTurnPerformanceFooter(footer!)).toBe("1 round | Model 0.9s | 40 tok/s");
    const multi = turnPerformanceFooter(performance({ rounds: 7, modelWaitMs: 900 }));
    expect(formatTurnPerformanceFooter(multi!)).toContain("7 rounds");
  });

  test("parallel tools do not inflate the visible Tools wall-clock", () => {
    // The backend measures the whole tool batch as ONE wall-clock interval.
    // Five tools executing concurrently for 30s arrive as 30s — a sum of the
    // five 30s durations (2m30s) would be wrong and is not representable from
    // this payload because per-operation durations are never reported.
    const footer = turnPerformanceFooter(
      performance({ rounds: 2, modelWaitMs: 5_000, toolPhaseMs: 30_000, decodeMs: 5_000, outputTokens: 100 }),
    );
    expect(formatTurnPerformanceFooter(footer!)).toBe(
      "2 rounds | Model 5s · Tools 30s | 20 tok/s",
    );
  });

  test("omits segments whose authority has no data", () => {
    const footer = turnPerformanceFooter(
      performance({ rounds: 3, modelWaitMs: 12_000, toolPhaseMs: 0, ttftMs: null, decodeMs: 0, outputTokens: 0 }),
      { tokensPerSecond: null },
    );
    expect(formatTurnPerformanceFooter(footer!)).toBe("3 rounds | Model 12s");
  });

  test("returns null when the backend recorded no completed rounds", () => {
    expect(turnPerformanceFooter(null)).toBeNull();
    expect(turnPerformanceFooter(performance({ rounds: 0 }))).toBeNull();
  });

  test("tok/s comes from the canonical per-step decode aggregate", () => {
    // 900 output tokens over 10s of summed decode windows = 90 tok/s — the
    // backend's authoritative per-step aggregate, not a whole-turn span.
    const footer = turnPerformanceFooter(
      performance({ rounds: 2, modelWaitMs: 17_000, decodeMs: 10_000, outputTokens: 900 }),
    );
    expect(footer!.tokensPerSecond).toBeCloseTo(90, 0);
    expect(formatTurnPerformanceFooter(footer!)).toContain("90 tok/s");
  });

  test("token authority: backend counts first, tracker estimate only as fallback", () => {
    // No authoritative output recorded -> the tracker's reading stands in,
    // still divided by the backend decode windows.
    const footer = turnPerformanceFooter(
      performance({ rounds: 1, modelWaitMs: 6_000, decodeMs: 4_000, outputTokens: 0 }),
      { outputTokens: 80, tokensPerSecond: 999 },
    );
    expect(footer!.outputTokens).toBe(80);
    expect(footer!.tokensPerSecond).toBeCloseTo(20, 0);
    // A legacy payload without backend decode keeps the tracker's rate.
    const legacy = turnPerformanceFooter(
      performance({ rounds: 1, modelWaitMs: 6_000, decodeMs: 0, outputTokens: 0 }),
      { outputTokens: 80, tokensPerSecond: 12.4 },
    );
    expect(legacy!.tokensPerSecond).toBe(12.4);
  });
});

describe("canonical duration formatting", () => {
  test("below a minute: one decimal precision", () => {
    expect(formatTurnDuration(2_640)).toBe("2.6s");
    expect(formatTurnDuration(58_740)).toBe("58.7s");
  });

  test("at a minute and above: rounded whole seconds as XmYs", () => {
    expect(formatTurnDuration(85_000)).toBe("1m25s");
    expect(formatTurnDuration(1_285_000)).toBe("21m25s");
  });

  test("whole seconds below a minute render without a decimal", () => {
    expect(formatTurnDuration(4_000)).toBe("4s");
    expect(formatTurnDuration(9_000)).toBe("9s");
  });

  test("hours keep the compact h/m form", () => {
    expect(formatTurnDuration(3_840_000)).toBe("1h4m");
  });
});

describe("canonical tok/s formatting", () => {
  test("integers at 10 and above, one decimal below", () => {
    expect(formatTokensPerSecond(90.4)).toBe("90");
    expect(formatTokensPerSecond(10.2)).toBe("10");
    expect(formatTokensPerSecond(9.84)).toBe("9.8");
    expect(formatTokensPerSecond(7.56)).toBe("7.6");
  });

  test("negative or NaN throughput clamps to zero", () => {
    expect(formatTokensPerSecond(-5)).toBe("0");
    expect(formatTokensPerSecond(NaN)).toBe("0");
  });
});
