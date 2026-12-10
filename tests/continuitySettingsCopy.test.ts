import { describe, expect, test } from "bun:test";
import { defaultGenerationConfig } from "../src/ipc/generationConfig";

describe("continuity settings policy", () => {
  test("Local defaults resolve to the agreed Balanced preset", () => {
    const config = defaultGenerationConfig();
    expect(config.keepFullToolTranscript).toBe(false);
    expect(config.localPeriodicSynthesis).toBe(true);
    expect(config.localPeriodicContextEnabled).toBe(true);
    expect(config.localPeriodicContextPercent).toBe(25);
    expect(config.localPeriodicToolCallsEnabled).toBe(true);
    expect(config.localPeriodicToolCalls).toBe(24);
    expect(config.toolCallCompaction).toBe(true);
  });

  test("Frontier defaults remain the agreed Balanced preset", () => {
    const config = defaultGenerationConfig();
    expect(config.frontierKeepFullToolTranscript).toBe(false);
    expect(config.frontierPeriodicSynthesis).toBe(true);
    expect(config.frontierToolCallCompaction).toBe(true);
  });
});
