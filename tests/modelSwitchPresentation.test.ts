import { describe, expect, test } from "bun:test";
import type { ModelSwitchProvenance } from "../src/ipc/executionStream";
import { modelSwitchPresentation } from "../src/lib/modelSwitchPresentation";

const event = (patch: Partial<ModelSwitchProvenance>): ModelSwitchProvenance => ({
  type: "modelSwitched",
  sessionId: "sess-pulse",
  role: "caveman",
  fromModelId: "grok-4.7",
  toModelId: "gpt-6-luna",
  ...patch,
});

describe("Pulse model switch provenance labels", () => {
  test("new scheduled tick returning to primary is not mislabeled as provider failure fallback", () => {
    const item = modelSwitchPresentation(event({
      fromModelId: "gpt-6-luna", toModelId: "grok-4.7", reason: "pulse_tick_reset",
    }));
    expect(item.heading).toBe("Pulse reset to primary");
    expect(item.reason).toContain("New scheduled run");
  });

  test("HTTP 402 switches to Luna are labeled as ranked fallbacks", () => {
    const item = modelSwitchPresentation(event({
      reason: "terminal_model_failure", failureCode: "provider_quota_exhausted",
    }));
    expect(item.heading).toBe("Pulse model fallback");
    expect(item.detail).toBe("grok-4.7 → gpt-6-luna");
    expect(item.reason).toContain("provider quota exhausted");
  });

  test("historical Grok→Grok events are accurately described as reasoning-only changes", () => {
    const item = modelSwitchPresentation(event({
      role: "subagent", fromModelId: "grok-4.7", toModelId: "grok-4.7",
      fromReasoningEffort: null, toReasoningEffort: "medium",
      reason: "terminal_model_failure", failureCode: "provider_quota_exhausted",
    }));
    expect(item.heading).toBe("Reasoning setting changed");
    expect(item.detail).toBe("grok-4.7: default → medium");
    expect(item.reasoningOnly).toBe(true);
  });

  test("a provider switch with the same display model id is still a model switch", () => {
    const item = modelSwitchPresentation(event({
      reason: "terminal_model_failure", fromModelId: "same-name", toModelId: "same-name",
      fromModelBinding: { kind: "frontier", providerId: "provider-a", modelId: "same-name" },
      toModelBinding: { kind: "frontier", providerId: "provider-b", modelId: "same-name" },
      fromReasoningEffort: null, toReasoningEffort: "medium",
    }));
    expect(item.heading).toBe("Pulse model fallback");
    expect(item.reasoningOnly).toBe(false);
  });
});
