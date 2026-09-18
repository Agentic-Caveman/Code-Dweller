import { describe, expect, test } from "bun:test";
import { useModelCatalogStore } from "./modelCatalogStore";

describe("model catalog store", () => {
  test("stores source snapshots and derives the same keys for MCC and composer", () => {
    const store = useModelCatalogStore.getState();
    store.reset();
    store.setSources({
      localModels: [
        {
          id: "local.gguf",
          name: "Local",
          path: "local.gguf",
          sizeBytes: 1,
          sizeMb: 1,
          lastModified: "2026-01-01",
          quant: "Q4",
          family: "local",
          isMmproj: false,
          isEmbeddingCandidate: false,
          layerCount: 1,
          contextLength: 4096,
          metadataAvailable: true,
        },
      ],
      localServers: [],
      frontierProviders: [],
      subscriptionProviders: {},
      favorites: new Set(["local:local:local.gguf"]),
    });

    const first = useModelCatalogStore.getState().catalog;
    const second = useModelCatalogStore.getState().catalog;
    expect(first.models.map((model) => model.key)).toEqual(second.models.map((model) => model.key));
    expect(first.models[0]).toMatchObject({ key: "local:local:local.gguf", favorite: true });
  });

  test("a favorite stays pending until its own provider answers, then resolves", () => {
    const store = useModelCatalogStore.getState();
    store.reset();
    const sync = (confirmedSources: Set<string>, models: { id: string; label: string; context_window: number }[]) =>
      useModelCatalogStore.getState().setSources({
        localModels: [],
        localServers: [],
        frontierProviders: [],
        subscriptionProviders: {
          chatgpt: { label: "ChatGPT Subscription", connected: true, models },
        },
        favorites: new Set(["subscription:chatgpt:gpt-5.6-luna"]),
        confirmedSources,
      });
    const row = () =>
      useModelCatalogStore.getState().catalog.modelsByKey["subscription:chatgpt:gpt-5.6-luna"];

    // Everything else has landed; this provider has not.
    sync(new Set(["local", "frontier"]), []);
    expect(row().pending).toBe(true);
    expect(row().missing).toBeUndefined();

    // It answers, and the model is there: a real row, not a ghost.
    sync(new Set(["local", "frontier", "subscription:chatgpt"]), [
      { id: "gpt-5.6-luna", label: "gpt-5.6-luna", context_window: 272_000 },
    ]);
    expect(row().missing).toBeUndefined();
    expect(row().pending).toBeUndefined();
    expect(row().favorite).toBe(true);
  });

  test("a provider that answers without the model is what marks it gone", () => {
    const store = useModelCatalogStore.getState();
    store.reset();
    useModelCatalogStore.getState().setSources({
      localModels: [],
      localServers: [],
      frontierProviders: [],
      subscriptionProviders: {
        chatgpt: { label: "ChatGPT Subscription", connected: true, models: [] },
      },
      favorites: new Set(["subscription:chatgpt:gpt-5.6-luna"]),
      confirmedSources: new Set(["subscription:chatgpt"]),
    });
    expect(
      useModelCatalogStore.getState().catalog.modelsByKey["subscription:chatgpt:gpt-5.6-luna"].missing,
    ).toBe(true);
  });
});
