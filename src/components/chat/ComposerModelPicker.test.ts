import { describe, expect, test } from "bun:test";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { ComposerModelPicker } from "./ComposerModelPicker";
import { FrontierModelsSection } from "../mcc/FrontierModelsSection";
import { buildCanonicalCatalog } from "../../models/modelCatalog";
import { sortPickerModels } from "./composer/composerModelPickerModel";

describe("ComposerModelPicker", () => {
  test("Cline catalog preserves context limits and labels only promotional routes Free on both surfaces", () => {
    const models = buildCanonicalCatalog({
      localModels: [], localServers: [], frontierProviders: [],
      favorites: new Set(["subscription:cline-pass:cline-free/mimo-v2.6-flash", "subscription:cline-pass:cline-pass/mimo-v2.6-flash"]),
      subscriptionProviders: {
        "cline-pass": {
          label: "Cline Pass", connected: true,
          models: [
            { id: "cline-pass/mimo-v2.6-flash", label: "MiMo Flash", context_window: 1050000, max_output_tokens: 131072 },
            { id: "cline-free/mimo-v2.6-flash", label: "MiMo Flash", context_window: 1050000, max_output_tokens: 131072, is_free: true },
          ],
        },
      },
    }).models;
    expect(models.every((model) => model.contextMax === 1050000 && model.maxOutputTokens === 131072)).toBe(true);
    expect(sortPickerModels(models, "free")[0].modelId).toBe("cline-free/mimo-v2.6-flash");
    const picker = renderToStaticMarkup(createElement(ComposerModelPicker, {
      models, open: true, onClose: () => {}, onToggle: () => {}, onSelect: () => {}, onToggleFavorite: () => {},
    }));
    const rail = renderToStaticMarkup(createElement(FrontierModelsSection, { models, searching: true }));
    for (const html of [picker, rail]) {
      expect(html).toContain(">Free</span>");
      expect(html).toContain(">Sub</span>");
      expect(html).toContain("cline-free/mimo-v2.6-flash");
    }
    expect(rail).toContain("1,050,000 ctx");
  });

  test("renders the three top-level accordion sections and universal favorite controls", () => {
    const html = renderToStaticMarkup(createElement(ComposerModelPicker, {
      models: [{
        key: "local:local:luna",
        modelId: "luna",
        label: "Luna",
        kind: "local",
        providerId: "local",
        providerLabel: "Local",
        logoKey: "local",
        favorite: true,
        availability: "available",
        loadedServerIds: ["local-1"],
        activeSessionCount: 1,
        capabilities: {},
        contextMax: 4096,
      }],
      open: true,
      onClose: () => undefined,
      onToggle: () => undefined,
      onSelect: () => undefined,
      onToggleFavorite: () => undefined,
    }));
    expect(html).toContain("Favorites");
    expect(html).toContain("Local");
    expect(html).toContain("Frontier");
    expect(html).toContain("IN USE");
    expect(html).toContain("Remove Luna from favorites");
    // A local model is reached one way; an access-path badge on it would be
    // noise claiming a distinction that does not exist.
    expect(html).not.toContain("data-model-access-path");
  });

  test("the same model over two access paths is distinguishable in Favorites", () => {
    // Favorites is the section the picker opens on, and it has no provider
    // headers. Claude Opus 5 over an Anthropic API key and over Claude Pro/Max
    // share a label, and `claude-subscription` shares Anthropic's logo, so
    // without the badge these two rows are identical and the choice between
    // them is a coin flip that surfaces as a route asking for an API key.
    const base = {
      modelId: "claude-opus-5",
      label: "Claude Opus 5",
      logoKey: "anthropic",
      favorite: true,
      availability: "available" as const,
      loadedServerIds: [],
      activeSessionCount: 0,
      capabilities: {},
      contextMax: 1_000_000,
    };
    const html = renderToStaticMarkup(createElement(ComposerModelPicker, {
      models: [
        { ...base, key: "frontier:anthropic:claude-opus-5", kind: "frontier", providerId: "anthropic", providerLabel: "Anthropic" },
        { ...base, key: "subscription:claude-subscription:claude-opus-5", kind: "subscription", providerId: "claude-subscription", providerLabel: "Claude Pro/Max" },
      ],
      open: true,
      onClose: () => undefined,
      onToggle: () => undefined,
      onSelect: () => undefined,
      onToggleFavorite: () => undefined,
    }));
    expect(html).toContain('data-model-access-path="api-key"');
    expect(html).toContain('data-model-access-path="subscription"');
  });

  test("Pulse-only model disabled reasons keep favorite local rows visible and aria-disabled", () => {
    const local = {
      key: "local:local:models/unverified.gguf", modelId: "models/unverified.gguf",
      label: "Unverified GGUF", kind: "local" as const,
      providerId: "local", providerLabel: "Local", logoKey: "local",
      favorite: true, availability: "available" as const,
      loadedServerIds: [], activeSessionCount: 0,
      capabilities: {}, contextMax: 262144, // GGUF number must not imply eligibility
    };
    const onClose = () => undefined;
    const onToggle = () => undefined;
    const onSelect = () => undefined;
    const onToggleFavorite = () => undefined;
    const reason = "Load this model successfully once in Model Control Center before adding it to Pulse.";
    const pulse = renderToStaticMarkup(createElement(ComposerModelPicker, {
      models: [local], open: true, onClose, onToggle, onSelect, onToggleFavorite,
      modelDisabledReason: (model) => model.kind === "local" ? reason : null,
    }));
    expect(pulse).toContain('data-model-picker-row="local:local:models/unverified.gguf"');
    expect(pulse).toContain('data-model-prepick-disabled="true"');
    expect(pulse).toContain('aria-disabled="true"');
    expect(pulse).toContain(reason);
    expect(pulse).toContain("cursor-not-allowed");

    // The ordinary composer passes no Pulse-specific gate and retains its
    // existing manual local load/selection behavior.
    const normal = renderToStaticMarkup(createElement(ComposerModelPicker, {
      models: [local], open: true, onClose, onToggle, onSelect, onToggleFavorite,
    }));
    expect(normal).not.toContain('data-model-prepick-disabled="true"');
    expect(normal).not.toContain('aria-disabled="true"');
    expect(normal).not.toContain(reason);
  });
});
