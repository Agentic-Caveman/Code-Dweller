import { describe, expect, test } from "bun:test";
import {
  defaultReasoningEffortForModel,
  displayReasoningEffort,
  REASONING_EFFORT_LABELS,
  reasoningEffortsForModel,
  reasoningEffortsForRoute,
} from "../src/lib/reasoningEfforts";

// Frontend mirror of the backend catalog (src-tauri/src/inference.rs
// reasoning_efforts_for_model). These contracts pin the per-model sets so a
// drift between the picker and what the backend sends fails loudly.
describe("reasoningEffortsForModel", () => {
  test("GPT-6 Astra starts at low and supports through max", () => {
    expect(reasoningEffortsForModel("gpt-6-astra")).toEqual(["low", "medium", "high", "xhigh", "max"]);
    expect(defaultReasoningEffortForModel("gpt-6-astra")).toBe("low");
  });
  test("gpt-5.6 family exposes the full documented set including none and max", () => {
    for (const id of ["gpt-5.6-sol", "gpt-5.6-terra", "gpt-5.6-luna"]) {
      expect(reasoningEffortsForModel(id)).toEqual(["none", "low", "medium", "high", "xhigh", "max"]);
    }
  });

  test("gpt-5.5 API supports none through Extra High but no max/minimal", () => {
    expect(reasoningEffortsForModel("gpt-5.5")).toEqual(["none", "low", "medium", "high", "xhigh"]);
  });

  test("grok-4.5 cannot disable reasoning and has no xhigh", () => {
    expect(reasoningEffortsForModel("grok-4.5")).toEqual(["low", "medium", "high"]);
  });

  test("grok-4.6 adds xhigh while keeping high as default", () => {
    expect(reasoningEffortsForModel("grok-4.6")).toEqual(["low", "medium", "high", "xhigh"]);
    expect(defaultReasoningEffortForModel("grok-4.6")).toBe("high");
  });

  test("grok multi-agent exposes xhigh (agent-count scaling)", () => {
    expect(reasoningEffortsForModel("grok-4.20-multi-agent-0309")).toEqual(["low", "medium", "high", "xhigh"]);
  });

  test("xAI Grok CLI-proxy models expose no effort control (bare and path-qualified)", () => {
    for (const id of [
      "grok-build",
      "grok-composer-2.5-fast",
      "xai/grok-build",
      "xai/grok-composer-2.5-fast",
      "XAI/Grok-Build",
    ]) {
      expect(reasoningEffortsForModel(id)).toEqual([]);
    }
  });

  test("anthropic flagships expose effort through xhigh/max; older tiers narrow", () => {
    for (const id of ["claude-fable-5", "claude-fable-5-1", "claude-opus-4-8", "claude-sonnet-5"]) {
      expect(reasoningEffortsForModel(id)).toEqual(["low", "medium", "high", "xhigh", "max"]);
    }
    expect(reasoningEffortsForModel("claude-sonnet-4-6")).toEqual(["low", "medium", "high", "max"]);
    expect(reasoningEffortsForModel("claude-opus-4-5")).toEqual(["low", "medium", "high"]);
    expect(reasoningEffortsForModel("claude-haiku-4-5-20251001")).toEqual([]);
  });

  test("gemini families expose thinkingLevel sets", () => {
    expect(reasoningEffortsForModel("gemini-3-pro-preview")).toEqual(["low", "high"]);
    expect(reasoningEffortsForModel("gemini-3.5-flash")).toEqual(["minimal", "low", "medium", "high"]);
    expect(reasoningEffortsForModel("gemini-2.5-pro")).toEqual(["low", "medium", "high"]);
    expect(reasoningEffortsForModel("gemini-1.5-pro")).toEqual([]);
  });

  test("non-reasoning and unknown models expose no control", () => {
    expect(reasoningEffortsForModel("grok-4.20-0309-non-reasoning")).toEqual([]);
    expect(reasoningEffortsForModel("gpt-4o")).toEqual([]);
  });

  test("every effort value has a display label", () => {
    for (const id of ["gpt-5.6-sol", "gpt-5.5", "grok-4.5", "grok-4.20-multi-agent-0309"]) {
      for (const effort of reasoningEffortsForModel(id)) {
        expect(REASONING_EFFORT_LABELS[effort]).toBeTruthy();
      }
    }
  });
});

describe("reasoningEffortsForRoute", () => {
  test("subscription and openai key routes are per-model; openrouter is generic; others none", () => {
    expect(reasoningEffortsForRoute("subscription", "chatgpt", "gpt-5.6-sol")).toContain("max");
    expect(reasoningEffortsForRoute("frontier", "openai", "gpt-5.6-sol")).toContain("none");
    expect(reasoningEffortsForRoute("frontier", "openrouter", "anything/vendor-model")).toEqual([
      "low",
      "medium",
      "high",
      "xhigh",
    ]);
    expect(reasoningEffortsForRoute("frontier", "anthropic", "claude-fable-5")).toContain("max");
    expect(reasoningEffortsForRoute("frontier", "google", "gemini-3.5-flash")).toContain("minimal");
    expect(reasoningEffortsForRoute("local", "", "qwen3.gguf")).toEqual([]);
  });

  test("subscription routes prefer account catalog reasoning and ignore Codex ultra orchestration", () => {
    expect(reasoningEffortsForRoute("subscription", "chatgpt", "future-model", ["low", "high", "ultra"])).toEqual(["low", "high"]);
  });
});

describe("displayReasoningEffort", () => {
  test("keeps a stored preference the model supports", () => {
    const efforts = reasoningEffortsForModel("gpt-5.6-sol");
    expect(displayReasoningEffort(efforts, "xhigh", "gpt-5.6-sol")).toBe("xhigh");
  });

  test("clamps an unsupported stored preference to the model default", () => {
    // "none" stored while main agent was on GPT must not display on Grok,
    // whose reasoning cannot be disabled — mirror of the backend clamp.
    const efforts = reasoningEffortsForModel("grok-4.5");
    expect(displayReasoningEffort(efforts, "none", "grok-4.5")).toBe("high");
    expect(displayReasoningEffort(efforts, "max", "grok-4.5")).toBe("high");
    expect(defaultReasoningEffortForModel("grok-4.5")).toBe("high");
    expect(defaultReasoningEffortForModel("gpt-5.6-sol")).toBe("medium");
  });

  test("uses a live catalog default when the static model table does not know the model", () => {
    expect(displayReasoningEffort(["low", "high"], undefined, "future-model", "high")).toBe("high");
  });
});
