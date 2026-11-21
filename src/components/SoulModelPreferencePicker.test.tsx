import { afterEach, expect, test } from "bun:test";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { act, create, type ReactTestRenderer } from "react-test-renderer";
import type { CanonicalModel } from "../models/modelCatalog";
import type { SoulView } from "../ipc/souls";
import { useModelCatalogStore } from "../models/modelCatalogStore";
import { useWorkshopStore } from "../stores/workshopStore";
import { Dropdown } from "./ui/Dropdown";
import { SoulModelPreferencePicker, reorderSoulModelPreferences, soulPreferenceForModel, SOUL_NO_MODEL_PREFERENCE, SOUL_LOCAL_PREPICK_HINT } from "./SoulModelPreferencePicker";

// React Test Renderer exercises Zustand's client subscriptions, unlike SSR,
// which intentionally reads the store's server snapshot rather than updates.
(globalThis as typeof globalThis & { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const local: CanonicalModel = {
  key: "local:local:qwen.gguf", modelId: "qwen.gguf", label: "Qwen GGUF",
  kind: "local", providerId: "local", providerLabel: "Local", logoKey: "local",
  favorite: true, availability: "available", loadedServerIds: [], activeSessionCount: 0,
  capabilities: {}, contextMax: 262_144,
};

const frontier: CanonicalModel = {
  key: "frontier:provider:sonnet", modelId: "sonnet", label: "Sonnet",
  kind: "frontier", providerId: "provider", providerLabel: "Provider", logoKey: "provider",
  favorite: false, availability: "available", loadedServerIds: [], activeSessionCount: 0,
  capabilities: {}, contextMax: 200_000,
  reasoningCapability: { discovery: "exact", efforts: ["low", "high"] },
};

const soul: SoulView = {
  id: "CODING", displayName: "Coding", description: "Code edits", promptFile: "CODING.md",
  promptExists: true, tags: [], tools: [], permittedTools: [], memoryAccess: false,
  enabled: true, canonical: false, structural: false,
  activeVersion: "default", activeVersionName: "Default",
  modelPreferences: [],
};

function showModels(...models: CanonicalModel[]) {
  useModelCatalogStore.setState({ catalog: {
    models, modelsByKey: Object.fromEntries(models.map((model) => [model.key, model])),
    providers: [], providersById: {},
  } });
}

afterEach(() => useModelCatalogStore.getState().reset());

test("Soul local pre-pick fails closed until a successful validated load and uses saved ctxSize", () => {
  expect(soulPreferenceForModel(local, null)).toEqual({ preference: null, error: SOUL_LOCAL_PREPICK_HINT });
  expect(soulPreferenceForModel(local, { "qwen.gguf": { ready: false, reason: "never_loaded", contextMax: 8192 } }).error)
    .toContain("not been successfully loaded");
  expect(soulPreferenceForModel(local, { "qwen.gguf": { ready: false, reason: "profile_changed", contextMax: 65536 } }).error)
    .toContain("profile changed");
  expect(soulPreferenceForModel(local, null).error).not.toContain("adding it to Pulse");
  expect(soulPreferenceForModel(local, null).error).toContain("selecting it for this Soul");
  expect(soulPreferenceForModel(local, { "qwen.gguf": { ready: true, contextMax: null } }).preference).toBeNull();
  expect(soulPreferenceForModel(local, { "qwen.gguf": { ready: true, contextMax: 0 } }).preference).toBeNull();
  const selected = soulPreferenceForModel(local, { "qwen.gguf": { ready: true, contextMax: 65_536 } });
  expect(selected.error).toBeNull();
  expect(selected.preference?.modelBinding).toEqual({
    kind: "local", providerId: "local", modelId: "qwen.gguf", contextMax: 65_536,
  });
  // The raw GGUF context (262k) is not allowed to leak into Soul persistence.
  expect(selected.preference?.modelBinding.contextMax).not.toBe(local.contextMax);
});

test("Frontier pre-pick does not need local readiness or invent role assignments", () => {
  const selected = soulPreferenceForModel(frontier, null);
  expect(selected).toEqual({ preference: {
    modelBinding: { kind: "frontier", providerId: "provider", modelId: "sonnet", contextMax: 200_000 },
    reasoningEffort: null,
  }, error: null });
  const kept = soulPreferenceForModel(frontier, null, { ...selected.preference!, reasoningEffort: "high" });
  expect(kept.preference?.reasoningEffort).toBe("high");
  expect(soulPreferenceForModel({ ...frontier, contextMax: null }, null).preference?.modelBinding.contextMax)
    .toBe(128_000);
  expect("role" in (selected.preference ?? {})).toBe(false);
});

test("Soul card shows priority order, per-model reasoning, reorder controls and Add model", async () => {
  showModels(frontier, local);
  let renderer!: ReactTestRenderer;
  await act(async () => {
    renderer = create(createElement(SoulModelPreferencePicker, { soul: {
      ...soul, modelPreferences: [
        { modelBinding: { kind: "frontier", providerId: "provider", modelId: "sonnet", contextMax: 200_000 }, reasoningEffort: "high" },
        { modelBinding: { kind: "local", providerId: "local", modelId: "qwen.gguf", contextMax: 65_536 }, reasoningEffort: null },
      ],
    } }));
  });
  const markup = JSON.stringify(renderer.toJSON());
  expect(markup).toContain('"data-soul-model-preference":"CODING"');
  expect(markup).toContain("Sonnet");
  expect(markup).toContain("Qwen GGUF");
  expect(markup).toContain("High");
  expect(markup).toContain('"data-soul-model-rank":1');
  expect(markup).toContain('"data-soul-model-rank":2');
  expect(markup).toContain('"aria-label":"Model 1 reasoning for Soul Coding"');
  expect(markup).toContain('"aria-label":"Move Sonnet down in Soul Coding"');
  expect(markup).toContain('"aria-label":"Move Qwen GGUF up in Soul Coding"');
  expect(markup).toContain('"aria-label":"Remove Sonnet from Soul Coding"');
  expect(markup).toContain("Add model");
  expect(markup).not.toContain("Reserved for spawned sub-agent work");
  await act(async () => renderer.unmount());
});

test("Soul reasoning dropdown orders Codex efforts and excludes harness Ultra while describing Auto", async () => {
  const codex: CanonicalModel = {
    ...frontier,
    key: "subscription:chatgpt:gpt-6.2-sol",
    kind: "subscription",
    providerId: "chatgpt",
    providerLabel: "ChatGPT",
    modelId: "gpt-6.2-sol",
    label: "GPT-6.2-Sol",
    reasoningCapability: { discovery: "exact", efforts: ["ultra", "max", "xhigh", "high", "medium", "low"] },
  };
  showModels(codex);
  let renderer!: ReactTestRenderer;
  await act(async () => {
    renderer = create(createElement(SoulModelPreferencePicker, { soul: {
      ...soul,
      modelPreferences: [{ modelBinding: { kind: "subscription", providerId: "chatgpt", modelId: "gpt-6.2-sol", contextMax: 200_000 }, reasoningEffort: null }],
    } }));
  });
  const picker = renderer.root.findAllByType(Dropdown).find((dropdown) => dropdown.props.ariaLabel === "Model 1 reasoning for Soul Coding");
  expect(picker).toBeDefined();
  expect(picker!.props.options.map((option: { value: string }) => option.value)).toEqual(["", "low", "medium", "high", "xhigh", "max"]);
  expect(picker!.props.options[0].label).toContain("Provider default");
  await act(async () => renderer.unmount());
});

test("Soul reorder helper exchanges adjacent ranks and leaves the source array unchanged", () => {
  const first = soulPreferenceForModel(frontier, null).preference!;
  const second = soulPreferenceForModel(local, { "qwen.gguf": { ready: true, contextMax: 65_536 } }).preference!;
  const initial = [first, second];
  expect(reorderSoulModelPreferences(initial, 0, 1)).toEqual([second, first]);
  expect(reorderSoulModelPreferences(initial, 1, -1)).toEqual([second, first]);
  expect(reorderSoulModelPreferences(initial, 0, -1)).toEqual(initial);
  expect(reorderSoulModelPreferences(initial, 1, 1)).toEqual(initial);
  expect(initial).toEqual([first, second]);
});

test("Soul move, reasoning and remove controls submit the full ordered list", async () => {
  const backup: CanonicalModel = { ...frontier, key: "frontier:provider:opus", modelId: "opus", label: "Opus" };
  const first = soulPreferenceForModel(frontier, null).preference!;
  const second = { ...soulPreferenceForModel(backup, null).preference!, reasoningEffort: "low" };
  showModels(frontier, backup);
  const previousSave = useWorkshopStore.getState().setSoulModelPreferences;
  const writes: Array<{ id: string; preferences: typeof soul.modelPreferences }> = [];
  useWorkshopStore.setState({ setSoulModelPreferences: async (id, preferences) => {
    writes.push({ id, preferences });
    return true;
  } });
  let renderer: ReactTestRenderer | null = null;
  try {
    await act(async () => {
      renderer = create(createElement(SoulModelPreferencePicker, { soul: { ...soul, modelPreferences: [first, second] } }));
    });
    await act(async () => {
      renderer!.root.findByProps({ "aria-label": "Move Sonnet down in Soul Coding" }).props.onClick();
    });
    expect(writes.at(-1)).toEqual({ id: "CODING", preferences: [second, first] });
    await act(async () => {
      renderer!.root.findByProps({ "aria-label": "Remove Sonnet from Soul Coding" }).props.onClick();
    });
    expect(writes.at(-1)).toEqual({ id: "CODING", preferences: [second] });
    await act(async () => {
      renderer!.root.findAllByType(Dropdown).find((item) => item.props.ariaLabel === "Model 2 reasoning for Soul Coding")!.props.onChange("high");
    });
    expect(writes.at(-1)).toEqual({
      id: "CODING",
      preferences: [first, { ...second, reasoningEffort: "high" }],
    });
  } finally {
    if (renderer) await act(async () => renderer!.unmount());
    useWorkshopStore.setState({ setSoulModelPreferences: previousSave });
  }
});

test("No Soul preference remains unset, with no forced role or model", () => {
  showModels(local, frontier);
  const markup = renderToStaticMarkup(createElement(SoulModelPreferencePicker, { soul }));
  expect(markup).toContain(SOUL_NO_MODEL_PREFERENCE.replaceAll("'", "&#x27;"));
  expect(markup).toContain("Add model");
  expect(markup).not.toContain("data-soul-model-rank");
  expect(markup).not.toContain('aria-label="Remove');
  expect(markup).not.toContain("Main chat + sub-agents share this model");
});

test("Previously saved local Soul preference is marked unverified until a readiness lookup", async () => {
  showModels(local);
  let renderer!: ReactTestRenderer;
  await act(async () => {
    renderer = create(createElement(SoulModelPreferencePicker, { soul: {
      ...soul, modelPreferences: [{
        modelBinding: { kind: "local", providerId: "local", modelId: "qwen.gguf", contextMax: 4096 },
        reasoningEffort: null,
      }],
    } }));
  });
  const markup = JSON.stringify(renderer.toJSON());
  expect(markup).toContain("Qwen GGUF");
  expect(markup).toContain("Unverified local model");
  expect(markup).toContain("Model Control Center");
  expect(markup).toContain("selecting it for this Soul");
  expect(markup).not.toContain("adding it to Pulse");
  await act(async () => renderer.unmount());
});
