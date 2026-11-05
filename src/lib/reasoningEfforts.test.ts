import { expect, test } from "bun:test";

import {
  LOCAL_REASONING_OFF,
  LOCAL_REASONING_ON,
  clampReasoningEffortToSupported,
  defaultReasoningEffortForModel,
  displayLocalReasoningChoice,
  displayReasoningEffort,
  localReasoningChoices,
  localReasoningLabel,
  reasoningEffortsForRoute,
  reasoningEffortLabel,
} from "./reasoningEfforts";

test("Claude Opus 5 exposes the full subscription effort scale", () => {
  expect(reasoningEffortsForRoute("subscription", "claude-subscription", "claude-opus-5")).toEqual([
    "low",
    "medium",
    "high",
    "xhigh",
    "max",
  ]);
});

test("Cline models expose effort levels and preserve model-specific restrictions", () => {
  const choices = reasoningEffortsForRoute("subscription", "cline-pass", "cline-pass/mimo-v2.6-flash", ["none", "low", "medium", "high", "xhigh"]);
  expect(choices.map((choice) => reasoningEffortLabel(choice, "cline-pass"))).toEqual(["None", "Low", "Medium", "High", "Extra"]);
  expect(displayReasoningEffort(choices, "high", "cline-pass/mimo-v2.6-flash", "medium")).toBe("high");
  expect(displayReasoningEffort(choices, "off", "cline-pass/mimo-v2.6-flash", "medium")).toBe("none");
  expect(reasoningEffortsForRoute("subscription", "cline-pass", "cline-pass/mimo-v2.6-flash", ["off", "on"])).toEqual(choices);
  expect(reasoningEffortsForRoute("subscription", "cline-pass", "cline-pass/glm-5.3", ["max", "high", "low"])).toEqual(["low", "high", "max"]);
  expect(reasoningEffortsForRoute("subscription", "cline-pass", "cline-free/deepseek-v4.1-flash", ["none", "max", "high", "low"])).toEqual(["none", "low", "high", "max"]);
  expect(reasoningEffortsForRoute("subscription", "cline-pass", "cline-pass/model", [])).toEqual([]);
});

test("existing frontier reasoning choices remain unchanged", () => {
  expect(reasoningEffortsForRoute("frontier", "openai", "gpt-5.5-x")).toEqual(["none", "low", "medium", "high", "xhigh"]);
  expect(reasoningEffortsForRoute("frontier", "openai", "gpt-6-sol")).toEqual(["none", "low", "medium", "high", "xhigh", "max"]);
  expect(reasoningEffortsForRoute("frontier", "openai", "gpt-6-luna")).toEqual(["none", "low", "medium", "high", "xhigh", "max"]);
  expect(reasoningEffortsForRoute("frontier", "xai", "grok-4.7")).toEqual(["low", "medium", "high", "xhigh"]);
  expect(reasoningEffortsForRoute("frontier", "google", "gemini-3.8-flash")).toEqual(["low", "medium", "high"]);
  expect(reasoningEffortsForRoute("frontier", "openrouter", "anything")).toEqual([
    "low",
    "medium",
    "high",
    "xhigh",
  ]);
  expect(reasoningEffortsForRoute("subscription", "claude-subscription", "gemini-3-pro")).toEqual(["low", "high"]);
  expect(defaultReasoningEffortForModel("grok-4.5")).toBe("high");
  expect(defaultReasoningEffortForModel("claude-opus-5-5")).toBe("medium");
  expect(defaultReasoningEffortForModel("gemini-3.8-flash")).toBe("medium");
  expect(defaultReasoningEffortForModel("gpt-5.6-mini")).toBe("medium");
});

test("NVIDIA uses its recorded per-model controls, including thinking toggles", () => {
  expect(reasoningEffortsForRoute("frontier", "nvidia", "google/diffusiongemma-26b-a4b-it", ["off", "on"])).toEqual(["off", "on"]);
  expect(displayReasoningEffort(["off", "on"], "high", "google/diffusiongemma-26b-a4b-it", "on")).toBe("on");
  expect(displayReasoningEffort(["off", "on"], "none", "google/diffusiongemma-26b-a4b-it", "on")).toBe("on");
  expect(displayReasoningEffort(["off", "on"], "off", "google/diffusiongemma-26b-a4b-it", "on")).toBe("off");
  expect(reasoningEffortsForRoute("frontier", "nvidia", "nvidia/nemotron-3-super-120b-a12b", ["none", "low", "high"])).toEqual(["none", "low", "high"]);
  expect(reasoningEffortsForRoute("frontier", "nvidia", "openai/gpt-oss-20b", ["low", "medium", "high"])).toEqual(["low", "medium", "high"]);
  expect(reasoningEffortsForRoute("frontier", "nvidia", "unknown", null)).toEqual([]);
  expect(reasoningEffortsForRoute("frontier", "nvidia", "google/diffusiongemma-26b-a4b-it", [])).toEqual([]);
});

// stealth/ox-alpha records supported_efforts [max, high, low] — no medium, no
// xhigh — and its provider answers a "medium" request with an opaque HTTP 400.
test("a recorded OpenRouter effort set narrows the picker to honored levels", () => {
  // Catalog order (max, high, low) is presented sorted low → high.
  expect(reasoningEffortsForRoute("frontier", "openrouter", "stealth/ox-alpha", ["max", "high", "low"])).toEqual([
    "low",
    "high",
    "max",
  ]);
  // Unknown vocabulary values are dropped, not shown unlabeled.
  expect(reasoningEffortsForRoute("frontier", "openrouter", "x", ["turbo", "high"])).toEqual(["high"]);
  // Nothing recorded (or nothing usable) keeps the generic OpenRouter set.
  expect(reasoningEffortsForRoute("frontier", "openrouter", "y", null)).toEqual(["low", "medium", "high", "xhigh"]);
  expect(reasoningEffortsForRoute("frontier", "openrouter", "y", ["weird"])).toEqual(["low", "medium", "high", "xhigh"]);
  // Non-OpenRouter providers ignore the recorded set; their catalog governs.
  expect(reasoningEffortsForRoute("frontier", "openai", "gpt-5.5-x", ["low"])).toEqual(["none", "low", "medium", "high", "xhigh"]);
});

test("the wire clamp snaps onto the nearest honored level, ties rounding up", () => {
  // The ox-alpha case: medium sits between low and high — high wins the tie.
  expect(clampReasoningEffortToSupported("medium", ["low", "high", "max"])).toBe("high");
  // xhigh has no xhigh to land on: max is nearer than high.
  expect(clampReasoningEffortToSupported("xhigh", ["low", "high", "max"])).toBe("max");
  // Honored requests pass through untouched.
  expect(clampReasoningEffortToSupported("low", ["low", "high", "max"])).toBe("low");
  // An out-of-vocabulary request has nothing sane to snap to.
  expect(clampReasoningEffortToSupported("turbo", ["low", "high", "max"])).toBeNull();
  // An empty set means "no information" — nothing to clamp against.
  expect(clampReasoningEffortToSupported("medium", [])).toBeNull();
});

test("the displayed effort mirrors the wire clamp for recorded-set models", () => {
  const efforts = reasoningEffortsForRoute("frontier", "openrouter", "stealth/ox-alpha", ["max", "high", "low"]);
  // A stored "medium" (valid elsewhere) displays as the high the wire would send.
  expect(displayReasoningEffort(efforts, "medium", "stealth/ox-alpha")).toBe("high");
  // No stored preference: the medium default clamps to high, not to the first entry.
  expect(displayReasoningEffort(efforts, undefined, "stealth/ox-alpha")).toBe("high");
  // A supported stored selection always wins.
  expect(displayReasoningEffort(efforts, "low", "stealth/ox-alpha")).toBe("low");
  // Catalog models with a default inside their set are untouched.
  expect(displayReasoningEffort(["low", "medium", "high"], "none", "grok-4.5")).toBe("high");
});

test("local routes never enter the frontier catalog", () => {
  // The catalog must not grow fake local entries; local capability comes from
  // the loaded template + llama.cpp runtime via InferenceStatus.localReasoning.
  expect(reasoningEffortsForRoute("local", "", "qwen3.8-27b")).toEqual([]);
  expect(reasoningEffortsForRoute("local", "", "gpt-oss-20b")).toEqual([]);
});

const TOGGLE_ONLY = { thinkingToggle: { kwarg: "enable_thinking" }, effort: null };
const EFFORT_ONLY = {
  thinkingToggle: null,
  effort: { kwarg: "reasoning_effort", values: ["low", "medium", "high"], defaultValue: null },
};
// Qwen3.8-style: boolean thinking AND native effort on ONE model, with the
// template's proven xhigh default.
const QWEN38_STYLE = {
  thinkingToggle: { kwarg: "enable_thinking" },
  effort: { kwarg: "reasoning_effort", values: ["low", "medium", "xhigh"], defaultValue: "xhigh" },
};

test("a combined model exposes toggle and effort simultaneously as one coherent control", () => {
  // Off first, then only the runtime-validated levels — no invented High/Max.
  expect(localReasoningChoices(QWEN38_STYLE)).toEqual([
    LOCAL_REASONING_OFF,
    "low",
    "medium",
    "xhigh",
  ]);
});

test("a boolean-only model exposes Off / On", () => {
  expect(localReasoningChoices(TOGGLE_ONLY)).toEqual([LOCAL_REASONING_OFF, LOCAL_REASONING_ON]);
});

test("an effort-only model exposes only its validated values", () => {
  expect(localReasoningChoices(EFFORT_ONLY)).toEqual(["low", "medium", "high"]);
});

test("a model with neither capability exposes no choices at all", () => {
  expect(localReasoningChoices({ thinkingToggle: null, effort: null })).toEqual([]);
  expect(
    localReasoningChoices({
      thinkingToggle: null,
      effort: { kwarg: "reasoning_effort", values: [], defaultValue: null },
    }),
  ).toEqual([]);
});

test("labels stay honest to the value vocabulary", () => {
  expect(localReasoningLabel(LOCAL_REASONING_ON)).toBe("On");
  expect(localReasoningLabel(LOCAL_REASONING_OFF)).toBe("Off");
  expect(localReasoningLabel("low")).toBe("Low");
  expect(localReasoningLabel("xhigh")).toBe("xHigh");
});

test("switching between incompatible models cannot leak a stale selection", () => {
  // Model A (effort) had "high" selected; switching to Model B (boolean-only)
  // resolves to On — never "high".
  expect(displayLocalReasoningChoice(TOGGLE_ONLY, "high")).toBe(LOCAL_REASONING_ON);
  expect(displayLocalReasoningChoice(TOGGLE_ONLY, "off")).toBe(LOCAL_REASONING_OFF);
  // A stale boolean choice against an effort-only model falls back to that
  // model's proven default, else the first validated level — not a blind
  // medium.
  expect(displayLocalReasoningChoice(EFFORT_ONLY, "off")).toBe("low");
  expect(displayLocalReasoningChoice(EFFORT_ONLY, "on")).toBe("low");
});

test("the proven template default is used before any UI fallback", () => {
  // Qwen3.8's actual default is xhigh — never silently rewritten to medium
  // just because medium exists in the list.
  expect(displayLocalReasoningChoice(QWEN38_STYLE, null)).toBe("xhigh");
  expect(displayLocalReasoningChoice(QWEN38_STYLE, "stale-value")).toBe("xhigh");
  // An explicit selection always wins over the default.
  expect(displayLocalReasoningChoice(QWEN38_STYLE, "low")).toBe("low");
  expect(displayLocalReasoningChoice(QWEN38_STYLE, "off")).toBe(LOCAL_REASONING_OFF);
});
