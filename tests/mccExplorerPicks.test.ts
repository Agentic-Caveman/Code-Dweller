import { describe, expect, test } from "bun:test";
import picks from "../src-tauri/resources/recommended-models.json";
import { sortResults } from "../src/components/mcc/explorerViews";
import type { HuggingFaceExplorerResult } from "../src/ipc/modelControl";

// The left-hand "Our picks" list comes from this bundled Rust resource,
// not a separate frontend array. Preserve the model order and the VERIFIED
// GGUF download repository for every model, not its Transformers source repo.
const repos = [
  "ggml-org/MiMo-V2.6-Pro-RL-GGUF",
  "ukisai/Swift-1.5-Qwen3.8-27B-GSQ-RCO-GGUF",
  "unsloth/GLM-5.3-GGUF",
  "unsloth/GLM-5.3-Flash-GGUF",
  "ggml-org/MiMo-V2.6-Flash-RL-GGUF",
  "ggml-org/DeepSeek-V4-Flash-0731-GGUF",
  "unsloth/Kimi-K3-GGUF",
  "ISTA-DASLab/Qwen3.8-Flash-Next-GSQ-RCO-GGUF",
  "DavidAU/Qwen3.6-27B-Fable-Fusion-711-Uncensored-Heretic-NM-DAU-NEO-MAX-MTP-GGUF",
  "empero-ai/Qwen3.8-9B-Distill-GGUF",
  "pfeifferj/Ornith-1.5-35B-A3B-GSQ-RCO-GGUF",
  "yuxinlu1/gemma-4-12B-agentic-fable5-composer2.5-v2-3.5x-tau2-GGUF",
  "DavidAU/gemma-4-E4B-it-The-DECKARD-Expresso-Universe-HERETIC-UNCENSORED-Thinking-GGUF",
  "ggml-org/NVIDIA-Nemotron-3.5-Lightning-30B-A3B-GGUF",
  "ornith-ai/Ornith-1.5-9B-GGUF",
];

describe("MCC Explorer Our Picks", () => {
  test("retains the 15 requested models in order, resolving their GGUF download repositories", () => {
    expect(picks.map((model) => model.hf_repo)).toEqual(repos);
    expect(new Set(picks.map((model) => model.id)).size).toBe(15);
    expect(new Set(picks.map((model) => model.hf_repo)).size).toBe(15);
    expect(picks.map((model) => model.name).slice(0, 8)).toEqual([
      "MiMo V2.6 Pro RL",
      "Swift 1.5 Qwen3.8 27B GSQ RCO",
      "GLM-5.3",
      "GLM-5.3 Flash",
      "MiMo V2.6 Flash RL",
      "DeepSeek V4 Flash 0731",
      "Kimi K3 (GGUF)",
      "Qwen3.8 Flash Next GSQ RCO",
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

  test("clearly labels the replacement when an original model requires another runtime", () => {
    const kimi = picks[6];
    expect(kimi.description).toContain("Not the ISTA-DASLab P48NVFP4 MoESQ");
    const deepseek = picks[5];
    expect(deepseek.description).toContain("This is not V4.1 Flash");
    expect(deepseek.hf_repo).toBe("ggml-org/DeepSeek-V4-Flash-0731-GGUF");
    expect(picks[8].id).toBe("qwen3.6-27b-fable-fusion-711");
    expect(picks[8].name).toBe("Qwen3.6 27B Fable Fusion 711");
    expect(picks[8].description).toContain("standard and MTP variants");
  });
});
