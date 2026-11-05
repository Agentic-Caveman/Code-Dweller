import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";

const source = readFileSync(new URL("../src/components/ModelControlCenter.tsx", import.meta.url), "utf8");

describe("MCC continuity surfaces", () => {
  test("Local and Frontier have independent continuity controls", () => {
    expect(source).toContain("data-local-continuity-protection");
    expect(source).toContain('<PanelCard title="Continuity Protection">');
    expect(source).toContain("<LocalContinuityProtection");
    expect(source).toContain("<FrontierContinuityProtection");
    expect(source).toContain("localPeriodicSynthesis");
    expect(source).toContain("localPeriodicContextEnabled");
    expect(source).toContain("localPeriodicContextPercent");
    expect(source).toContain("localPeriodicToolCallsEnabled");
    expect(source).toContain("localPeriodicToolCalls");
    expect(source).toContain("frontierKeepFullToolTranscript");
    expect(source).toContain("frontierPeriodicSynthesis");
    expect(source).toContain("frontierToolCallCompaction");
  });

  test("Local presets match the agreed policy and expose both periodic cadence controls", () => {
    expect(source).toContain(
      'aggressive: { keepFullToolTranscript: true, periodicSynthesis: true, toolCallCompaction: false }',
    );
    expect(source).toContain(
      'balanced: { keepFullToolTranscript: false, periodicSynthesis: true, toolCallCompaction: true }',
    );
    expect(source).toContain(
      'light: { keepFullToolTranscript: false, periodicSynthesis: false, toolCallCompaction: true }',
    );
    expect(source).toContain(
      'off: { keepFullToolTranscript: false, periodicSynthesis: false, toolCallCompaction: false }',
    );
    expect(source).toContain("Percentage of Context");
    expect(source).toContain("No. of tool calls");
    expect(source).toContain("LOCAL_CONTINUITY_DEFAULT_CONTEXT_PERCENT = 25");
    expect(source).toContain("LOCAL_CONTINUITY_DEFAULT_TOOL_CALLS = 24");
  });

  test("Frontier can configure its persisted policy without visiting Local", () => {
    expect(source).toContain("const generationParams = frontierStore((store) => store.generationParams);");
    expect(source).toContain("const updateGenerationParams = frontierStore((store) => store.updateGenerationParams);");
    expect(source).toContain("void loadGenerationParamsFromDisk();");
  });

  test("Frontier presets map to the agreed three controls and manual overrides become Custom", () => {
    expect(source).toContain(
      'aggressive: { keepFullToolTranscript: true, periodicSynthesis: false, toolCallCompaction: false }',
    );
    expect(source).toContain(
      'balanced: { keepFullToolTranscript: false, periodicSynthesis: true, toolCallCompaction: true }',
    );
    expect(source).toContain(
      'light: { keepFullToolTranscript: false, periodicSynthesis: false, toolCallCompaction: true }',
    );
    expect(source).toContain(
      'off: { keepFullToolTranscript: false, periodicSynthesis: false, toolCallCompaction: false }',
    );
    expect(source).toContain('return "custom";');
  });

  test("Frontier copy documents work growth and mandatory pre-compact synthesis", () => {
    expect(source).toContain("new conversation or work since the last checkpoint fills 25%");
    expect(source).toContain("Startup instructions and tool definitions do not count");
    expect(source).toContain("always creates one fresh synthesis");
    expect(source).toContain("prior syntheses plus the recent raw tail");
  });
});
