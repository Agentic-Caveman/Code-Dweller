import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { defaultGenerationConfig } from "../src/ipc/generationConfig";

const mccSource = readFileSync(
  new URL("../src/components/ModelControlCenter.tsx", import.meta.url),
  "utf8",
);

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

  test("unchecked transcript copy promises retrievability rather than deletion", () => {
    expect(mccSource).toContain(
      "exact tool outputs remain durably retrievable by tool-call ID",
    );
  });

  test("both routes explain the mandatory fresh synthesis before Auto Compact", () => {
    expect(mccSource).toContain(
      "No proactive Local synthesis cadence. Auto Compact still creates its mandatory fresh synthesis",
    );
    expect(mccSource).toContain(
      "No proactive percentage checkpoints. Auto Compact still creates its mandatory fresh synthesis",
    );
    expect(mccSource).toContain("prior syntheses plus the recent raw tail");
  });
});
