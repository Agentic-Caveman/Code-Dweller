import { expect, test } from "bun:test";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import type { CanonicalModel } from "../models/modelCatalog";
import type { PulseModelRoutingEntry } from "../ipc/pulse";
import { addOrUpdatePulseModel, pulseModelRoutingFrom, reorderPulseModel, replacePulseModelLane, serializePulseModelRouting, splitPulseModelRouting } from "./pulseModelRouting";
import { LOCAL_PULSE_PREPICK_HINT, localPulsePrepickEligibility, PulseInteractionModePicker, PulseModelRoutingPicker, validatePulsePrepickedRoutes } from "./PulsePanel";
import { MODEL_PROFILE_COMMANDS } from "../ipc/modelProfiles";

function model(modelId: string): CanonicalModel {
  return {
    key: `frontier:provider:${modelId}`,
    kind: "frontier",
    providerId: "provider",
    modelId,
    contextMax: 128000,
    label: modelId,
    providerLabel: "Provider",
    logoKey: "provider",
    favorite: false,
    availability: "available",
    loadedServerIds: [],
    activeSessionCount: 0,
    capabilities: {},
  };
}

test("ranked fallback order is stable and each route appears once", () => {
  let routes: PulseModelRoutingEntry[] = [];
  routes = addOrUpdatePulseModel(routes, model("first"), "both");
  routes = addOrUpdatePulseModel(routes, model("second"), "subagent");
  routes = addOrUpdatePulseModel(routes, model("first"), "caveman");

  expect(routes.map((entry) => entry.modelBinding.modelId)).toEqual(["first", "second"]);
  expect(routes[0].role).toBe("caveman");
  expect(routes[1].role).toBe("subagent");

  routes = reorderPulseModel(routes, 1, -1);
  expect(routes.map((entry) => entry.modelBinding.modelId)).toEqual(["second", "first"]);
  expect(reorderPulseModel(routes, 0, -1)).toEqual(routes);
  expect(reorderPulseModel(routes, 1, 1)).toEqual(routes);
});

test("two role lists keep the same model independently and preserve reasoning within its list", () => {
  const configured = [{ ...addOrUpdatePulseModel([], model("first"), "both")[0], reasoningEffort: "custom-provider-level" }];
  const withSubagent = addOrUpdatePulseModel(configured, model("first"), "subagent");
  expect(withSubagent).toEqual([configured[0], {
    ...configured[0], role: "subagent", reasoningEffort: null,
  }]);
  const updated = addOrUpdatePulseModel(withSubagent, model("first"), "caveman");
  expect(updated[0]).toEqual({ ...configured[0], role: "caveman" });
  expect(updated[1]).toEqual(withSubagent[1]);
});

test("flat serialization always writes MAIN first and SUB-AGENT second without disturbing independent rank", () => {
  const m1 = addOrUpdatePulseModel([], model("main1"), "both")[0];
  const m2 = addOrUpdatePulseModel([], model("main2"), "caveman")[0];
  const s1 = addOrUpdatePulseModel([], model("sub1"), "subagent")[0];
  const s2 = addOrUpdatePulseModel([], model("sub2"), "subagent")[0];
  const scrambled = [s2, m2, s1, m1];
  const flat = serializePulseModelRouting([m2, m1], [s2, s1]);
  expect(flat.map((entry) => `${entry.role}:${entry.modelBinding.modelId}`)).toEqual([
    "caveman:main2", "both:main1", "subagent:sub2", "subagent:sub1",
  ]);
  expect(splitPulseModelRouting(scrambled)).toEqual({ main: [m2, m1], subagent: [s2, s1] });
  expect(pulseModelRoutingFrom({ modelRouting: scrambled })).toEqual(flat);
  expect(scrambled[0].modelBinding.modelId).toBe("sub2");
});

test("reorder and removal operate only inside the chosen lane", () => {
  let routing = [
    addOrUpdatePulseModel([], model("main1"), "caveman")[0],
    addOrUpdatePulseModel([], model("main2"), "both")[0],
    addOrUpdatePulseModel([], model("sub1"), "subagent")[0],
    addOrUpdatePulseModel([], model("sub2"), "subagent")[0],
  ];
  const subagent = splitPulseModelRouting(routing).subagent;
  routing = replacePulseModelLane(routing, "subagent", reorderPulseModel(subagent, 1, -1));
  expect(routing.map((entry) => entry.modelBinding.modelId)).toEqual(["main1", "main2", "sub2", "sub1"]);
  routing = replacePulseModelLane(routing, "main", splitPulseModelRouting(routing).main.slice(1));
  expect(routing.map((entry) => entry.modelBinding.modelId)).toEqual(["main2", "sub2", "sub1"]);
  expect(routing.map((entry) => entry.role)).toEqual(["both", "subagent", "subagent"]);
});

test("legacy Pulse primary model can be edited without mutating the snapshot", () => {
  const original = addOrUpdatePulseModel([], model("first"), "both")[0].modelBinding;
  const pulse = { modelBinding: original };
  const result = pulseModelRoutingFrom(pulse);
  expect(result).toEqual([{ modelBinding: original, role: "both" }]);
  result[0].modelBinding.modelId = "changed";
  expect(original.modelId).toBe("first");
});

test("Pulse picker shows separate Main/Sub-agent ranked rows and no Sub-agent role control", () => {
  const routes = serializePulseModelRouting(
    [addOrUpdatePulseModel([], model("main"), "both")[0]],
    [addOrUpdatePulseModel([], model("sub"), "subagent")[0]],
  );
  const html = renderToStaticMarkup(createElement(PulseModelRoutingPicker, {
    value: routes, onChange: () => undefined,
  }));
  expect(html).toContain('data-pulse-model-lane="main"');
  expect(html).toContain('data-pulse-model-lane="subagent"');
  const main = html.slice(html.indexOf('data-pulse-model-lane="main"'), html.indexOf('data-pulse-model-lane="subagent"'));
  const sub = html.slice(html.indexOf('data-pulse-model-lane="subagent"'));
  expect(main).toContain('aria-label="Model 1 role"');
  expect(sub).not.toContain('aria-label="Model 1 role"');
  expect(main).toContain('Move main down in main');
  expect(sub).toContain('Remove sub from subagent');
  expect(html).toContain('overriding the separate Sub-agent list');
});

test("Pulse interaction mode picker uses the explicit Caveman default value", () => {
  const html = renderToStaticMarkup(createElement(PulseInteractionModePicker, {
    value: "caveman", onChange: () => undefined,
  }));
  expect(html).toContain('data-pulse-interaction-mode="caveman"');
  expect(html).toContain('aria-label="Pulse interaction mode"');
  expect(html).toContain("Caveman");
});

test("Pulse routing layout uses compact rows and explicit add actions without nested cards", () => {
  const routes = serializePulseModelRouting(
    [addOrUpdatePulseModel([], model("main"), "both")[0]],
    [],
  );
  const html = renderToStaticMarkup(createElement(PulseModelRoutingPicker, {
    value: routes, onChange: () => undefined,
  }));
  expect(html).toContain("Add main model");
  expect(html).toContain("Add sub-agent model");
  expect(html).toContain('data-pulse-model-rank="1"');
  expect(html).toContain("No separate models configured.");
  expect(html).not.toContain("No model");
  expect(html).not.toContain("Model fallback order");
  expect(html).not.toContain("Rank 1");
  expect(html).not.toContain("1 ranked");
  const lane = html.slice(html.indexOf('data-pulse-model-lane="main"'), html.indexOf('data-pulse-model-lane="subagent"'));
  expect(lane).not.toContain("rounded-panel border border-[var(--glass-border)] p-2");
});

test("Pulse pre-pick checks only local models and requires backend-verified saved context", () => {
  const local: CanonicalModel = {
    ...model("unverified.gguf"), kind: "local", key: "local:local:unverified.gguf",
    providerId: "local", providerLabel: "Local", contextMax: 262_144,
  };
  expect(MODEL_PROFILE_COMMANDS.getLocalPrepickStatuses).toBe("get_local_model_prepick_statuses");
  expect(localPulsePrepickEligibility(local, null)).toEqual({ ready: false, reason: LOCAL_PULSE_PREPICK_HINT });
  expect(localPulsePrepickEligibility(local, {})).toEqual({ ready: false, reason: LOCAL_PULSE_PREPICK_HINT });
  expect(localPulsePrepickEligibility(local, { "unverified.gguf": { ready: false, reason: "never_loaded" } })).toEqual({
    ready: false, reason: `This model has not been successfully loaded with its saved settings. ${LOCAL_PULSE_PREPICK_HINT}`,
  });
  const changed = localPulsePrepickEligibility(local, { "unverified.gguf": { ready: false, reason: "profile_changed", contextMax: 65536 } });
  expect(changed.ready).toBe(false);
  if (!changed.ready) expect(changed.reason).toContain("profile changed since the last successful load");
  const invalid = localPulsePrepickEligibility(local, { "unverified.gguf": { ready: false, reason: "invalid_profile" } });
  expect(invalid.ready).toBe(false);
  if (!invalid.ready) expect(invalid.reason).toContain("saved model profile is invalid");
  expect(localPulsePrepickEligibility(local, { "unverified.gguf": { ready: true, contextMax: null } }).ready).toBe(false);
  expect(localPulsePrepickEligibility(local, { "unverified.gguf": { ready: true, contextMax: 0 } }).ready).toBe(false);
  expect(localPulsePrepickEligibility(local, { "unverified.gguf": { ready: true, contextMax: 32_768.5 } }).ready).toBe(false);
  expect(localPulsePrepickEligibility(local, { "unverified.gguf": { ready: true, contextMax: 65_536 } })).toEqual({ ready: true, contextMax: 65_536 });
  expect(localPulsePrepickEligibility(model("frontier"), null)).toEqual({ ready: true, contextMax: 128_000 });
});

test("existing local Pulse routes are rejected while unverified and normalized to validated profile ctxSize", () => {
  const local: PulseModelRoutingEntry = {
    modelBinding: { kind: "local", providerId: "local", modelId: "test.gguf", contextMax: 1 },
    role: "both", reasoningEffort: null,
  };
  const frontier = addOrUpdatePulseModel([], model("frontier"), "subagent")[0];
  const current = [local, frontier];
  const pending = validatePulsePrepickedRoutes(current, null);
  expect(pending.routes).toEqual([]);
  expect(pending.error).toContain(LOCAL_PULSE_PREPICK_HINT);
  const changed = validatePulsePrepickedRoutes(current, { "test.gguf": { ready: false, reason: "profile_changed", contextMax: 131_072 } });
  expect(changed.routes).toEqual([]);
  expect(changed.error).toContain("profile changed");
  const verified = validatePulsePrepickedRoutes(current, { "test.gguf": { ready: true, contextMax: 131_072 } });
  expect(verified.error).toBeNull();
  expect(verified.routes[0].modelBinding.contextMax).toBe(131_072);
  expect(verified.routes[1]).toEqual(frontier);
  expect(current[0].modelBinding.contextMax).toBe(1);
});
