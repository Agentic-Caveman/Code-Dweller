import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import {
  GATEWAY_VOCAB_EFFORTS,
  displayReasoningEffort,
  reasoningCapabilityView,
  reasoningEffortsForRoute,
  reasoningSelectionForControl,
} from "../src/lib/reasoningEfforts";

// Backend/provider capability data stays exact. The composer stays compact,
// while the Model Control Center owns numeric budgets and retained choices.

const root = resolve(import.meta.dir, "..");

describe("exact selection never clamps or substitutes", () => {
  test("a stored value displays verbatim even when the model does not offer it", () => {
    // "none" stored while the main agent was on GPT must not be rewritten on
    // a model that cannot disable reasoning — it becomes retained state.
    expect(displayReasoningEffort(["low", "high"], "none", "grok-4.5")).toBe("none");
    expect(displayReasoningEffort(["low", "high"], "max", "grok-4.5")).toBe("max");
    // An unset selection stays unset even when a catalog default exists.
    expect(displayReasoningEffort(["low", "high"], undefined, "future-model", "high")).toBe("");
    expect(displayReasoningEffort(["low", "high"], null, "future-model", "high")).toBe("");
  });

  test("unknown models receive no options — there is no generic route-wide scale", () => {
    expect(reasoningEffortsForRoute("frontier", "openrouter", "vendor/model", null)).toEqual([]);
    expect(reasoningEffortsForRoute("frontier", "openai", "model-x", undefined)).toEqual([]);
    expect(reasoningEffortsForRoute("local", "", "qwen3.gguf")).toEqual([]);
    // Backend metadata, when present, is the exact list in the exact order.
    expect(reasoningEffortsForRoute("frontier", "openai", "model-x", ["low", "high"])).toEqual(["low", "high"]);
    expect(reasoningEffortsForRoute("subscription", "chatgpt", "model-y", ["custom-z", "custom-a"]))
      .toEqual(["custom-z", "custom-a"]);
    // The gateway vocabulary is only reachable through discovery gateway_vocab.
    expect(reasoningCapabilityView({ discovery: "gateway_vocab" }).options).toEqual([...GATEWAY_VOCAB_EFFORTS]);
    expect(reasoningCapabilityView(null, ["only-this"]).options).toEqual(["only-this"]);
  });

  test("a retained selection survives a model switch visibly and is never swapped for a neighbour", () => {
    const before = reasoningCapabilityView({ discovery: "exact", efforts: ["low", "medium", "high"] });
    const after = reasoningCapabilityView({ discovery: "exact", efforts: ["minimal", "low"] });
    expect(reasoningSelectionForControl(before.control, "high")).toEqual({ kind: "selected", value: "high" });
    expect(reasoningSelectionForControl(after.control, "high")).toEqual({ kind: "retained-unavailable", value: "high" });
    expect(reasoningSelectionForControl(after.control, "medium")).toEqual({ kind: "retained-unavailable", value: "medium" });
  });
});

describe("consumer sites render the contract", () => {
  const app = readFileSync(resolve(root, "src/App.tsx"), "utf8");
  const mcc = readFileSync(resolve(root, "src/components/ModelControlCenter.tsx"), "utf8");

  test("the existing composer picker uses exact capability data without changing its UI", () => {
    expect(app).toContain("resolveReasoningCapabilityView(route, catalogModel, localCapability, providerId)");
    expect(app).toContain('const options = capability.control.kind === "level" ? reasoningPickerOptions(capability.options) : []');
    expect(app).toContain('data-composer-reasoning-picker={role}');
    expect(app).toContain('className="relative" ref={menuRef}');
    expect(app).toContain('data-reasoning-option={value}');
    expect(app).not.toContain('data-composer-reasoning-state="unknown"');
    expect(app).not.toContain('data-composer-reasoning-state="unsupported"');
    expect(app).not.toContain("Saved choice not offered by this model");
    expect(app).not.toContain("Reasoning options unknown");
    expect(app).not.toContain("Retry discovery");
    expect(app).not.toContain("Clear choice");
    expect(app).not.toContain("<ReasoningBudgetInput");
    expect(app).not.toContain('?? "medium"');
    expect(app).not.toContain("?? 'medium'");
  });

  test("unknown and non-discrete reasoning do not add footer controls", () => {
    expect(app).toContain('if (options.length === 0) return null');
    expect(app).toContain('const unavailableSelection = reasoningSelectionForControl(capability.control, effort).kind === "retained-unavailable"');
    expect(app).toContain('unavailableSelection ? " (unavailable)" : ""');
    expect(app).toContain('title={reasoningError ?? `Reasoning effort — ${activeLabel}`}');
    expect(app).not.toContain('data-composer-reasoning-control="native-budget"');
  });

  test("the active model refreshes stale provider capability data without opening the model picker", () => {
    expect(app).toContain('if (route !== "subscription" || !providerId || !modelId || subscriptionCatalogHydrated) return;');
    expect(app).toContain('refreshSubscriptionCapability({ providerId })');
    expect(app).toContain('if (route !== "frontier" || !providerId || !modelId || frontierCatalogHydrated) return;');
    expect(app).toContain('refreshFrontierCapabilities()');
    // Still a compact dropdown, no new placeholder or control in the footer.
    expect(app).toContain('data-composer-reasoning-picker={role}');
  });

  test("Model Control Center splits unsupported from retained and shows real options for retained", () => {
    expect(mcc).toContain('if (capability.state === "unsupported")');
    expect(mcc).toContain('if (selection.kind === "retained-unavailable")');
    // The retained branch surfaces the warning AND the supported options.
    expect(mcc).toContain("Retained {retainedLabel} is not offered by this model");
    expect(mcc).toContain('placeholder="Choose a supported option"');
    expect(mcc).toContain('...efforts.map((option) => ({ value: option, label: reasoningPickerOptionLabel(option, thisRoute) }))');
    expect(mcc).toContain('reasoningAutoDescription(thisRoute)');
    // A Clear exists even when the stored selection IS supported.
    expect(mcc).toContain("Clear saved choice");
    // The numeric native-budget control renders instead of a level menu.
    expect(mcc).toContain('data-reasoning-capability="native-budget"');
    expect(mcc).toContain("<ReasoningBudgetInput");
    // The local panel never resurrects a cleared choice as a default.
    expect(mcc).not.toContain("reasoningEffort ?? ");
    expect(mcc).not.toContain('?? "medium"');
    expect(mcc).not.toContain("?? 'medium'");
  });

  test("send control retains its original layout and disabled behavior", () => {
    expect(app).toContain("disabled={!isStreaming && !canSend}");
    expect(app).not.toContain("reasoningBlocked");
    expect(app).not.toContain("setSendError(reasoningSendBlock)");
  });

  test("no Windows-1252 mojibake survives in the reasoning strings", () => {
    for (const [name, source] of [["App.tsx", app], ["ModelControlCenter.tsx", mcc]] as const) {
      expect(source).not.toContain("\uFFFD");
      expect(source).not.toContain("\u00C2");
      expect(source).not.toContain("\u20AC");
    }
  });
});
