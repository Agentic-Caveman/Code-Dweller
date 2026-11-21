import { expect, test } from "bun:test";

import {
  GATEWAY_VOCAB_EFFORTS,
  LOCAL_REASONING_OFF,
  LOCAL_REASONING_ON,
  REASONING_CAPABILITY_SCHEMA_VERSION,
  cachedCapabilityIsFresh,
  describeReasoningBudget,
  displayLocalReasoningChoice,
  displayReasoningEffort,
  incompatibleReasoningChoice,
  freshCachedCapability,
  localReasoningChoices,
  localReasoningCapabilityState,
  localReasoningLabel,
  reasoningAutoDescription,
  normalizeIpcReasoningCapability,
  reasoningBudgetSelectionState,
  reasoningCapability,
  reasoningCapabilityView,
  reasoningEffortsForRoute,
  reasoningEffortLabel,
  reasoningPickerOptionLabel,
  reasoningPickerOptions,
  reasoningToggleDescription,
  isHarnessOrchestrationChoice,
  reasoningSelectionForControl,
  reasoningSelectionState,
  reasoningSendBlockReason,
  resolveReasoningCapabilityView,
} from "./reasoningEfforts";

test("backend metadata is the only route options source and preserves exact order and values", () => {
  const reported = ["max", "turbo", "low", "off", "xhigh"];
  expect(reasoningEffortsForRoute("frontier", "openai", "gpt-5.5-name-is-not-authority", reported)).toEqual(reported);
  expect(reasoningEffortsForRoute("subscription", "claude", "claude-opus-9", ["custom-z", "custom-a"])).toEqual(["custom-z", "custom-a"]);
  expect(reasoningEffortsForRoute("frontier", "openrouter", "anything", null)).toEqual([]);
  expect(reasoningEffortsForRoute("subscription", "provider", "known-name-without-metadata")).toEqual([]);
});

test("missing metadata is unknown while an explicit empty list is unsupported", () => {
  expect(reasoningCapability(undefined)).toEqual({ state: "unknown", options: [] });
  expect(reasoningCapability(null)).toEqual({ state: "unknown", options: [] });
  expect(reasoningCapability([])).toEqual({ state: "unsupported", options: [] });
  expect(reasoningCapability(["none"])).toEqual({ state: "supported", options: ["none"] });
});

test("the exact stored selection remains visible even when unavailable on the active model", () => {
  expect(displayReasoningEffort(["low", "high"], "medium", "model-b")).toBe("medium");
  expect(reasoningSelectionState(["low", "high"], "medium")).toEqual({ kind: "retained-unavailable", value: "medium" });
  expect(reasoningSelectionState(["low", "high"], "high")).toEqual({ kind: "selected", value: "high" });
  expect(reasoningSelectionState(["low", "high"], undefined)).toEqual({ kind: "unset" });
  expect(reasoningSelectionState(["low", "high"], null)).toEqual({ kind: "unset" });
});

test("off, none, medium, high, xhigh, and max are never translated into other choices", () => {
  const values = ["off", "none", "medium", "high", "xhigh", "max"];
  for (const value of values) {
    expect(reasoningEffortsForRoute("frontier", "provider", "model", [value])).toEqual([value]);
    expect(displayReasoningEffort([value], value, "other-model")).toBe(value);
  }
});

test("an unset selection stays unset even when catalog metadata supplies a default", () => {
  expect(displayReasoningEffort(["low", "medium", "high"], undefined, "model", "high")).toBe("");
});

test("local boolean and effort options use backend values without guessed fallbacks", () => {
  const toggleOnly = { thinkingToggle: { kwarg: "enable_thinking" }, effort: null };
  const effortOnly = { thinkingToggle: null, effort: { kwarg: "reasoning_effort", values: ["max", "custom", "low"], defaultValue: "custom" } };
  const combined = { thinkingToggle: toggleOnly.thinkingToggle, effort: effortOnly.effort };
  expect(localReasoningChoices(toggleOnly)).toEqual([LOCAL_REASONING_OFF, LOCAL_REASONING_ON]);
  expect(localReasoningChoices(effortOnly)).toEqual(["low", "max", "custom"]);
  expect(localReasoningChoices(combined)).toEqual([LOCAL_REASONING_OFF, LOCAL_REASONING_ON, "low", "max", "custom"]);
  expect(displayLocalReasoningChoice(combined, null)).toBe("");
  expect(localReasoningCapabilityState(combined)).toBe("supported");
  expect(localReasoningCapabilityState({ thinkingToggle: null, effort: null })).toBe("unknown");
  expect(localReasoningCapabilityState({ thinkingToggle: null, effort: null, discoveryState: "unsupported" })).toBe("unsupported");
});

test("labels display arbitrary provider values verbatim and retain legacy known labels", () => {
  expect(reasoningEffortLabel("turbo-v2", "openai")).toBe("Turbo-v2");
  expect(reasoningEffortLabel("xhigh", "cline-pass")).toBe("xHigh");
  expect(localReasoningLabel(LOCAL_REASONING_ON)).toBe("On");
  expect(localReasoningLabel(LOCAL_REASONING_OFF)).toBe("Off");
});

// ── §2 discovery states: gateway_vocab / native_budget / unknown / no_control ──

test("gateway_vocab renders the exact gateway vocabulary in contract order, never a generic fallback", () => {
  const view = reasoningCapabilityView({
    discovery: "gateway_vocab",
    source: "catalog",
    fetchedAt: 1,
    cacheVersion: 1,
    wire: { kind: "openrouter", effortForm: "effort", enabledToggle: true },
  });
  expect(view.state).toBe("supported");
  expect(view.control.kind).toBe("level");
  expect(view.options).toEqual(["max", "xhigh", "high", "medium", "low", "minimal", "none"]);
  expect(view.options).toEqual([...GATEWAY_VOCAB_EFFORTS]);
  // A payload-provided list wins, strings and order preserved verbatim.
  const explicit = reasoningCapabilityView({ discovery: "gateway_vocab", efforts: ["none", "turbo", "xhigh"] });
  expect(explicit.options).toEqual(["none", "turbo", "xhigh"]);
  // The gateway vocabulary is metadata for gateway_vocab ONLY — an unknown
  // model or an absent capability never receives it.
  expect(reasoningCapabilityView(null).options).toEqual([]);
  expect(reasoningCapabilityView({ discovery: "unknown" }).options).toEqual([]);
  expect(reasoningCapabilityView(null, null).state).toBe("unknown");
});

test("native_budget resolves to a numeric control with provider bounds — never a level menu", () => {
  const view = reasoningCapabilityView({
    discovery: "native_budget",
    budget: { min: 0, max: 24576, dynamic: -1, disable: 0 },
    source: "doc",
    fetchedAt: 1,
    cacheVersion: 1,
    wire: { kind: "thinking_budget" },
  });
  expect(view.state).toBe("supported");
  expect(view.control.kind).toBe("budget");
  if (view.control.kind !== "budget") throw new Error("expected a budget control");
  expect(view.control.budget).toEqual({ min: 0, max: 24576, dynamic: -1, disable: 0 });
  // No level options exist for a numeric control.
  expect(view.options).toEqual([]);
  expect(describeReasoningBudget(view.control.budget)).toBe("0-24576 tokens · -1 = dynamic · 0 = disabled");
  expect(describeReasoningBudget(null)).toBeNull();
});

test("budget selections pass through verbatim; levels and out-of-range values are retained, never converted", () => {
  const budget = { min: 128, max: 32768, dynamic: -1, disable: 0 };
  expect(reasoningBudgetSelectionState(budget, "4096")).toEqual({ kind: "selected", value: "4096" });
  expect(reasoningBudgetSelectionState(budget, "-1")).toEqual({ kind: "selected", value: "-1" });
  expect(reasoningBudgetSelectionState(budget, "0")).toEqual({ kind: "selected", value: "0" });
  expect(reasoningBudgetSelectionState(budget, "999999")).toEqual({ kind: "retained-unavailable", value: "999999" });
  // A level string carried over from another model is retained for review —
  // there is no level-to-token map and none is invented (§3).
  expect(reasoningBudgetSelectionState(budget, "high")).toEqual({ kind: "retained-unavailable", value: "high" });
  expect(reasoningBudgetSelectionState(budget, null)).toEqual({ kind: "unset" });
  expect(reasoningBudgetSelectionState(budget, "")).toEqual({ kind: "unset" });
});

test("a model switch keeps the stored selection visible as retained-unavailable, never a substitute", () => {
  const modelA = reasoningCapabilityView({ discovery: "exact", efforts: ["low", "high"] });
  const modelB = reasoningCapabilityView({ discovery: "exact", efforts: ["xhigh"] });
  const stored = "xhigh";
  // Stored on model B, then the user switches to model A: unavailable, but
  // visible with its exact value — not dropped, not snapped to "high".
  expect(reasoningSelectionForControl(modelA.control, stored)).toEqual({ kind: "retained-unavailable", value: "xhigh" });
  expect(reasoningSelectionForControl(modelB.control, stored)).toEqual({ kind: "selected", value: "xhigh" });
  // Switching back keeps the same exact value; no branch ever rewrites it.
  expect(reasoningSelectionForControl(modelA.control, stored)).toEqual({ kind: "retained-unavailable", value: "xhigh" });
  expect(displayReasoningEffort(modelA.options, stored, "model-a")).toBe("xhigh");
  // On a numeric-budget model the level string is still retained, never mapped.
  const budgetModel = reasoningCapabilityView({ discovery: "native_budget", budget: { min: 128, max: 32768 } });
  expect(reasoningSelectionForControl(budgetModel.control, stored)).toEqual({ kind: "retained-unavailable", value: "xhigh" });
});

test("model changes clear only known-incompatible reasoning, without guessing a new effort", () => {
  const toggle = reasoningCapabilityView({ discovery: "exact", efforts: ["off", "on"] });
  const gpt6 = reasoningCapabilityView({ discovery: "exact", efforts: ["low", "medium", "high", "xhigh", "max"] });
  expect(incompatibleReasoningChoice(toggle, "on")).toBeNull();
  expect(incompatibleReasoningChoice(gpt6, "on")).toBe("on");
  expect(incompatibleReasoningChoice(gpt6, "high")).toBeNull();
  expect(incompatibleReasoningChoice(gpt6, "")).toBeNull();
  expect(incompatibleReasoningChoice({ state: "supported", control: { kind: "level", options: [] }, options: [] }, "on")).toBeNull();
  expect(incompatibleReasoningChoice(gpt6, null)).toBeNull();
  expect(incompatibleReasoningChoice(reasoningCapabilityView({ discovery: "unknown" }), "on")).toBeNull();
  expect(incompatibleReasoningChoice(reasoningCapabilityView({ discovery: "no_control" }), "on")).toBeNull();
  // Auto is an explicitly empty override, not a fabricated tier or a
  // fallback to a preference from a different model.
  expect(reasoningSendBlockReason(gpt6, "")).toBeNull();
  expect(gpt6.options).toEqual(["low", "medium", "high", "xhigh", "max"]);
});

test("an explicit Clear leaves the selection unset — no default ever reappears", () => {
  const level = reasoningCapabilityView({ discovery: "exact", efforts: ["low", "high"] });
  expect(reasoningSelectionForControl(level.control, null)).toEqual({ kind: "unset" });
  expect(reasoningSelectionForControl(level.control, "")).toEqual({ kind: "unset" });
  // A provider default is display metadata only; it never becomes selected.
  expect(displayReasoningEffort(level.options, null, "model", "high")).toBe("");
  const budget = { min: 0, max: 100 };
  expect(reasoningBudgetSelectionState(budget, null)).toEqual({ kind: "unset" });
  // On a budget model a cleared selection shows no leftover number.
  expect(reasoningSelectionForControl({ kind: "budget", budget }, null)).toEqual({ kind: "unset" });
});

test("unknown and no_control stay distinct end to end, and neither ever shows a selector", () => {
  const unknown = reasoningCapabilityView({ discovery: "unknown", source: "unverified", fetchedAt: 1, cacheVersion: 1 });
  expect(unknown.state).toBe("unknown");
  expect(unknown.control).toEqual({ kind: "unknown" });
  expect(unknown.options).toEqual([]);
  const noControl = reasoningCapabilityView({ discovery: "no_control", source: "doc", fetchedAt: 1, cacheVersion: 1 });
  expect(noControl.state).toBe("unsupported");
  expect(noControl.control).toEqual({ kind: "none" });
  expect(noControl.options).toEqual([]);
  // Absent capability object = we don't know, NOT "the model has none".
  expect(reasoningCapabilityView(null).state).toBe("unknown");
  expect(reasoningCapabilityView(null, undefined).state).toBe("unknown");
  // From legacy arrays: null = unknown, explicit empty = unsupported.
  expect(reasoningCapabilityView(null, null).state).toBe("unknown");
  expect(reasoningCapabilityView(null, []).state).toBe("unsupported");
  // A future discovery value we don't understand is honestly unknown.
  expect(reasoningCapabilityView({ discovery: "something_new" }).state).toBe("unknown");
});

test("§2 payloads read identically under camelCase and Rust serde snake_case", () => {
  const camel = normalizeIpcReasoningCapability({
    discovery: "exact", efforts: ["low"], defaultEffort: "low", canDisable: true,
    offValue: "none", mandatory: false, source: "catalog", fetchedAt: 5, cacheVersion: 2,
  });
  const snake = normalizeIpcReasoningCapability({
    discovery: "exact", efforts: ["low"], default_effort: "low", can_disable: true,
    off_value: "none", mandatory: false, source: "catalog", fetched_at: 5, cache_version: 2,
  });
  expect(camel).toEqual(snake);
  expect(snake?.cacheVersion).toBe(2);
  expect(snake?.efforts).toEqual(["low"]);
  // Garbage never becomes a capability.
  expect(normalizeIpcReasoningCapability(null)).toBeNull();
  expect(normalizeIpcReasoningCapability("exact")).toBeNull();
  expect(normalizeIpcReasoningCapability({ discovery: 42 })).toBeNull();
});

test("a persisted capability is shown as current only when its cacheVersion matches §2", () => {
  expect(REASONING_CAPABILITY_SCHEMA_VERSION).toBeGreaterThanOrEqual(1);
  expect(cachedCapabilityIsFresh(REASONING_CAPABILITY_SCHEMA_VERSION)).toBe(true);
  expect(cachedCapabilityIsFresh(REASONING_CAPABILITY_SCHEMA_VERSION + 1)).toBe(false);
  expect(cachedCapabilityIsFresh(undefined)).toBe(false);
  expect(cachedCapabilityIsFresh("1")).toBe(false);
  expect(cachedCapabilityIsFresh(0)).toBe(false);
  expect(cachedCapabilityIsFresh(Number.NaN)).toBe(false);
  const fresh = freshCachedCapability({
    discovery: "exact", efforts: ["low"], cacheVersion: REASONING_CAPABILITY_SCHEMA_VERSION,
  });
  expect(fresh?.efforts).toEqual(["low"]);
  // Missing or stale cacheVersion: the capability is not shown as current —
  // the consumer then reads "capabilities unknown", never a stale option set.
  expect(freshCachedCapability({ discovery: "exact", efforts: ["low"] })).toBeNull();
  expect(freshCachedCapability({ discovery: "exact", efforts: ["low"], cacheVersion: 0 })).toBeNull();
  expect(freshCachedCapability(null)).toBeNull();
});


test("malformed exact or budget discovery stays unknown rather than unsupported", () => {
  expect(reasoningCapabilityView({ discovery: "exact" }).state).toBe("unknown");
  expect(reasoningCapabilityView({ discovery: "exact", efforts: [1] }).state).toBe("unknown");
  expect(reasoningCapabilityView({ discovery: "exact", efforts: [] }).state).toBe("unsupported");
  expect(reasoningCapabilityView({ discovery: "native_budget", budget: { min: 100, max: 1 } }).state).toBe("unknown");
  expect(reasoningCapabilityView({ discovery: "gateway_vocab", mandatory: true }).options).not.toContain("none");
});

test("numeric and boolean disable metadata survive the IPC adapter", () => {
  expect(normalizeIpcReasoningCapability({ discovery: "native_budget", offValue: 0 })?.offValue).toBe(0);
  expect(normalizeIpcReasoningCapability({ discovery: "exact", offValue: false })?.offValue).toBe(false);
});

// ── §3 send rule: a KNOWN-incompatible retained selection blocks the send ──

test("a known-incompatible retained selection blocks the send and names the value", () => {
  const exact = reasoningCapabilityView({ discovery: "exact", efforts: ["low", "high"] });
  expect(reasoningSendBlockReason(exact, "xhigh")).toContain("xhigh");
  expect(reasoningSendBlockReason(exact, "xhigh")).not.toBeNull();
  // A supported selection, an unset selection, and pass-through cases never block.
  expect(reasoningSendBlockReason(exact, "high")).toBeNull();
  expect(reasoningSendBlockReason(exact, null)).toBeNull();
  expect(reasoningSendBlockReason(exact, "")).toBeNull();
  // Numeric budget: out-of-range and level strings block; documented values pass.
  const budget = reasoningCapabilityView({ discovery: "native_budget", budget: { min: 128, max: 32768, dynamic: -1, disable: 0 } });
  expect(reasoningSendBlockReason(budget, "999999")).toContain("999999");
  expect(reasoningSendBlockReason(budget, "high")).toContain("high");
  expect(reasoningSendBlockReason(budget, "4096")).toBeNull();
  expect(reasoningSendBlockReason(budget, "-1")).toBeNull();
  // gateway_vocab with a retained value also blocks — the gateway set is known.
  const gateway = reasoningCapabilityView({ discovery: "gateway_vocab" });
  expect(reasoningSendBlockReason(gateway, "turbo")).not.toBeNull();
});

test("unknown and no_control never block the send — pass-through and no-field stay intact", () => {
  const unknown = reasoningCapabilityView({ discovery: "unknown" });
  expect(reasoningSendBlockReason(unknown, "xhigh")).toBeNull();
  expect(reasoningSendBlockReason(unknown, "anything")).toBeNull();
  const noControl = reasoningCapabilityView({ discovery: "no_control" });
  expect(reasoningSendBlockReason(noControl, "xhigh")).toBeNull();
  const legacyUnknown = reasoningCapabilityView(null, null);
  expect(reasoningSendBlockReason(legacyUnknown, "max")).toBeNull();
});

// ── Route resolution: one adapter for the picker and the send gate ──

test("resolveReasoningCapabilityView routes by backend metadata only, never by model name", () => {
  // Local: the loaded template declares the capability; no inference, no fallback scale.
  const local = resolveReasoningCapabilityView(
    "local",
    null,
    { thinkingToggle: { kwarg: "enable_thinking" }, effort: { kwarg: "reasoning_effort", values: ["max", "low"], defaultValue: "low" } },
  );
  expect(local.state).toBe("supported");
  expect(local.options).toEqual([LOCAL_REASONING_OFF, LOCAL_REASONING_ON, "low", "max"]);
  // Local with nothing declared is honestly unknown — no options, no selector.
  expect(resolveReasoningCapabilityView("local", null, null)).toEqual({ state: "unknown", control: { kind: "unknown" }, options: [] });
  // Remote routes read the catalog row's §2 object; the legacy array is the fallback.
  const sub = resolveReasoningCapabilityView(
    "subscription",
    { reasoningCapability: { discovery: "exact", efforts: ["custom-z", "custom-a"] }, supportedReasoningEfforts: ["ignored"] },
    null,
  );
  expect(sub.options).toEqual(["custom-z", "custom-a"]);
  const frontierLegacy = resolveReasoningCapabilityView("frontier", { supportedReasoningEfforts: ["low", "high"] }, null);
  expect(frontierLegacy.options).toEqual(["low", "high"]);
  // Any other route: unknown with zero options — there is no route-wide generic scale.
  const other = resolveReasoningCapabilityView("some-api", { supportedReasoningEfforts: ["low"] }, null);
  expect(other).toEqual({ state: "unknown", control: { kind: "unknown" }, options: [] });
  expect(resolveReasoningCapabilityView("frontier", null, null).state).toBe("unknown");
});

test("the composer gate and the rendered picker read the same resolved view", () => {
  // A model switch that leaves the stored value out of the known set must be
  // BOTH visible as retained (picker) AND blocking (gate) — same inputs, same helper.
  const view = resolveReasoningCapabilityView("frontier", { reasoningCapability: { discovery: "exact", efforts: ["minimal", "low"] } }, null);
  expect(reasoningSelectionForControl(view.control, "xhigh")).toEqual({ kind: "retained-unavailable", value: "xhigh" });
  expect(reasoningSendBlockReason(view, "xhigh")).toContain("xhigh");
  // And an unknown capability is never a gate: selection passes through.
  const unknownView = resolveReasoningCapabilityView("subscription", null, null);
  expect(unknownView.state).toBe("unknown");
  expect(reasoningSendBlockReason(unknownView, "xhigh")).toBeNull();
});

test("reasoning pickers sort known levels low to high, separate toggles, and retain unknown level order", () => {
  expect(reasoningPickerOptions(["xhigh", "medium", "low"])).toEqual(["low", "medium", "xhigh"]);
  expect(reasoningPickerOptions(["max", "turbo", "low", "off", "xhigh", "on", "custom"])).toEqual([
    "off", "on", "low", "xhigh", "max", "turbo", "custom",
  ]);
  expect(reasoningPickerOptions(["max", "none", "high", "minimal", "medium"])).toEqual([
    "none", "minimal", "medium", "high", "max",
  ]);
  // Presentation order never changes the literal provider values.
  expect(reasoningCapabilityView({ discovery: "exact", efforts: ["xhigh", "low"] }).options).toEqual(["xhigh", "low"]);
});

test("Auto, On and Off descriptions distinguish model defaults from provider defaults", () => {
  expect(reasoningAutoDescription("local")).toBe("Model default · no override");
  expect(reasoningAutoDescription("subscription")).toBe("Provider default · no override");
  expect(reasoningAutoDescription("frontier")).toBe("Provider default · no override");
  expect(reasoningToggleDescription("off", "local")).toBe("Disable thinking");
  expect(reasoningToggleDescription("on", "local")).toBe("Enable thinking · model default effort");
  expect(reasoningToggleDescription("on", "frontier")).toBe("Enable thinking · provider default effort");
  expect(reasoningPickerOptionLabel("on", "local")).toBe("On — Enable thinking · model default effort");
  expect(reasoningPickerOptionLabel("off", "subscription")).toBe("Off — Disable thinking");
  expect(reasoningPickerOptionLabel("xhigh", "frontier")).toBe("xHigh");
});

test("harness orchestration options are excluded only from their own subscription routes", () => {
  const source = { reasoningCapability: { discovery: "exact", efforts: ["low", "max", "ultra"] } };
  const codex = resolveReasoningCapabilityView("subscription", source, null, "chatgpt");
  expect(codex.options).toEqual(["low", "max"]);
  expect(reasoningSelectionForControl(codex.control, "ultra")).toEqual({ kind: "retained-unavailable", value: "ultra" });
  expect(reasoningSendBlockReason(codex, "ultra")).toContain("ultra");
  expect(resolveReasoningCapabilityView("frontier", source, null, "openai").options).toEqual(["low", "max", "ultra"]);
  expect(resolveReasoningCapabilityView("subscription", source, null, "some-other-provider").options).toEqual(["low", "max", "ultra"]);
  expect(resolveReasoningCapabilityView("subscription", { reasoningCapability: { discovery: "exact", efforts: ["high", "ultracode"] } }, null, "claude-subscription").options).toEqual(["high"]);
  expect(isHarnessOrchestrationChoice("subscription", "chatgpt", "Ultra")).toBe(true);
  expect(isHarnessOrchestrationChoice("frontier", "chatgpt", "ultra")).toBe(false);
  expect(resolveReasoningCapabilityView("subscription", { supportedReasoningEfforts: ["ultra", "low"] }, null, "chatgpt").options).toEqual(["low"]);
});
