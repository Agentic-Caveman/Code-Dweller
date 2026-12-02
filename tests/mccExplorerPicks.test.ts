import { describe, expect, test } from "bun:test";
import picks from "../src-tauri/resources/recommended-models.json";
import { sortResults } from "../src/components/mcc/explorerViews";
import type { HuggingFaceExplorerResult } from "../src/ipc/modelControl";

// The left-hand "Our picks" list comes from this bundled Rust resource,
// not a separate frontend array. Preserve the model order and the VERIFIED
// GGUF download repository for every model, not its Transformers source repo.
const repos = [
  "BoldingBuilds/orcarouter_GLM-5.3-Flash-Uncensored-GGUF",
  "AtomicChat/DeepSeek-V4.1-Flash-1017-Uncensored-GSQ-RCO-GGUF",
  "orcarouter/MiniMax-M3.1-Flash-abliterated-GGUF",
  "DavidAU/Inkling-2-Mini-26B-Heretic-Uncensored-Turbo-Brilliance-50X-V2-AGI-NEO-GGUF",
  "ISTA-DASLab/Inkling-2-Mini-GSQ-RCO-GGUF",
  "DavidAU/Qwen3.8-27B-TURBO-Fable-Cold-Fusion-735-882-Heretic-Uncensored-NEO-CODER-MAX-MTP-GGUF",
  "DavidAU/Qwen3.6-27B-Fable-Fusion-711-Uncensored-Heretic-NM-DAU-NEO-MAX-MTP-GGUF",
  "jegreene/Swift-1.5-Qwen3.8-27B-heretic-GSQ-RCO-GGUF",
  "kelsey1337/Ternary-Bonsai-2.5-27B-Uncensored-MTP-GGUF",
  "DavidAU/Qwen3.8-Flash-Next-Turbo-Brilliance-50x-Reasoning-Instruct-GSQ-RCO-GGUF",
  "huihui-ai/Huihui-Qwen3.6-35B-A3B-abliterated-MTP-GGUF",
  "lavendercomputing/Ornith-1.5-35B-A3B-Heretic-MTP-APEX-GSQ-RCO-GGUF",
  "DavidAU/Qwen3.5-9B-The-Defiant-Fable-Uncensored-Heretic-NEO-IMATRIX-MAX-MTP-GGUF",
  "DavidAU/Qwen3.8-40B-Ultimate-Heretic-Uncensored-Turbo-Brilliance-50x-AGI-NEO-GGUF",
  "abliter8-ai/lfm3-2b-omni-abliter8-gguf",
  "dealignai/Nanbeige4.3-33B-UNCENSORED-GGUF",
  "AtomicChat/NVIDIA-Nemotron-3.5-Bolt-74B-A9B-Uncensored-GGUF",
  "AtomicChat/MiniCPM-V-4.7-35B-A3B-Uncensored-GGUF",
  "peculiar-ragdoll/Cyber-Tiel-Coder-35B-A3B-GGUF-MTP",
  "orcarouter/Hy4-flash-abliterated-GGUF"
];

describe("MCC Explorer Our Picks", () => {
  test("retains the 20 requested models in order, resolving their GGUF download repositories", () => {
    expect(picks.map((model) => model.hf_repo)).toEqual(repos);
    expect(new Set(picks.map((model) => model.id)).size).toBe(20);
    expect(new Set(picks.map((model) => model.hf_repo)).size).toBe(20);
    expect(picks.map((model) => model.name)).toEqual([
      "GLM-5.3 Flash Uncensored",
      "DeepSeek V4.1 Flash 1017 Uncensored",
      "MiniMax M3.1 Flash Abliterated",
      "Inkling 2 Mini Heretic Turbo",
      "Inkling 2 Mini GSQ RCO",
      "Qwen3.8 27B Fable Cold Fusion",
      "Qwen3.6 27B Fable Fusion 711",
      "Swift 1.5 Qwen3.8 27B Heretic",
      "Ternary Bonsai 2.5 27B MTP",
      "Qwen3.8 Flash Next Turbo Brilliance",
      "Qwen3.6 35B Abliterated MTP",
      "Ornith 1.5 35B Heretic MTP",
      "Qwen3.5 9B Defiant Fable",
      "Qwen3.8 40B Ultimate Heretic",
      "LFM3 2B Omni Abliter8",
      "Nanbeige4.3 33B Uncensored",
      "Nemotron 3.5 Bolt 74B Uncensored",
      "MiniCPM-V 4.7 35B Uncensored",
      "Cyber-Tiel-Coder 35B A3B MTP",
      "Hy4 Flash Abliterated"
]);
  });

  test("Best match preserves the curated order", () => {
    expect(sortResults(picks as unknown as HuggingFaceExplorerResult[], "relevance")).toBe(picks);
  });

  test("does not promise invented VRAM, context, or GGUF quantizations", () => {
    for (const model of picks) {
      expect(model.name).toBeTruthy();
      expect(model.hf_org).toBe(model.hf_repo.split("/")[0]);
      expect(model).not.toHaveProperty("quantizations");
      expect(model).not.toHaveProperty("context_window");
    }
  });

  test("labels known access and runtime limitations without substituting repositories", () => {
    for (const index of [2, 19]) {
      expect(picks[index].description).toContain("access approval required");
    }
    expect(picks[0].hf_org).toBe("BoldingBuilds");
    expect(picks[0].description).toContain("glm5-next");
    expect(picks[0].description).not.toContain("access approval required");
    expect(picks[8].description).toContain("PQ2_0 and PTQ1_0 require a different runtime");
    expect(picks[18].description).toContain("integrated MTP");
    expect(picks[6].id).toBe("qwen3.6-27b-fable-fusion-711");
    expect(picks[6].description).toContain("standard and MTP variants");
  });
});
