import { invoke } from "../diagnostics/transitionInstrumentation";

export const SIDECAR_COMMANDS = {
  loadModel: "load_model",
  reloadModel: "reload_model",
  cancelModelLoad: "cancel_model_load",
  unloadModel: "unload_model",
  getStatus: "sidecar_get_status",
  loadEmbeddingModel: "load_embedding_model",
  unloadEmbeddingModel: "unload_embedding_model",
  getEmbeddingStatus: "embedding_sidecar_get_status",} as const;

export interface ModelProfile {
  nGpuLayers?: number;
  gpuLayersMode?: "manual" | "auto" | "adaptive" | "adaptive_ram" | "all";
  adaptiveRamOffload?: boolean;
  adaptiveRamMode?: "off" | "light" | "balanced" | "aggressive";
  pipelineParallelism?: boolean | null;
  tensorSplit?: number[] | null;
  splitMode?: "none" | "layer" | "row" | "tensor";
  mainGpu?: number;
  ctxSize?: number;
  contextMode?: "recommended" | "custom";
  /** Optional hard minimum in context tokens (per slot for reserved KV). */
  recommendedMinContext?: number | null;
  threads?: number;
  /** Projector GGUF id; null/undefined = auto-match a sibling mmproj file in the model's folder at load time. */
  mmproj?: string | null;
  /** Explicit model vision capability (native multimodal); null/undefined = unknown (backend fills it from the loaded server's reported modalities); false also disables mmproj auto-attach. */
  vision?: boolean | null;
  embeddingModelId?: string | null;
  embeddingMode?: boolean;
  flashAttention?: boolean;
  cacheTypeK?: string;
  cacheTypeV?: string;
  batchSize?: number;
  ubatchSize?: number;
  seed?: number;
  lookupTablePlacement?: "auto" | "ram" | "ssd" | "hybrid";
  lookupCacheRamMib?: number | null;
  lookupCacheGpuMib?: number | null;
  mmap?: boolean;
  mlock?: boolean;
  parallel?: number;
  parallelSlots?: number;
  kvMode?: "unified" | "reserved";
  contextPerSlot?: number;
  fit?: boolean;
  fitTarget?: number;
  cachePrompt?: boolean;
  cacheReuse?: number;
  cacheRam?: number;
  warmup?: boolean;
  perf?: boolean;
  specType?: string;
  specDraftNMax?: number;
  specDraftModel?: string | null;
  // ngram-mod's window. Null/undefined means llama.cpp's own default stands --
  // the launcher omits the flag entirely rather than restating it.
  specNgramModNMatch?: number | null;
  specNgramModNMin?: number | null;
  specNgramModNMax?: number | null;
  // Native llama.cpp v0.7.0 host-expert GPU cache budget (MiB).
  moeCacheMib?: number | null;
  // MoE expert weights placed in system RAM (first N layers). The GPU cache
  // requires host-resident experts to have anything to cache.
  nCpuMoe?: number | null;
  // Historical v0.6.0 profile fields retained in stored profiles, but no
  // longer passed to v0.7.0 because they have different semantics.
  moeCacheProfile?: string | null;
  moeCacheSlots?: number | null;
  moeCacheMultiGpu?: boolean | null;
  schedAsyncCpu?: boolean | null;
  repairLoad?: boolean;
  role?: string;
}

export interface SidecarStatus {
  /** Stable local llama-server pool identity (`primary` or `local-N`). */
  serverId: string;
  loaded: boolean;
  modelId: string;
  port: number;
  contextMax: number;
  totalContext?: number;
  contextPerSlot?: number | null;
  parallelSlots?: number;
  kvMode?: string;
  kvUnified?: boolean;
  pid?: number;
  healthReady: boolean;
  args: string[];
  modelPath: string;
  runtimeLane: string;
  runtimeBinary: string;
  recommendedParallel: number;
  chatTemplate?: string | null;
  chatTemplateCaps?: unknown;
  /** Vision capability: explicit profile value, else the loaded server's self-reported modalities; null/undefined = unknown. */
  vision?: boolean | null;
  /** Role the loaded model serves ("caveman" | "subagent" | "both"). */
  role?: string | null;
  /** A model process that outlived its force eject. Present means the machine
   *  still has a server running that this app no longer controls. */
  orphanPid?: number | null;
  orphanModelId?: string | null;
  /** True while an eject has been attempted and the process is still alive.
   *  Loading is blocked until its death is confirmed. */
  unloadFailed?: boolean;
}

export interface UnloadResult {
  modelId: string;
  pid?: number;
  killed: boolean;
  orphanProcessRunning: boolean;
  /** Graceful eject declined to wait: generation owns the lifecycle lock. */
  busy?: boolean;
  /** The runs holding it, so the UI can say what is blocking rather than hang. */
  activeRuns?: ActiveInferenceRun[];
  /** True only after the process is gone and its pool entry was retired. */
  poolRetired?: boolean;
  activeOwners?: Array<{ requestId: string; sessionId?: string | null; requiredContext: number }>;
  availableVramMiB?: number | null;
}

export type ReloadPolicy = "afterCompletion" | "cancelAffectedAndReload";

export interface ReloadDisposition {
  serverId: string;
  modelId: string;
  reloaded: boolean;
  pending: boolean;
  affectedRuns: ActiveInferenceRun[];
  status?: SidecarStatus | null;
}

export interface ActiveInferenceRun {
  requestId: string;
  sessionId?: string | null;
  lane: string;
  label: string;
  background: boolean;
  startedAt: string;
}


export async function loadModel(
  modelId: string,
  profile: ModelProfile,
  // A specific session ID binds the model to that session. Omitted/null means
  // residency only: no session selection or process-default route change.
  sessionId?: string | null,
  loadOperationId?: string,
): Promise<SidecarStatus> {
  return invoke<SidecarStatus>(SIDECAR_COMMANDS.loadModel, {
    modelId,
    profile,
    sessionId: sessionId ?? undefined,
    loadOperationId,
  });
}

export async function reloadModel(
  modelId: string,
  profile: ModelProfile,
  policy: ReloadPolicy = "afterCompletion",
  serverId = "primary",
  sessionId?: string | null,
  loadOperationId?: string,
): Promise<ReloadDisposition> {
  return invoke<ReloadDisposition>(SIDECAR_COMMANDS.reloadModel, {
    modelId,
    profile,
    policy,
    serverId,
    sessionId: sessionId ?? undefined,
    loadOperationId,
  });
}

// The exact load/reload command owns this ID. False means it has not registered
// yet or has already reached readiness/finished; it never cancels another load.
export async function cancelModelLoad(loadOperationId: string): Promise<boolean> {
  return invoke<boolean>(SIDECAR_COMMANDS.cancelModelLoad, { loadOperationId });
}

/**
 * Eject the loaded model. Graceful never waits on the lifecycle lock — it
 * reports `busy` with the runs responsible. Force cancels those runs and kills
 * the sidecar without the lock.
 */
export async function unloadModel(force = false): Promise<UnloadResult> {
  return invoke<UnloadResult>(SIDECAR_COMMANDS.unloadModel, { force });
}

export async function getSidecarStatus(): Promise<SidecarStatus> {
  return invoke<SidecarStatus>(SIDECAR_COMMANDS.getStatus);
}

export async function loadEmbeddingModel(modelId: string, profile: ModelProfile): Promise<SidecarStatus> {
  return invoke<SidecarStatus>(SIDECAR_COMMANDS.loadEmbeddingModel, { modelId, profile });
}

export async function unloadEmbeddingModel(): Promise<UnloadResult> {
  return invoke<UnloadResult>(SIDECAR_COMMANDS.unloadEmbeddingModel);
}

export async function getEmbeddingSidecarStatus(): Promise<SidecarStatus> {
  return invoke<SidecarStatus>(SIDECAR_COMMANDS.getEmbeddingStatus);
}
