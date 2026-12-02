import { describe, expect, test } from "bun:test";
import { buildVramMeterRows, vramPanelCopy } from "../src/components/modelVramProjection";
import type { ModelControlState, ModelGpuInfo, ModelLibraryEntry } from "../src/ipc/modelControl";
import type { ModelProfile, SidecarStatus } from "../src/ipc/sidecar";
import { resolveKvContext } from "../src/components/modelControlSettings";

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
  test("preserves backend per-GPU KV buffers at partial offload and detects overflow", () => {
    const partialModel = { ...model, layerCount: 40 };
    const profile: ModelProfile = { nGpuLayers: 20, ctxSize: 8192 };
    const state = stateFor({ loaded: false });
    state.hardware.gpus = [{ ...gpu, vramTotalMb: 8192, vramUsedMb: 0, vramFreeMb: 8192 }];
    const placement = {
      source: "fit-print-preload",
      contextSize: 8192,
      devices: [{ name: "CUDA0", modelBufferMiB: 4096, contextBufferMiB: 4096, computeBufferMiB: 512 }],
    };

    const row = buildVramMeterRows(partialModel, profile, state, placement)[0];
    expect(row.estimatedAdditionalMb).toBe(8704);
    expect(row.overCapacity).toBe(true);
  });

  test("scales backend KV growth by context only for partially offloaded loaded models", () => {
    const placement = {
      source: "measured-load",
      contextSize: 4096,
      devices: [{ name: "CUDA0", contextBufferMiB: 100 }],
    };
    const profile: ModelProfile = { nGpuLayers: 24, ctxSize: 8192 };
    const row = buildVramMeterRows(model, profile, stateFor({ loaded: true, modelId: model.id, contextMax: 4096 }), placement)[0];
    expect(row.estimatedAdditionalMb).toBe(100);
  });

  test("includes recurrent state without scaling it as ordinary KV", () => {
    const placement = {
      source: "measured-load",
      contextSize: 4096,
      devices: [{ name: "CUDA0", modelBufferMiB: 4096, contextBufferMiB: 1024, computeBufferMiB: 512, recurrentBufferMiB: 2048 }],
    };
    const row = buildVramMeterRows(model, { nGpuLayers: 48, ctxSize: 8192 }, stateFor({ loaded: false }), placement)[0];
    expect(row.estimatedAdditionalMb).toBe(8704);
  });

  test("applies offload once to an unplaced aggregate KV fallback", () => {
    const placement = {
      source: "measured-load",
      contextSize: 4096,
      kvPerTokenMiB: 100 / 4096,
      devices: [{ name: "CUDA0", modelBufferMiB: 5000, computeBufferMiB: 500 }],
    };
    const row = buildVramMeterRows(model, { nGpuLayers: 24, ctxSize: 4096 }, stateFor({ loaded: false }), placement)[0];
    expect(row.estimatedAdditionalMb).toBe(5550);
  });

  test("honors a zero GPU KV buffer rather than adding analytic KV", () => {
    const placement = {
      source: "measured-load",
      contextSize: 4096,
      kvPerTokenMiB: 1,
      devices: [{ name: "CUDA0", modelBufferMiB: 5000, contextBufferMiB: 0, computeBufferMiB: 500 }],
    };
    const row = buildVramMeterRows(model, { nGpuLayers: 24, ctxSize: 8192 }, stateFor({ loaded: false }), placement)[0];
    expect(row.estimatedAdditionalMb).toBe(5500);
  });

  test("withholds stale estimate capacity flags while preserving actual live overflow", () => {
    const state = stateFor({ loaded: false });
    state.hardware.gpus = [{ ...gpu, vramTotalMb: 8192, vramUsedMb: 0, vramFreeMb: 8192 }];
    const placement = { source: "fit-print-preload", devices: [{ name: "CUDA0", bufferSizeMiB: 8704 }] };
    const rows = buildVramMeterRows(model, { nGpuLayers: 48, ctxSize: 4096 }, state, placement, false, true);
    expect(rows[0].estimatedAdditionalMb).toBe(8704);
    expect(rows[0].estimateUpdating).toBe(true);
    expect(rows[0].overCapacity).toBe(false);
    expect(rows[0].reserveInsufficient).toBe(false);
    expect(vramPanelCopy(rows, false, placement, true).note).toContain("Fit verdict withheld");

    state.hardware.gpus[0].vramUsedMb = 9000;
    expect(buildVramMeterRows(model, { nGpuLayers: 48, ctxSize: 4096 }, state, placement, false, true)[0].overCapacity).toBe(true);
  });

  test("adaptive placement ignores a legacy fit target in the VRAM reserve indicator", () => {
    const state = stateFor({ loaded: false });
    state.hardware.gpus = [{ ...gpu, vramTotalMb: 8192, vramUsedMb: 0, vramFreeMb: 8192 }];
    const placement = { source: "measured-load", devices: [{ name: "CUDA0", measuredDeltaMiB: 7500 }] };
    const adaptive = buildVramMeterRows(model, {
      nGpuLayers: 48, gpuLayersMode: "adaptive", fitTarget: 1024,
    }, state, placement)[0];
    const standard = buildVramMeterRows(model, {
      nGpuLayers: 48, gpuLayersMode: "auto", fitTarget: 1024,
    }, state, placement)[0];

    expect(adaptive.overCapacity).toBe(false);
    expect(adaptive.reserveInsufficient).toBe(false);
    expect(standard.reserveInsufficient).toBe(true);
  });

  test("reserved KV projection uses the multiplied total context", () => {
    const resolved = resolveKvContext({ kvMode: "reserved", contextPerSlot: 4096, parallel: 3 });
    expect(resolved.totalContext).toBe(12_288);
  });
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

    const placement = {
      source: "measured-load",
      devices: [
        {
          name: "CUDA0",
          measuredDeltaMiB: 512,
          rawPreLoadUsedMiB: 4096,
          rawPostLoadUsedMiB: 4608,
        },
      ],
    };

    const rows = buildVramMeterRows(model, profile, stateFor({ loaded: false }), placement);

    expect(rows[0].estimatedAdditionalMb).toBe(512);
    expect(rows[0].displayUsedMb).toBe(gpu.vramUsedMb + 512);
    expect(vramPanelCopy(rows, false, placement, true).title).toBe("VRAM Usage + Load Estimate (startup delta)");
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

  test("measured loaded model does not show withheld verdict", () => {
    const profile: ModelProfile = { nGpuLayers: 48, ctxSize: 4096 };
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
    const state = stateFor({ loaded: true, modelId: model.id, contextMax: 4096 });
    const rows = buildVramMeterRows(model, profile, state, placement);
    const copy = vramPanelCopy(rows, true, placement.source, true);
    expect(copy.title).not.toContain("withheld");
    expect(copy.note).not.toContain("withheld");
  });

  test("unloaded measured/fit-print/analytic uses baseline + allocation", () => {
    const profile: ModelProfile = { nGpuLayers: 48, ctxSize: 4096 };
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
    const state = stateFor({ loaded: false });
    const rows = buildVramMeterRows(model, profile, state, placement);
    // baseWeights (5000) + baseCompute (500) + KV (100) = 5600
    expect(rows[0].estimatedAdditionalMb).toBe(5600);
  });

  test("UI copy source label matches the active authority", () => {
    const profile: ModelProfile = { nGpuLayers: 48, ctxSize: 4096 };
    const state = stateFor({ loaded: false });
    
    // 1. measured-load
    const placement1 = { source: "measured-load", contextSize: 4096, devices: [{ name: "CUDA0", modelBufferMiB: 100, contextBufferMiB: 10, computeBufferMiB: 10 }] };
    const rows1 = buildVramMeterRows(model, profile, state, placement1);
    const copy1 = vramPanelCopy(rows1, false, placement1, true);
    expect(copy1.title).toContain("(measured placement)");

    // 2. fit-print-preload
    const placement2 = { source: "fit-print-preload", contextSize: 4096, devices: [{ name: "CUDA0", modelBufferMiB: 100, computeBufferMiB: 10 }] };
    const rows2 = buildVramMeterRows(model, profile, state, placement2);
    const copy2 = vramPanelCopy(rows2, false, placement2, true);
    expect(copy2.title).toContain("(pre-load plan)");

    // 3. repair-load-min-context
    const placement3 = { source: "repair-load-min-context", contextSize: 4096, devices: [{ name: "CUDA0", modelBufferMiB: 100, contextBufferMiB: 10, computeBufferMiB: 10 }] };
    const rows3 = buildVramMeterRows(model, profile, state, placement3);
    const copy3 = vramPanelCopy(rows3, false, placement3, true);
    expect(copy3.title).toContain("(measured placement)");

    // 4. analytic estimate
    const rows4 = buildVramMeterRows(model, profile, state, null);
    const copy4 = vramPanelCopy(rows4, false, null, true);
    expect(copy4.title).toContain("(analytic estimate)");
    const adaptiveCopy = vramPanelCopy(rows4, false, null, true, true);
    expect(adaptiveCopy.note).toContain("no artificial per-GPU reserve");
    expect(adaptiveCopy.note).not.toContain("2 GiB");
    expect(adaptiveCopy.note).not.toContain("Amber means");
  });

  test("Fit verdict withheld appears only when no factual source exists", () => {
    const profile: ModelProfile = { nGpuLayers: 48, ctxSize: 4096 };
    const state = stateFor({ loaded: false });
    
    // Case A: metadata unavailable, no placements => withheld
    const rowsA = buildVramMeterRows(model, profile, state, null);
    const copyA = vramPanelCopy(rowsA, false, null, false);
    expect(copyA.note).toContain("Fit verdict withheld");

    // Case B: metadata available => NOT withheld
    const rowsB = buildVramMeterRows(model, profile, state, null);
    const copyB = vramPanelCopy(rowsB, false, null, true);
    expect(copyB.note).not.toContain("Fit verdict withheld");

    // Case C: metadata unavailable but placement exists => NOT withheld
    const placement = { source: "measured-load", contextSize: 4096, devices: [{ name: "CUDA0", modelBufferMiB: 100, computeBufferMiB: 10 }] };
    const rowsC = buildVramMeterRows(model, profile, state, placement);
    const copyC = vramPanelCopy(rowsC, false, "measured-load", false);
    expect(copyC.note).not.toContain("Fit verdict withheld");
  });
});
