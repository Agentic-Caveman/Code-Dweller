import { describe, expect, test } from "bun:test";
import {
  buildCanonicalCatalog,
  canonicalModelKey,
  favoriteAliases,
  localLogoKey,
  type CatalogSources,
} from "./modelCatalog";

const sources: CatalogSources = {
  localModels: [
    {
      id: "C:/models/luna.gguf",
      name: "Luna",
      path: "C:/models/luna.gguf",
      sizeBytes: 1,
      sizeMb: 1,
      lastModified: "2026-08-01T00:00:00Z",
      quant: "Q4_K_M",
      family: "luna",
      role: "llm",
      displayName: "Luna",
      paramsLabel: "7B",
      organization: null,
      architecture: "llama",
      isMmproj: false,
      isEmbeddingCandidate: false,
      layerCount: 32,
      contextLength: 32768,
      metadataAvailable: true,
    },
    {
      id: "C:/models/mmproj.gguf",
      name: "mmproj",
      path: "C:/models/mmproj.gguf",
      sizeBytes: 1,
      sizeMb: 1,
      lastModified: "2026-08-01T00:00:00Z",
      quant: "Q4",
      family: "projector",
      role: "mmproj",
      displayName: "mmproj",
      paramsLabel: null,
      organization: null,
      architecture: "clip",
      isMmproj: true,
      isEmbeddingCandidate: false,
      layerCount: 1,
      contextLength: 0,
      metadataAvailable: true,
    },
    {
      id: "C:/models/atlas.gguf",
      name: "Atlas",
      path: "C:/models/atlas.gguf",
      sizeBytes: 1,
      sizeMb: 1,
      lastModified: "2026-07-01T00:00:00Z",
      quant: "Q4_K_M",
      family: "atlas",
      role: "llm",
      displayName: "Atlas",
      paramsLabel: "13B",
      organization: null,
      architecture: "llama",
      isMmproj: false,
      isEmbeddingCandidate: false,
      layerCount: 40,
      contextLength: 65536,
      metadataAvailable: false,
    },
  ],
  localServers: [
    {
      serverId: "local-1",
      modelId: "C:/models/luna.gguf",
      endpoint: "http://127.0.0.1:9001",
      healthy: true,
      loaded: true,
      healthReady: true,
      activeOwners: [
        { requestId: "r1", sessionId: "session-a", requiredContext: 32768 },
        { requestId: "r2", sessionId: "session-b", requiredContext: 32768 },
      ],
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
      models: [
        { id: "gpt-5", name: "GPT-5", provider: "openai", contextWindow: 200000 },
      ],
      modelCount: 1,
    },
  ],
  subscriptionProviders: {
    chatgpt: {
      label: "ChatGPT Subscription",
      connected: true,
      models: [{
        id: "gpt-5-chat",
        label: "GPT-5 Chat",
        context_window: 128000,
        max_context_window: 1000000,
        supported_reasoning_efforts: ["low", "high"],
        default_reasoning_effort: "high",
      }],
    },
  },
  favorites: new Set([
    canonicalModelKey("local", "local", "C:/models/luna.gguf"),
    "frontier:anthropic:claude-unknown",
  ]),
};

describe("canonical model catalog", () => {
  test("normalizes local, API, and subscription sources without duplicate local records", () => {
    const catalog = buildCanonicalCatalog(sources);

    expect(catalog.models.map((model) => model.key)).toEqual([
      "local:local:C:/models/atlas.gguf",
      "local:local:C:/models/luna.gguf",
      "frontier:openai:gpt-5",
      "subscription:chatgpt:gpt-5-chat",
      "frontier:anthropic:claude-unknown",
    ]);
    expect(catalog.models.filter((model) => model.modelId === "C:/models/luna.gguf")).toHaveLength(1);
    expect(catalog.models.find((model) => model.key === "local:local:C:/models/luna.gguf")).toMatchObject({
      loadedServerIds: ["local-1"],
      activeSessionCount: 2,
      availability: "available",
    });
  });

  test("keeps provider and model ordering deterministic and preserves unavailable favorites", () => {
    const catalog = buildCanonicalCatalog({ ...sources, favorites: new Set(["frontier:anthropic:claude-unknown"]) });

    expect(catalog.providers.map((provider) => provider.id)).toEqual(["anthropic", "chatgpt", "local", "openai"]);
    expect(catalog.models[0].key).toBe("local:local:C:/models/atlas.gguf");
    expect(catalog.models.at(-1)).toMatchObject({
      key: "frontier:anthropic:claude-unknown",
      availability: "unavailable",
      favorite: true,
    });
  });

  test("an unresolved favorite is missing once its own source has answered", () => {
    const catalog = buildCanonicalCatalog({
      ...sources,
      confirmedSources: new Set(["subscription:chatgpt"]),
      favorites: new Set(["subscription:chatgpt:gpt-5.6-luna"]),
    });
    const model = catalog.modelsByKey["subscription:chatgpt:gpt-5.6-luna"];
    expect(model.missing).toBe(true);
    expect(model.pending).toBeUndefined();
  });

  test("an unresolved favorite is pending, not missing, until its source answers", () => {
    const catalog = buildCanonicalCatalog({
      ...sources,
      confirmedSources: new Set(),
      favorites: new Set(["subscription:chatgpt:gpt-5.6-luna"]),
    });
    const model = catalog.modelsByKey["subscription:chatgpt:gpt-5.6-luna"];
    // "We have not looked yet" must never render as "this model is gone".
    expect(model.pending).toBe(true);
    expect(model.missing).toBeUndefined();
  });

  test("another provider answering says nothing about this one", () => {
    // The bug this replaces: one settled source marked the whole catalog
    // looked-at, so a subscription still fetching had its favourites struck
    // through by a local library scan that finished first.
    const catalog = buildCanonicalCatalog({
      ...sources,
      confirmedSources: new Set(["local", "frontier", "subscription:xai"]),
      favorites: new Set(["subscription:chatgpt:gpt-5.6-luna"]),
    });
    const model = catalog.modelsByKey["subscription:chatgpt:gpt-5.6-luna"];
    expect(model.pending).toBe(true);
    expect(model.missing).toBeUndefined();
  });

  test("a deleted local file is still missing while a subscription is fetching", () => {
    const catalog = buildCanonicalCatalog({
      ...sources,
      confirmedSources: new Set(["local"]),
      favorites: new Set(["C:/models/gone.gguf", "subscription:chatgpt:gpt-5.6-luna"]),
    });
    expect(catalog.modelsByKey["local:local:C:/models/gone.gguf"].missing).toBe(true);
    expect(catalog.modelsByKey["subscription:chatgpt:gpt-5.6-luna"].pending).toBe(true);
  });

  test("accepts legacy favorite ids while producing stable aliases for migration", () => {
    const model = buildCanonicalCatalog({ ...sources, favorites: new Set(["sub:gpt-5-chat"]) }).models.find(
      (candidate) => candidate.key === "subscription:chatgpt:gpt-5-chat",
    );
    expect(model?.favorite).toBe(true);
    expect(favoriteAliases(model!)).toContain("subscription:chatgpt:gpt-5-chat");
    expect(favoriteAliases(model!)).toContain("sub:gpt-5-chat");
  });

  test("subscription catalog carries account-specific max context and reasoning metadata", () => {
    const model = buildCanonicalCatalog(sources).modelsByKey["subscription:chatgpt:gpt-5-chat"];
    expect(model.contextMax).toBe(1_000_000);
    expect(model.supportedReasoningEfforts).toEqual(["low", "high"]);
    expect(model.defaultReasoningEffort).toBe("high");
  });
});

/**
 * Every case carries the header metadata its real file declares, as read out
 * of `~/.codedweller/model-header-cache.json`.
 */
describe("local logo resolution", () => {
  test("Ternary Bonsai and Cyber-Tiel use their verified base-model brands, not uploader initials", () => {
    expect(localLogoKey({ name: "Ternary Bonsai 2.5 27B MTP", organization: "kelsey1337", architecture: "qwen35" })).toBe("prism-ml");
    expect(localLogoKey({ name: "Ternary-Bonsai-2.5-27B-Uncensored-Q2_0.gguf", organization: "kelsey1337" })).toBe("prism-ml");
    expect(localLogoKey({ name: "Cyber-Tiel-Coder 35B A3B MTP", organization: "peculiar-ragdoll", architecture: "qwen35moe" })).toBe("ornith-ai");
    expect(localLogoKey({ name: "Cyber-Tiel-Coder-35B-A3B-MTP-UD-Q4_K_M.gguf", organization: "peculiar-ragdoll" })).toBe("ornith-ai");
  });
  test("Inkling resolves to Thinking Machines Lab rather than its GGUF distributor", () => {
    expect(localLogoKey({
      name: "Inkling-2-Mini-Uncensored-AD-Q4_K",
      displayName: "Inkling-2-Mini",
      organization: "AtomicChat",
      architecture: "inkling2_loop",
      headerName: "Inkling-2-Mini",
    })).toBe("thinkingmachines");
    expect(localLogoKey({ name: "Inkling_2_Mini", organization: "AtomicChat" })).toBe("thinkingmachines");
    expect(localLogoKey({ name: "anonymous-model", architecture: "inkling2" })).toBe("thinkingmachines");
    expect(localLogoKey({ name: "anonymous-model", architecture: "inkling2_loop" })).toBe("thinkingmachines");
    expect(localLogoKey({ name: "TML-d24-varloop-research", organization: "thinkingmachines" })).toBe("thinkingmachines");
    expect(localLogoKey({ name: "unrelated-model", organization: "AtomicChat" })).toBe("local");
  });
  test("MiMo uses XiaomiMiMo branding even when ggml-org distributes the GGUF", () => {
    for (const name of ["MiMo V2.6 Pro RL", "MiMo V2.6 Flash RL"]) {
      expect(localLogoKey({
        name, displayName: name, organization: "ggml-org", architecture: "mimo2",
      })).toBe("xiaomimimo");
    }
    expect(localLogoKey({ name: "ggml-org-other-model", organization: "ggml-org" })).toBe("local");
  });
  test("Muse-Glimmer resolves to Meta through known family provenance", () => {
    expect(
      localLogoKey({
        name: "Muse-Glimmer-30B-UD-Q4_K_XL",
        displayName: "Muse-Glimmer-30B",
        organization: null,
        architecture: "muse-glimmer",
        headerName: "Muse-Glimmer-30B",
        headerBasename: null,
      }),
    ).toBe("meta");
  });

  test("known model provenance beats the base architecture", () => {
    // Ornith 1.0 is Deep Reinforce AI's family (huggingface.co/ornith-ai);
    // its Qwen-derived architecture must not hand it Qwen's logo.
    expect(
      localLogoKey({
        name: "ornith-1.0-9b-Q8_0",
        displayName: "Ornith 1.0 9B",
        organization: null,
        architecture: "qwen35",
        headerName: "Ornith 1.0 9B",
        headerBasename: "Ornith-1.0",
      }),
    ).toBe("ornith-ai");
    expect(
      localLogoKey({
        name: "Nex-N2-mini-UD-Q4_K_XL",
        displayName: "Nex N2 Mini",
        organization: null,
        architecture: "qwen35moe",
        headerName: "Nex N2 Mini",
        headerBasename: "Nex-N2",
      }),
    ).toBe("nex-agi");
  });

  test("a brand named in the model's own identity wins over architecture and publisher", () => {
    // Grand Gutenberg 23.5B GLM: architecture llama (would show Meta), the
    // uploader DavidAU is a quantizer whose avatar must not be used — but the
    // model names itself as GLM.
    expect(
      localLogoKey({
        name: "MN-GRAND-23.5B-Gutenberg-UNCENSORED-V2-Q4_K_M",
        displayName: "Grand Gutenberg 23.5B GLM",
        organization: "DavidAU",
        architecture: "llama",
        headerName: "Grand Gutenberg 23.5B GLM",
        headerBasename: "Grand-Gutenberg",
      }),
    ).toBe("glm");
  });

  test("LFM2 resolves to the liquid key from its display name", () => {
    // The header name is a content hash; the display name falls back to the
    // prettified filename, which still identifies the LiquidAI family.
    expect(
      localLogoKey({
        name: "LFM2-24B-A2B-Q5_K_M",
        displayName: "LFM2 24B A2B",
        organization: null,
        architecture: "lfm2moe",
        headerName: null,
        headerBasename: null,
      }),
    ).toBe("liquid");
  });

  test("trustworthy creator metadata beats the architecture", () => {
    expect(
      localLogoKey({
        name: "atlas-13b",
        displayName: "Atlas 13B",
        organization: "NVIDIA",
        architecture: "llama",
        headerName: "Atlas 13B",
      }),
    ).toBe("nvidia");
  });

  test("an anonymous renamed file falls back to its architecture brand", () => {
    expect(
      localLogoKey({
        name: "weekend-project",
        displayName: "weekend project",
        organization: null,
        architecture: "qwen35",
        headerName: null,
        headerBasename: null,
      }),
    ).toBe("qwen");
  });

  test("unknown provenance still produces the lettered placeholder", () => {
    expect(
      localLogoKey({
        name: "weekend-project",
        displayName: "weekend project",
        organization: "DavidAU",
        architecture: null,
        headerName: "weekend-project",
        headerBasename: null,
      }),
    ).toBe("local");
    expect(localLogoKey({ name: "weekend-project" })).toBe("local");
  });

  test("an uploader handle that matches no brand never becomes a logo key", () => {
    expect(
      localLogoKey({
        name: "weekend-project",
        displayName: "weekend project",
        organization: "DavidAU",
        architecture: "qwen35",
      }),
    ).toBe("qwen");
  });

  test("the catalog passes header identity through to the logo key", () => {
    const catalog = buildCanonicalCatalog(sources);
    const atlas = catalog.modelsByKey["local:local:C:/models/atlas.gguf"];
    // No header identity declared: the llama architecture may lend its logo.
    expect(atlas?.logoKey).toBe("meta");
  });
});
