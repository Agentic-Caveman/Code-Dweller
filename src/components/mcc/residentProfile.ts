import type { ModelProfile } from "../../ipc/sidecar";
import { effectiveAdaptiveRamMode, effectiveSplitMode, isAdaptivePlacement, parseSpecTypes, resolveKvContext } from "../modelControlSettings";

/** A stable comparison of launch settings rather than serialized object
 * identity. Native profiles contain nulls, f32 ratios, and probe metadata;
 * renderer profiles can omit defaults or retain inactive settings. */
function launchSettings(profile: ModelProfile, gpuCount: number) {
  const kv = resolveKvContext(profile);
  const offload = profile.gpuLayersMode ?? "manual";
  const splitMode = effectiveSplitMode(profile);
  const fitting = isAdaptivePlacement(offload) || offload === "auto";
  const spec = parseSpecTypes(profile.specType);
  const cachePrompt = profile.cachePrompt ?? true;
  return {
    offload,
    pipelineParallelism: profile.pipelineParallelism === undefined ? false : profile.pipelineParallelism,
    adaptiveRamOffload: effectiveAdaptiveRamMode(profile) !== "off",
    adaptiveRamMode: effectiveAdaptiveRamMode(profile),
    contextMode: profile.contextMode ?? "custom",
    recommendedMinContext: profile.contextMode === "recommended" && isAdaptivePlacement(profile.gpuLayersMode) ? profile.recommendedMinContext || null : null,
    nGpuLayers: offload === "manual" ? Math.max(0, profile.nGpuLayers ?? 0) : null,
    tensorSplit: !fitting && gpuCount > 1 && profile.tensorSplit?.length
      ? profile.tensorSplit.map(Math.fround) : null,
    splitMode,
    mainGpu: splitMode === "none" || splitMode === "row" ? profile.mainGpu ?? 0 : null,
    kv,
    mmproj: profile.mmproj || null,
    vision: profile.vision ?? null,
    embeddingMode: profile.embeddingMode ?? false,
    embeddingModelId: profile.embeddingMode ? profile.embeddingModelId || null : null,
    flashAttention: profile.flashAttention ?? true,
    cacheTypeK: profile.cacheTypeK ?? "f16",
    cacheTypeV: profile.cacheTypeV ?? "f16",
    batchSize: profile.batchSize ?? 2048,
    ubatchSize: profile.ubatchSize ?? 512,
    threads: profile.threads || null,
    seed: profile.seed ?? -1,
    lookupTablePlacement: profile.lookupTablePlacement ?? "auto",
    lookupCacheRamMib: profile.lookupTablePlacement === "hybrid" ? profile.lookupCacheRamMib ?? 0 : 0,
    lookupCacheGpuMib: profile.lookupTablePlacement === "hybrid" ? profile.lookupCacheGpuMib ?? 0 : 0,
    mmap: profile.mmap ?? false,
    mlock: profile.mlock ?? false,
    fit: profile.fit ?? true,
    fitTarget: isAdaptivePlacement(offload) ? 0 : profile.fitTarget ?? 0,
    cachePrompt,
    cacheReuse: cachePrompt ? profile.cacheReuse ?? 0 : 0,
    cacheRam: Math.max(-1, profile.cacheRam ?? 8192),
    warmup: profile.warmup ?? false,
    perf: profile.perf ?? false,
    spec,
    specDraftNMax: spec.length ? profile.specDraftNMax ?? 16 : null,
    specDraftModel: spec.length ? profile.specDraftModel || null : null,
    specNgramModNMatch: spec.includes("ngram-mod") ? profile.specNgramModNMatch ?? null : null,
    specNgramModNMin: spec.includes("ngram-mod") ? profile.specNgramModNMin ?? null : null,
    specNgramModNMax: spec.includes("ngram-mod") ? profile.specNgramModNMax ?? null : null,
    nCpuMoe: profile.nCpuMoe ?? 0,
    moeCacheMib: profile.moeCacheMib ?? 0,
    schedAsyncCpu: profile.schedAsyncCpu ?? false,
    repairLoad: profile.repairLoad ?? false,
  };
}

export function residentProfileNeedsReload(
  loadedProfile: ModelProfile | null | undefined,
  editedProfile: ModelProfile,
  gpuCount: number,
): boolean {
  // Never claim the settings are already applied when residency exists but
  // its launch configuration could not be established.
  if (!loadedProfile) return true;
  try {
    return JSON.stringify(launchSettings(loadedProfile, gpuCount)) !==
      JSON.stringify(launchSettings(editedProfile, gpuCount));
  } catch {
    return true;
  }
}
