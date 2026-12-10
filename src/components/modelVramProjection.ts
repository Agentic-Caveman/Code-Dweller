import { isAdaptivePlacement } from "./modelControlSettings";
import type { ModelControlState, ModelGpuInfo, ModelLibraryEntry } from "../ipc/modelControl";
import type { ModelProfile } from "../ipc/sidecar";
import { modelKvCostPerTokenBytes, BYTES_PER_MIB, resolveKvContext } from "./vramModel";

type VramState = Pick<ModelControlState, "hardware" | "inferenceStatus" | "models"> | null | undefined;

export type VramMeterRow = {
  gpu: ModelGpuInfo;
  liveUsedMb: number;
  estimatedAdditionalMb: number;
  displayUsedMb: number;
  displayTotalMb: number;
  totalMb: number;
  pct: number;
  overCapacity: boolean;
  reserveInsufficient: boolean;
  estimateUpdating: boolean;
};

export type VramPanelCopy = {
  title: string;
  note: string;
};

export type VramPlacementDevice = {
  name: string;
  measuredDeltaMiB?: number | null;
  residencyMiB?: number | null;
  bufferSizeMiB?: number | null;
  rawPreLoadUsedMiB?: number | null;
  rawPostLoadUsedMiB?: number | null;
  modelBufferMiB?: number | null;
  contextBufferMiB?: number | null;
  computeBufferMiB?: number | null;
  recurrentBufferMiB?: number | null;
};

export type VramPlacement = {
  source: "measured-load" | "fit-print-preload" | "repair-load-min-context" | string;
  devices: VramPlacementDevice[];
  contextSize?: number | null;
  kvPerTokenMiB?: number | null;
};

function selectedModelIsLoaded(model: ModelLibraryEntry | null, state: VramState): boolean {
  if (!model || !state?.inferenceStatus.loaded) {
    return false;
  }
  const statusId = state.inferenceStatus.modelId.replace(/\\/g, "/");
  const modelId = model.id.replace(/\\/g, "/");
  return statusId === modelId;
}

function estimateComputeBufferMiBForGpus(params: { ctxSize: number; batchSize?: number; ubatchSize?: number }) {
  const ctxSize = Math.max(1, params.ctxSize);
  const batchSize = Math.max(1, params.batchSize ?? 2048);
  const ubatchSize = Math.max(1, params.ubatchSize ?? 512);
  const attentionMiB = (ubatchSize * ctxSize * 8) / (1024 * 1024);
  const logitsBatch = Math.min(batchSize, 256);
  const logitsMiB = (logitsBatch * 128000 * 2 * 1.2) / (1024 * 1024);
  return Math.ceil(Math.max(640, 128 + attentionMiB + logitsMiB));
}

export function isComponentizedPlacement(placement: VramPlacement | null | undefined): boolean {
  if (!placement) return false;
  if (placement.contextSize === null || placement.contextSize === undefined) return false;
  
  const hasModelBuffer = placement.devices.some(d => d.modelBufferMiB !== null && d.modelBufferMiB !== undefined);
  const hasContextBufferOrKvToken = (placement.kvPerTokenMiB !== null && placement.kvPerTokenMiB !== undefined) || 
                                    placement.devices.some(d => d.contextBufferMiB !== null && d.contextBufferMiB !== undefined);
                                    
  const allComponentBuffersNull = placement.devices.every(d => 
    (d.modelBufferMiB === null || d.modelBufferMiB === undefined) &&
    (d.contextBufferMiB === null || d.contextBufferMiB === undefined) &&
    (d.computeBufferMiB === null || d.computeBufferMiB === undefined) &&
    (d.recurrentBufferMiB === null || d.recurrentBufferMiB === undefined)
  );

  return hasModelBuffer && hasContextBufferOrKvToken && !allComponentBuffersNull;
}

export function buildVramMeterRows(
  model: ModelLibraryEntry | null,
  profile: Pick<ModelProfile, "nGpuLayers" | "gpuLayersMode" | "ctxSize" | "cacheTypeK" | "cacheTypeV" | "batchSize" | "ubatchSize" | "tensorSplit" | "kvMode" | "contextPerSlot" | "parallel" | "parallelSlots" | "fitTarget" | "specType" | "specDraftModel">,
  state: VramState,
  placement?: VramPlacement | null,
  loadInProgress = false,
  estimateUpdating = false,
): VramMeterRow[] {
  const gpus = state?.hardware.gpus ?? [];
  const loaded = selectedModelIsLoaded(model, state);
  const loadedCtxMax = state?.inferenceStatus.contextMax ?? 0;

  // Resolve dynamic context variables
  const totalLayers = model?.layerCount || 1;
  const gpuLayers = profile.gpuLayersMode === undefined || profile.gpuLayersMode === "manual"
    ? Math.max(0, Math.min(Number(profile.nGpuLayers ?? 0), totalLayers))
    : totalLayers;
  const offloadFraction = gpuLayers / totalLayers;

  let sliderCtx = Number(profile.ctxSize ?? model?.contextLength ?? 4096);
  try {
    sliderCtx = resolveKvContext(profile).totalContext;
  } catch {
    // Backend validation owns the final rejection; keep the panel renderable
    // while a user is correcting an invalid field.
  }
  const cacheTypeK = profile.cacheTypeK ?? "f16";
  const cacheTypeV = profile.cacheTypeV ?? "f16";
  const draftWeightMb = profile.specType && profile.specType !== "disabled" && profile.specDraftModel
    ? state?.models.find((entry) => entry.id === profile.specDraftModel)?.sizeMb ?? 0
    : 0;

  const analyticKvCostBytes = model
    ? modelKvCostPerTokenBytes(model, cacheTypeK, cacheTypeV)
    : 0;
  const analyticKvPerTokenMiB = analyticKvCostBytes / BYTES_PER_MIB;

  // Parse tensor split to distribute KV analytically when no placement offers it
  const gpuCount = gpus.length;
  const rawSplit = profile.tensorSplit;
  const splitWeights = Array.from({ length: gpuCount }, (_, i) => {
    const val = Number(rawSplit?.[i] ?? (i === 0 ? 1 : 0));
    return Number.isFinite(val) && val > 0 ? val : 0;
  });
  const totalWeight = splitWeights.reduce((a, b) => a + b, 0) || 1;

  return gpus.map((gpu, index) => {
    const totalMb = Math.max(1, gpu.vramTotalMb);
    const liveUsedMb = Math.max(0, gpu.vramUsedMb);
    const devPlacement = placement?.devices.find((d) => d.name.toUpperCase() === `CUDA${index}`);
    const share = splitWeights[index] / totalWeight;
    // A per-device buffer already includes offload placement. Only an
    // unplaced aggregate/analytic rate needs the layer and tensor fractions.
    const deviceKvPerTokenMiB = devPlacement?.contextBufferMiB != null && placement?.contextSize
      ? devPlacement.contextBufferMiB / placement.contextSize
      : (placement?.kvPerTokenMiB ?? analyticKvPerTokenMiB) * share * offloadFraction;
    let estimatedAdditionalMb = 0;

    if (model && !loadInProgress) {
      if (loaded) {
        // Loaded model rule: same context = actual loaded usage (estimatedAdditionalMb = 0).
        // Increased context = actual loaded usage + extra KV growth.
        if (sliderCtx > loadedCtxMax) {
          const extraKvMiB = deviceKvPerTokenMiB * (sliderCtx - loadedCtxMax);
          estimatedAdditionalMb = Math.max(0, Math.round(extraKvMiB));
        }
      } else {
        // Unloaded model projection: base weights + base compute + dynamic KV Token delta.
        if (devPlacement) {
          let baseWeights = 0;
          let baseCompute = 0;
          let skipDefaultProjection = false;

          if (
            devPlacement.modelBufferMiB !== undefined &&
            devPlacement.modelBufferMiB !== null &&
            devPlacement.computeBufferMiB !== undefined &&
            devPlacement.computeBufferMiB !== null
          ) {
            baseWeights = devPlacement.modelBufferMiB;
            baseCompute = devPlacement.computeBufferMiB + (devPlacement.recurrentBufferMiB ?? 0);
          } else {
            // Legacy / nvidia-smi total delta fallback
            const totalDelta = Number(
              devPlacement.measuredDeltaMiB ??
              devPlacement.residencyMiB ??
              devPlacement.bufferSizeMiB ??
              0
            );
            if (placement?.contextSize) {
              if (sliderCtx <= placement.contextSize) {
                estimatedAdditionalMb = Math.round(totalDelta);
              } else {
                const extraKv = deviceKvPerTokenMiB * (sliderCtx - placement.contextSize);
                estimatedAdditionalMb = Math.round(totalDelta + extraKv);
              }
              skipDefaultProjection = true;
            } else {
              baseWeights = totalDelta;
              baseCompute = 0;
            }
          }

          if (!skipDefaultProjection) {
            const projectedKvMiB = deviceKvPerTokenMiB * sliderCtx;
            estimatedAdditionalMb = Math.round(baseWeights + baseCompute + projectedKvMiB);
          }
        } else if (model.metadataAvailable) {
          // GGUF Analytic Estimate fallback
          const projectedKvMiB = analyticKvPerTokenMiB * share * sliderCtx * offloadFraction;
          
          const weightsMiB = (model.sizeMb + draftWeightMb) * offloadFraction * share;
          
          const totalComputeMiB = estimateComputeBufferMiBForGpus({
            ctxSize: sliderCtx,
            batchSize: profile.batchSize,
            ubatchSize: profile.ubatchSize,
          });
          const computeMiB = share > 0 ? totalComputeMiB : 0;
          estimatedAdditionalMb = Math.round(weightsMiB + computeMiB + projectedKvMiB);
        }
      }
    }

    const displayUsedMb = liveUsedMb + estimatedAdditionalMb;
    const configuredReserveMiB = Number(profile.fitTarget ?? 0);
    const reserveMiB = !isAdaptivePlacement(profile.gpuLayersMode)
      && !loaded
      && !loadInProgress
      && offloadFraction > 0
      && splitWeights[index] > 0
      ? Math.max(0, Number.isFinite(configuredReserveMiB) ? configuredReserveMiB : 0)
      : 0;
    return {
      gpu,
      liveUsedMb,
      estimatedAdditionalMb,
      displayUsedMb,
      displayTotalMb: totalMb,
      totalMb,
      pct: Math.min(100, Math.round((displayUsedMb / totalMb) * 100)),
      overCapacity: (estimateUpdating ? liveUsedMb : displayUsedMb) > totalMb,
      reserveInsufficient: !estimateUpdating && reserveMiB > 0 && displayUsedMb <= totalMb && displayUsedMb + reserveMiB > totalMb,
      estimateUpdating,
    };
  });
}

export function vramPanelCopy(rows: VramMeterRow[], loadedSelected: boolean, placementOrSource?: string | VramPlacement | null, metadataAvailable?: boolean, adaptivePlacement = false): VramPanelCopy {
  if (rows.some((row) => row.estimateUpdating)) {
    return {
      title: "VRAM Usage + Load Estimate (updating)",
      note: "Fit verdict withheld while re-planning for the current settings. Any retained estimate uses the previous settings; live GPU usage remains current.",
    };
  }
  if (loadedSelected) {
    const hasExtraKv = rows.some((row) => row.estimatedAdditionalMb > 0);
    if (hasExtraKv) {
      return {
        title: "VRAM Usage + Extra KV Estimate",
        note: "Model is loaded; only extra KV cache growth for the increased context is added to live usage.",
      };
    }
    return {
      title: "Detected VRAM Usage",
      note: "Live usage comes from the latest GPU detection; the loaded model is not added again.",
    };
  }

  const placementSource = typeof placementOrSource === "string" ? placementOrSource : placementOrSource?.source;

  const hasFactualSource =
    placementSource === "measured-load" ||
    placementSource === "measured-load-legacy" ||
    placementSource === "fit-print-preload" ||
    placementSource === "fit-print-preload-kv-mode-unverified" ||
    placementSource === "repair-load-min-context" ||
    metadataAvailable === true;

  if (!hasFactualSource) {
    if (metadataAvailable === false) {
      return {
        title: "Detected VRAM Usage",
        note: "Fit verdict withheld: model metadata is unavailable. Live usage comes from GPU detection.",
      };
    }
    return {
      title: "Detected VRAM Usage",
      note: "Fit verdict withheld until Tauri has factual placement data for this profile. Live usage comes from GPU detection.",
    };
  }

  const placementObj = typeof placementOrSource === "object" ? placementOrSource : null;
  let sourceLabel = "analytic estimate";

  if (placementSource === "measured-load") {
    sourceLabel = isComponentizedPlacement(placementObj)
      ? "measured placement"
      : "startup delta";
  } else if (placementSource === "measured-load-legacy") {
    sourceLabel = "previous runtime measurement";
  } else if (placementSource === "fit-print-preload") {
    sourceLabel = "pre-load plan";
  } else if (placementSource === "fit-print-preload-kv-mode-unverified") {
    sourceLabel = "pre-load plan · KV mode unverified";
  } else if (placementSource === "repair-load-min-context") {
    sourceLabel = isComponentizedPlacement(placementObj)
      ? "measured placement"
      : "startup delta";
  }

  const note = sourceLabel.startsWith("previous runtime measurement")
    ? "Fit unverified: this successful placement predates runtime build fingerprinting, so current load behavior can differ. Amber means the reserve is insufficient; red means physical VRAM is exceeded."
    : sourceLabel.startsWith("analytic estimate")
      ? "Fit unverified: the estimate includes weights, KV and compute; the configured reserve (2 GiB minimum per GPU) is kept free, not added to the estimate. Amber means the reserve is insufficient; red means physical VRAM is exceeded."
      : sourceLabel.startsWith("startup delta")
        ? "Fit unverified: the saved startup delta has no per-buffer breakdown. Amber means the reserve is insufficient; red means physical VRAM is exceeded."
        : sourceLabel.includes("KV mode unverified")
          ? "The planner's CLI rejects the KV-mode flag. Its per-GPU memory estimate uses the default KV mode; fit is unverified."
        : sourceLabel === "measured placement" || sourceLabel === "pre-load plan"
          ? "Per-device runtime placement is shown. Amber means the reserve is insufficient; red means the projected allocation exceeds physical VRAM."
        : "The estimate is added to live usage. Amber means the reserve is insufficient; red means the projected allocation exceeds physical VRAM.";
  return {
    title: `VRAM Usage + Load Estimate (${sourceLabel})`,
    note: adaptivePlacement
      ? note.replace("the configured reserve (2 GiB minimum per GPU) is kept free, not added to the estimate.", "no artificial per-GPU reserve is applied.")
        .replace(/Amber means the reserve is insufficient; red means (?:physical VRAM is exceeded|the projected allocation exceeds physical VRAM)\./, "Red indicates projected allocation exceeds physical VRAM; actual allocation determines feasibility.")
      : note,
  };
}
