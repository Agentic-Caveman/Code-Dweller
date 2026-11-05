import { describe, expect, test } from "bun:test";
import { modeForWidth } from "../src/components/chat/composer/composerControlLayout";
import { frontierProviderViews, localModelViews } from "../src/components/mcc/modelControlViews";
import { buildCanonicalCatalog, canonicalModelKey, type CatalogSources } from "../src/models/modelCatalog";

function localModel(id: string, name: string, family: string) {
  return {
    id,
    name,
    path: id,
    sizeBytes: 1,
    sizeMb: 1,
    lastModified: "2026-08-09T00:00:00Z",
    quant: "Q4_K_M",
    family,
    // The library classifies every file now; only `llm` reaches a model list.
    role: "llm",
    displayName: name,
    paramsLabel: "7B",
    organization: null,
    architecture: "llama",
    isMmproj: false,
    isEmbeddingCandidate: false,
    layerCount: 32,
    contextLength: 16_384,
    metadataAvailable: true,
  };
}

const sources: CatalogSources = {
  localModels: [
    localModel("C:/models/luna.gguf", "Luna", "luna"),
    localModel("C:/models/atlas.gguf", "Atlas", "atlas"),
  ],
  localServers: [
    {
      serverId: "local-1",
      modelId: "C:/models/luna.gguf",
      endpoint: "http://127.0.0.1:9001",
      healthy: true,
      loaded: true,
      healthReady: true,
      activeOwners: [{ requestId: "request-a", sessionId: "session-a", requiredContext: 8_000 }],
      unloadFailed: false,
    },
    {
      serverId: "local-2",
      modelId: "C:/models/luna.gguf",
      endpoint: "http://127.0.0.1:9002",
      healthy: true,
      loaded: true,
      healthReady: true,
      activeOwners: [{ requestId: "request-b", sessionId: "session-b", requiredContext: 8_000 }],
      unloadFailed: false,
    },
    {
      serverId: "local-3",
      modelId: "C:/models/atlas.gguf",
      endpoint: "http://127.0.0.1:9003",
      healthy: true,
      loaded: false,
      healthReady: false,
      activeOwners: [],
      unloadFailed: false,
    },
  ],
  frontierProviders: [
    {
      id: "openai",
      label: "OpenAI API",
      description: "API",
      kind: "api-key",
      enabled: true,
      connected: true,
      models: [{ id: "gpt-5", name: "GPT-5", provider: "openai", contextWindow: 200_000 }],
      modelCount: 1,
    },
    {
      id: "anthropic",
      label: "Anthropic API",
      description: "API",
      kind: "api-key",
      enabled: true,
      connected: false,
      models: [{ id: "claude", name: "Claude", provider: "anthropic", contextWindow: 200_000 }],
      modelCount: 1,
    },
  ],
  subscriptionProviders: {
    chatgpt: {
      label: "ChatGPT Subscription",
      connected: true,
      models: [{ id: "gpt-5-chat", label: "GPT-5 Chat", context_window: 128_000 }],
    },
  },
  favorites: new Set(),
};

describe("canonical catalog production integration", () => {
  test("MCC and composer consume the same loaded-first/provider-first model keys", () => {
    const catalog = buildCanonicalCatalog(sources);
    const mccKeys = [
      ...localModelViews(catalog).map((view) => view.model.key),
      ...frontierProviderViews(catalog).flatMap((provider) => provider.models.map((model) => model.key)),
    ].sort();

    expect(mccKeys).toEqual(catalog.models.map((model) => model.key).sort());
    expect(localModelViews(catalog).map((view) => view.model.label)).toEqual(["Luna", "Atlas"]);
    expect(localModelViews(catalog)[0]).toMatchObject({ loaded: true, serverIds: ["local-1", "local-2"], activeSessionCount: 2 });
    expect(localModelViews(catalog)[1]).toMatchObject({ loaded: false, serverIds: [] });
    expect(frontierProviderViews(catalog).map((provider) => provider.providerId)).toEqual(["anthropic", "chatgpt", "openai"]);
  });

  test("every canonical model can be favorited and disconnected bindings remain visible", () => {
    const base = buildCanonicalCatalog(sources);
    const catalog = buildCanonicalCatalog({ ...sources, favorites: new Set(base.models.map((model) => model.key)) });

    for (const model of catalog.models) {
      expect(model.favorite).toBe(true);
    }
    const disconnected = catalog.models.find((model) => model.key === canonicalModelKey("frontier", "anthropic", "claude"));
    expect(disconnected).toMatchObject({ availability: "disconnected", providerId: "anthropic", logoKey: "anthropic" });
  });

  test("responsive controls preserve the selected provider logo at every width", () => {
    const catalog = buildCanonicalCatalog(sources);
    const selected = catalog.models.find((model) => model.key === "subscription:chatgpt:gpt-5-chat");
    expect(selected?.logoKey).toBe("chatgpt");
    expect(modeForWidth(720)).toBe("full");
    expect(modeForWidth(560)).toBe("compact");
    expect(modeForWidth(420)).toBe("tight");
  });

  test("fast mode is offered where the route has a fast tier and nowhere else", () => {
    const catalog = buildCanonicalCatalog({
      ...sources,
      subscriptionProviders: {
        chatgpt: {
          label: "ChatGPT Subscription",
          connected: true,
          models: [
            // The account catalog is the authority on the subscription.
            { id: "gpt-5.6-sol", label: "GPT-5.6-Sol", context_window: 272_000, supports_fast: true },
            { id: "gpt-6-sol", label: "GPT-6-Sol", context_window: 272_000, supports_fast: false },
          ],
        },
        "claude-subscription": {
          label: "Claude Pro/Max",
          connected: true,
          // Anthropic's list carries no tier; the documented models answer.
          models: [
            { id: "claude-opus-5", label: "Claude Opus 5", context_window: 1_000_000 },
            { id: "claude-sonnet-5", label: "Claude Sonnet 5", context_window: 1_000_000 },
          ],
        },
      },
    });
    const fast = (key: string) => catalog.modelsByKey[key]?.supportsFast;
    expect(fast(canonicalModelKey("frontier", "openai", "gpt-5"))).toBe(true);
    expect(fast(canonicalModelKey("frontier", "anthropic", "claude"))).toBe(false);
    expect(fast(canonicalModelKey("subscription", "chatgpt", "gpt-5.6-sol"))).toBe(true);
    expect(fast(canonicalModelKey("subscription", "chatgpt", "gpt-6-sol"))).toBe(false);
    expect(fast(canonicalModelKey("subscription", "claude-subscription", "claude-opus-5"))).toBe(true);
    expect(fast(canonicalModelKey("subscription", "claude-subscription", "claude-sonnet-5"))).toBe(false);
    expect(fast(canonicalModelKey("local", "local", "C:/models/luna.gguf"))).toBeFalsy();
  });
});
