import { describe, expect, test } from "bun:test";
import { buildCanonicalCatalog, canonicalModelKey, type CatalogSources } from "../../models/modelCatalog";
import { groupFrontierProviders } from "../chat/composer/composerModelPickerModel";
import { frontierProviderViews, localModelViews, localServerStatus } from "./modelControlViews";

const sources: CatalogSources = {
  localModels: [
    { id: "atlas", name: "Atlas", path: "atlas", sizeBytes: 1, sizeMb: 1, lastModified: "", quant: "Q4", family: "atlas", role: "llm", displayName: "Atlas", paramsLabel: "7B", organization: null, architecture: "llama", isMmproj: false, isEmbeddingCandidate: false, layerCount: 1, contextLength: 4096, metadataAvailable: true },
    { id: "luna", name: "Luna", path: "luna", sizeBytes: 1, sizeMb: 1, lastModified: "", quant: "Q4", family: "luna", role: "llm", displayName: "Luna", paramsLabel: "7B", organization: null, architecture: "llama", isMmproj: false, isEmbeddingCandidate: false, layerCount: 1, contextLength: 4096, metadataAvailable: true },
  ],
  localServers: [{ serverId: "server-1", modelId: "luna", endpoint: "", healthy: true, loaded: true, healthReady: true, activeOwners: [{ requestId: "r1", sessionId: "session-a", requiredContext: 4096 }], unloadFailed: false }],
  frontierProviders: [{ id: "openai", label: "OpenAI API", description: "", kind: "api-key", enabled: true, connected: true, models: [{ id: "gpt-5", name: "GPT-5", provider: "openai", contextWindow: 128000 }], modelCount: 1 }],
  subscriptionProviders: { chatgpt: { label: "ChatGPT Subscription", connected: true, models: [{ id: "gpt-5-chat", label: "GPT-5 Chat", context_window: 128000 }] } },
  favorites: new Set([canonicalModelKey("frontier", "openai", "gpt-5")]),
};

describe("MCC model views", () => {
  const catalog = buildCanonicalCatalog(sources);

  test("keeps local models/server state separate and loaded first", () => {
    const views = localModelViews(catalog);
    expect(views.map((view) => view.model.modelId)).toEqual(["luna", "atlas"]);
    expect(views[0]).toMatchObject({ loaded: true, serverIds: ["server-1"], activeSessionCount: 1 });
    expect(views.every((view) => view.model.kind === "local")).toBe(true);
  });

  test("groups frontier and subscription models by provider", () => {
    const providers = frontierProviderViews(catalog);
    expect(providers.map((provider) => provider.providerId)).toEqual(["chatgpt", "openai"]);
    expect(providers.find((provider) => provider.providerId === "openai")?.models[0].key).toBe("frontier:openai:gpt-5");
    expect(providers.every((provider) => provider.models.every((model) => model.kind !== "local"))).toBe(true);
  });

  test("groups the same way from a model list alone", () => {
    // The MCC rail holds models, not a catalog. Grouping them through a catalog
    // stub with an empty provider table returned nothing, so the Frontier tab
    // said "no providers connected" with both providers connected.
    const stub = { models: catalog.models, providers: [], modelsByKey: {}, providersById: {} };
    expect(frontierProviderViews(stub)).toEqual([]);

    // The rail groups through the composer picker's model now, so the two
    // lists cannot drift on ordering, favourites or what "connected" means.
    const groups = groupFrontierProviders(catalog.models);
    expect(groups.map((group) => group.providerId)).toEqual(["chatgpt", "openai"]);
    expect(groups.find((group) => group.providerId === "openai")?.models[0].key).toBe("frontier:openai:gpt-5");
    expect(groups.every((group) => group.models.every((model) => model.kind !== "local"))).toBe(true);
    expect(groups.every((group) => group.connected)).toBe(true);
  });

  test("a disconnected provider still lists its models, marked as such", () => {
    // Hiding them would make the tab claim a provider has no models when it has
    // models it cannot currently reach.
    const offline = buildCanonicalCatalog({
      ...sources,
      subscriptionProviders: { chatgpt: { ...sources.subscriptionProviders.chatgpt, connected: false } },
    });
    const chatgpt = groupFrontierProviders(offline.models).find((group) => group.providerId === "chatgpt");
    expect(chatgpt?.models).toHaveLength(1);
    expect(chatgpt?.connected).toBe(false);
    expect(chatgpt?.models[0].availability).toBe("disconnected");
  });

  test("does not label an orphan as idle", () => {
    expect(localServerStatus({ ...sources.localServers[0], loaded: false, orphanPid: 1234 })).toBe("eject-failed");
  });
});
