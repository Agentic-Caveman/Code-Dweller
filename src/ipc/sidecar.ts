import { invoke } from "../diagnostics/transitionInstrumentation";

export const SIDECAR_COMMANDS = {
  loadModel: "load_model",
  unloadModel: "unload_model",
  getStatus: "sidecar_get_status",
  loadEmbeddingModel: "load_embedding_model",
  unloadEmbeddingModel: "unload_embedding_model",
  getEmbeddingStatus: "embedding_sidecar_get_status",
  runSmartPasteRagSidecarProbe: "smart_paste_rag_sidecar_probe",
  runProbe: "sidecar_run_probe",
} as const;

export interface ModelProfile {
  nGpuLayers?: number;
  tensorSplit?: number[] | null;
  ctxSize?: number;
  threads?: number;
  mmproj?: string | null;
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
  repairLoad?: boolean;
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
}

export interface UnloadResult {
  modelId: string;
  pid?: number;
  killed: boolean;
  orphanProcessRunning: boolean;
}

export interface SidecarProbeSummary {
  chunk: "T-05";
  dataRoot: string;
  modelId: string;
  firstPort: number;
  secondPort: number;
  randomPorts: boolean;
  healthReadyBeforeModelLoaded: boolean;
  modelLoadedEventInLog: boolean;
  unloadKilledSidecar: boolean;
  orphanProcessRunning: boolean;
  pathTraversalRejected: boolean;
  pathTraversalRejectedBeforeArgs: boolean;
  processCrashEmitted: boolean;
  modelLoadFailedEmitted: boolean;
  sidecarSpawnedWithExternalBin: boolean;
  kvUnifiedArg: boolean;
  cacheIdleSlotsArg: boolean;
  contextSize: number;
  effectiveContextMax: number;
  nvidiaSmiKnownPathOnly: boolean;
  nvidiaSmiStatus: string;
  firstPid?: number;
  secondPid?: number;
  timestamp: string;
}

export interface SmartPasteRagSidecarProbe {
  chunk: "T-11b";
  modelId: string;
  inferencePid?: number;
  embeddingPid?: number;
  inferencePort: number;
  embeddingPort: number;
  embeddingSidecarRunsAlongsideInference: boolean;
  embeddingArgsIncludeEmbeddingFlag: boolean;
}

export async function loadModel(modelId: string, profile: ModelProfile): Promise<SidecarStatus> {
  return invoke<SidecarStatus>(SIDECAR_COMMANDS.loadModel, { modelId, profile });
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

export async function runSmartPasteRagSidecarProbe(): Promise<SmartPasteRagSidecarProbe> {
  return invoke<SmartPasteRagSidecarProbe>(SIDECAR_COMMANDS.runSmartPasteRagSidecarProbe);
}

export async function runSidecarProbe(): Promise<SidecarProbeSummary> {
  return invoke<SidecarProbeSummary>(SIDECAR_COMMANDS.runProbe);
}
