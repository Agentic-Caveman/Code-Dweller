import { describe, expect, test } from "bun:test";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { ComposerModelPicker } from "./ComposerModelPicker";

describe("ComposerModelPicker", () => {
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
});
