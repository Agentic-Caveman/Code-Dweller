import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { buildCanonicalCatalog, type CatalogSources } from "../src/models/modelCatalog";
import {
  activeModelLogo,
  modelPresentation,
  shortModelId,
} from "../src/models/modelPresentation";

function seedCatalog() {
  const sources: CatalogSources = {
    localModels: [
      entry({
        id: "C:/models/muse.gguf",
        name: "Muse-Glimmer-30B-UD-Q4_K_XL",
        displayName: "Muse-Glimmer-30B",
        architecture: "muse-glimmer",
        generalName: "Muse-Glimmer-30B",
      }),
      entry({
        id: "C:/models/ornith.gguf",
        name: "ornith-1.0-9b-Q8_0",
        displayName: "Ornith 1.0 9B",
        architecture: "qwen35",
        generalName: "Ornith 1.0 9B",
      }),
      entry({
        id: "C:/models/nex.gguf",
        name: "Nex-N2-mini-UD-Q4_K_XL",
        displayName: "Nex N2 Mini",
        architecture: "qwen35moe",
        generalName: "Nex N2 Mini",
      }),
      entry({
        id: "C:/models/aeon.gguf",
        name: "Qwen3.8-27B-Fable-Distill-Q3_K_S",
        displayName: "Qwen3.8 27B Fable Distill",
        architecture: "qwen35",
      }),
    ],
    localServers: [],
    frontierProviders: [],
    subscriptionProviders: {},
    favorites: new Set(),
  };
  return buildCanonicalCatalog(sources);
}

function entry(overrides: {
  id: string;
  name: string;
  displayName: string;
  architecture: string;
  generalName?: string;
}) {
  return {
    id: overrides.id,
    name: overrides.name,
    path: overrides.id,
    sizeBytes: 1,
    sizeMb: 1,
    lastModified: "2026-08-01T00:00:00Z",
    quant: "Q4_K_M",
    family: "x",
    role: "llm" as const,
    displayName: overrides.displayName,
    paramsLabel: "7B",
    organization: null,
    architecture: overrides.architecture,
    isMmproj: false,
    isEmbeddingCandidate: false,
    layerCount: 32,
    contextLength: 32768,
    metadataAvailable: true,
    generalName: overrides.generalName ?? null,
    generalBasename: null,
  };
}

// The active-model pill rule, exercised directly: canonical identity wins,
// route marks only cover models the catalog has not seen.
describe("active-model pill logo rule", () => {
  test("a resolved local model keeps its brand instead of `local`", () => {
    const catalog = seedCatalog();
    const shown = modelPresentation(catalog.models, "C:/models/aeon.gguf");
    const logo = activeModelLogo(shown, "local", null, "Model");
    expect(logo.logoKey).toBe("qwen");
    expect(logo.providerLabel).toBe("Local");
  });

  test("Muse-Glimmer shows Meta and Ornith shows Ornith under the same rule", () => {
    const catalog = seedCatalog();
    expect(activeModelLogo(modelPresentation(catalog.models, "C:/models/muse.gguf"), "local", null, "Model").logoKey).toBe("meta");
    expect(activeModelLogo(modelPresentation(catalog.models, "C:/models/ornith.gguf"), "local", null, "Model").logoKey).toBe("ornith-ai");
  });

  test("the sub-agent pill shows the sub-agent model's own brand", () => {
    const catalog = seedCatalog();
    const shown = modelPresentation(catalog.models, "C:/models/nex.gguf");
    expect(activeModelLogo(shown, "local", null, "Sub-agent model").logoKey).toBe("nex-agi");
  });

  test("a genuinely unresolved local model still falls back to LO", () => {
    const catalog = seedCatalog();
    const shown = modelPresentation(catalog.models, "C:/models/not-in-catalog.gguf");
    const logo = activeModelLogo(shown, "local", null, "Model");
    expect(logo.logoKey).toBe("local");
    expect(logo.providerLabel).toBe("Local");
  });

  test("frontier routes keep their provider mark", () => {
    // A catalog miss on a frontier route must not become `LO`.
    expect(activeModelLogo(null, "frontier", "openai", "Model")).toEqual({
      logoKey: "openai",
      providerLabel: "openai",
    });
    expect(activeModelLogo(null, "subscription", "chatgpt", "Model").logoKey).toBe("chatgpt");
  });
});

/**
 * Structural contracts: no surface re-derives branding from route state, and
 * every model row gets its logo from the canonical resolution.
 */
describe("model-logo call-site contracts", () => {
  const read = (path: string) => readFileSync(new URL(path, import.meta.url), "utf8").replace(/\r\n/g, "\n");

  test("SubAgentModelPill resolves through the shared presentation helper", () => {
    const app = read("../src/App.tsx");
    expect(app).toContain("useModelPresentation(subagentModelId)");
    expect(app).toContain("activeModelLogo(presentation, subagentRoute");
    // The old flattening must not come back.
    expect(app).not.toMatch(/subagentRoute === "local"\s*\?\s*"local"/);
  });

  test("ActiveModelIndicator never maps a local route to the `local` brand", () => {
    const indicator = read("../src/components/ActiveModelIndicator.tsx");
    // Both pills go through the one shared rule…
    expect(indicator).toContain("activeModelLogo(main, status?.route");
    expect(indicator).toContain("activeModelLogo(subagent, status?.subagentRoute");
    // …and the old inline flattenings are gone.
    expect(indicator).not.toContain('isLocal ? "local"');
    expect(indicator).not.toContain('? "local" : status?.subagentProviderId');
  });

  test("MCC Local rows and the selected header render the canonical logo", () => {
    const mcc = read("../src/components/ModelControlCenter.tsx");
    // Left library rows: logo beside the status dot, from the canonical map.
    expect(mcc).toMatch(/canonicalModel && <ModelLogo model=\{canonicalModel\}/);
    // Selected local model header.
    expect(mcc).toContain("canonicalLocalModels.get(selected.id)");
    expect(mcc).toContain('<ModelLogo model={canonical} size="md" />');
  });

  test("Explorer separates model brand from repository identity", () => {
    const explorer = read("../src/components/mcc/ExplorerSection.tsx");
    // Brand comes from the shared provenance resolver, not a second table.
    expect(explorer).toContain('from "../../models/modelCatalog"');
    expect(explorer).toContain("localLogoKey({");
    // Result rows carry the model brand…
    const rowStart = explorer.indexOf("function ResultRow");
    const rowEnd = explorer.indexOf("function ModelDetail");
    const rowBody = explorer.slice(rowStart, rowEnd);
    expect(rowBody).toContain("<ModelBrandLogo model={model} />");
    expect(rowBody).not.toContain("<RepoLogo");
    // …the detail header shows the brand with the uploader avatar demoted to
    // the repository-metadata line…
    const detailHeader = explorer.slice(explorer.indexOf("function ModelDetail"));
    expect(detailHeader).toContain('<ModelBrandLogo model={model} large />');
    expect(detailHeader).toMatch(/<RepoLogo model=\{model\} size=\{16\}(?:\s|\/>)/);
    // …and no other direct repo-logo uses exist outside the two components.
    const outside = explorer.replace(/function RepoLogo[\s\S]*?\n}\n/, "").replace(/function ModelBrandLogo[\s\S]*?\n}\n/, "");
    expect(outside.match(/<RepoLogo /g)?.length ?? 0).toBe(1);
  });

  test("no surface keeps its own brand table", () => {
    const surfaces = [
      "../src/App.tsx",
      "../src/components/ActiveModelIndicator.tsx",
      "../src/components/ModelControlCenter.tsx",
      "../src/components/chat/ComposerModelPicker.tsx",
      "../src/components/mcc/ExplorerSection.tsx",
      "../src/components/mcc/LocalModelsSection.tsx",
    ];
    for (const path of surfaces) {
      const source = read(path);
      expect(source).not.toContain("MODEL_CREATOR_BRANDS");
      expect(source).not.toContain("LOCAL_BRANDS");
      expect(source).not.toContain("ARCH_BRANDS");
    }
  });
});
