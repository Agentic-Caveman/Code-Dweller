import { describe, expect, test } from "bun:test";
import { buildVramMeterRows, vramPanelCopy } from "../src/components/modelVramProjection";
import type { ModelControlState, ModelGpuInfo, ModelLibraryEntry } from "../src/ipc/modelControl";
import type { ModelProfile, SidecarStatus } from "../src/ipc/sidecar";

const gpu: ModelGpuInfo = {
  index: 0,
  name: "NVIDIA GeForce RTX 5070 Ti",
  vramTotalMb: 16_303,
  vramUsedMb: 15_037,
  vramFreeMb: 1_266,
};

const model: ModelLibraryEntry = {
  id: "loaded-model.gguf",
  name: "loaded-model",
  path: "C:/models/loaded-model.gguf",
  sizeBytes: 16_000_000_000,
  sizeMb: 15_259,
  lastModified: "2026-06-06T00:00:00.000Z",
  quant: "Q4_K_XL",
  family: "Gemma",
  isMmproj: false,
  isEmbeddingCandidate: false,
  layerCount: 48,
  contextLength: 131_072,
  metadataAvailable: true,
};

function stateFor(status: Partial<SidecarStatus>): Pick<ModelControlState, "hardware" | "inferenceStatus"> {
  return {
    hardware: {
      gpus: [gpu],
      totalVramMb: gpu.vramTotalMb,
      nvidiaSmiStatus: "nvidia-smi resolved",
      cudaVersion: "13.3",
      ffmpegAvailable: true,
      runtimeLane: "cuda-blackwell",
      recommendedParallel: 1,
    },
    inferenceStatus: {
      loaded: false,
      modelId: "",
      port: 0,
      contextMax: 0,
      healthReady: false,
      args: [],
      modelPath: "",
      runtimeLane: "",
      runtimeBinary: "",
      recommendedParallel: 0,
      ...status,
    },
  };
}

describe("buildVramMeterRows", () => {
  test("withholds selected-model estimate when metadata is unavailable and no placement exists", () => {
    const profile: ModelProfile = {
      nGpuLayers: 48,
      ctxSize: 131_072,
      cacheTypeK: "f16",
      cacheTypeV: "f16",
      batchSize: 2048,
      ubatchSize: 512,
    };

    const unavailableModel = { ...model, metadataAvailable: false };
    const rows = buildVramMeterRows(unavailableModel, profile, stateFor({ loaded: false }));

    expect(rows[0].estimatedAdditionalMb).toBe(0);
    expect(rows[0].displayUsedMb).toBe(gpu.vramUsedMb);
    expect(vramPanelCopy(rows, false, null, false).title).toBe("Detected VRAM Usage");
    expect(vramPanelCopy(rows, false, null, false).note).toContain("Fit verdict withheld: model metadata is unavailable");
  });

  test("adds measured placement delta to current live usage", () => {
    const profile: ModelProfile = {
      nGpuLayers: 48,
      ctxSize: 131_072,
      cacheTypeK: "f16",
      cacheTypeV: "f16",
      batchSize: 2048,
      ubatchSize: 512,
    };

    const rows = buildVramMeterRows(model, profile, stateFor({ loaded: false }), {
      source: "measured-load",
      devices: [
        {
          name: "CUDA0",
          measuredDeltaMiB: 512,
          rawPreLoadUsedMiB: 4096,
          rawPostLoadUsedMiB: 4608,
        },
      ],
    });

    expect(rows[0].estimatedAdditionalMb).toBe(512);
    expect(rows[0].displayUsedMb).toBe(gpu.vramUsedMb + 512);
    expect(vramPanelCopy(rows, false, "measured-load", true).title).toBe("VRAM Usage + Load Estimate (measured load)");
  });

  test("adds a fit-print pre-load plan residency to current live usage", () => {
    const profile: ModelProfile = {
      nGpuLayers: 48,
      ctxSize: 4096,
      cacheTypeK: "f16",
      cacheTypeV: "f16",
      batchSize: 2048,
      ubatchSize: 512,
    };

    const rows = buildVramMeterRows(model, profile, stateFor({ loaded: false }), {
      source: "fit-print-preload",
      devices: [
        { name: "CUDA0", bufferSizeMiB: 5583 },
      ],
    });

    expect(rows[0].estimatedAdditionalMb).toBe(5583);
    expect(rows[0].displayUsedMb).toBe(gpu.vramUsedMb + 5583);
    expect(vramPanelCopy(rows, false, "fit-print-preload", true).title).toBe("VRAM Usage + Load Estimate (pre-load plan)");
  });

  test("does not add a projected duplicate when the selected model is already loaded", () => {
    const profile: ModelProfile = {
      nGpuLayers: 48,
      ctxSize: 100_000,
      cacheTypeK: "f16",
      cacheTypeV: "f16",
    };

    const rows = buildVramMeterRows(model, profile, stateFor({ loaded: true, modelId: model.id, contextMax: 100_000 }));

    expect(rows).toHaveLength(1);
    expect(rows[0].totalMb).toBe(gpu.vramTotalMb);
    expect(rows[0].liveUsedMb).toBe(gpu.vramUsedMb);
    expect(rows[0].estimatedAdditionalMb).toBe(0);
    expect(rows[0].displayUsedMb).toBe(gpu.vramUsedMb);
    expect(rows[0].displayTotalMb).toBe(gpu.vramTotalMb);
  });

  test("keeps physical VRAM as the denominator even when a reload estimate exceeds capacity", () => {
    const profile: ModelProfile = {
      nGpuLayers: 48,
      ctxSize: 100_000,
      cacheTypeK: "f16",
      cacheTypeV: "f16",
    };

    const rows = buildVramMeterRows(model, profile, stateFor({ loaded: false }), {
      source: "measured-load",
      devices: [{ name: "CUDA0", measuredDeltaMiB: 4096 }],
    });

    expect(rows[0].estimatedAdditionalMb).toBeGreaterThan(0);
    expect(rows[0].displayTotalMb).toBe(gpu.vramTotalMb);
    expect(rows[0].overCapacity).toBe(true);
  });

  test("labels live-only usage as detected VRAM, not projected allocation", () => {
    const profile: ModelProfile = {
      nGpuLayers: 0,
      ctxSize: 4096,
      cacheTypeK: "f16",
      cacheTypeV: "f16",
    };
    const rows = buildVramMeterRows({ ...model, metadataAvailable: false }, profile, stateFor({ loaded: false }));

    expect(rows[0].estimatedAdditionalMb).toBe(0);
    expect(vramPanelCopy(rows, false, null, false).title).toBe("Detected VRAM Usage");
    expect(vramPanelCopy(rows, false, null, false).note).toContain("Fit verdict withheld: model metadata is unavailable");
  });

  test("scales the prospective estimate analytically when context size changes", () => {
    const profile1: ModelProfile = { nGpuLayers: 48, ctxSize: 4096 };
    const profile2: ModelProfile = { nGpuLayers: 48, ctxSize: 8192 };
    
    const placement = {
      source: "fit-print-preload",
      contextSize: 4096,
      devices: [{
        name: "CUDA0",
        modelBufferMiB: 5000,
        contextBufferMiB: 100,
        computeBufferMiB: 500,
      }],
    };

    const rows1 = buildVramMeterRows(model, profile1, stateFor({ loaded: false }), placement);
    const rows2 = buildVramMeterRows(model, profile2, stateFor({ loaded: false }), placement);

    // baseWeights (5000) + baseCompute (500) + kv (100) = 5600
    expect(rows1[0].estimatedAdditionalMb).toBe(5600);
    
    // baseWeights (5000) + baseCompute (500) + kv (100 * (8192/4096)) = 5700
    expect(rows2[0].estimatedAdditionalMb).toBe(5700);
  });

  test("does not double count weights for loaded models and adds only extra KV growth if context increases", () => {
    const profileSame: ModelProfile = { nGpuLayers: 48, ctxSize: 4096 };
    const profileLarger: ModelProfile = { nGpuLayers: 48, ctxSize: 8192 };
    
    const placement = {
      source: "measured-load",
      contextSize: 4096,
      devices: [{
        name: "CUDA0",
        modelBufferMiB: 5000,
        contextBufferMiB: 100,
        computeBufferMiB: 500,
      }],
    };

    // Model is loaded at context size 4096 (which is state's contextMax)
    const state = stateFor({ loaded: true, modelId: model.id, contextMax: 4096 });
    
    const rowsSame = buildVramMeterRows(model, profileSame, state, placement);
    expect(rowsSame[0].estimatedAdditionalMb).toBe(0); // same context = no extra growth

    const rowsLarger = buildVramMeterRows(model, profileLarger, state, placement);
    // extra KV growth = (100 / 4096) * (8192 - 4096) = 100 MiB
    expect(rowsLarger[0].estimatedAdditionalMb).toBe(100);
  });
});
