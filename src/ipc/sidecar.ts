import { invoke } from "../diagnostics/transitionInstrumentation";

export const SIDECAR_COMMANDS = {
  loadModel: "load_model",
  cancelModelLoad: "cancel_model_load",
  unloadModel: "unload_model",
  getStatus: "sidecar_get_status",
  loadEmbeddingModel: "load_embedding_model",
  unloadEmbeddingModel: "unload_embedding_model",
  getEmbeddingStatus: "embedding_sidecar_get_status",} as const;

export interface ModelProfile {
  nGpuLayers?: number;
  tensorSplit?: number[] | null;
  ctxSize?: number;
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
  mmap?: boolean;
  mlock?: boolean;
  parallel?: number;
  parallelSlots?: number;
  specType?: string;
  specDraftNMax?: number;
  specDraftModel?: string | null;
  repairLoad?: boolean;
  role?: string;
}

export interface SidecarStatus {
  loaded: boolean;
  modelId: string;
  port: number;
  contextMax: number;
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
}

export interface UnloadResult {
  modelId: string;
  pid?: number;
  killed: boolean;
  orphanProcessRunning: boolean;
}





export async function loadModel(modelId: string, profile: ModelProfile): Promise<SidecarStatus> {
  return invoke<SidecarStatus>(SIDECAR_COMMANDS.loadModel, { modelId, profile });
}

// Abort an in-flight load: non-blocking (the load holds the lifecycle lock),
// kills the launching llama-server process.
export async function cancelModelLoad(): Promise<void> {
  await invoke(SIDECAR_COMMANDS.cancelModelLoad);
}

export async function unloadModel(): Promise<UnloadResult> {
  return invoke<UnloadResult>(SIDECAR_COMMANDS.unloadModel);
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

