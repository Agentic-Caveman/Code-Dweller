import { invoke } from "@tauri-apps/api/core";

export const SIDECAR_COMMANDS = {
  loadModel: "load_model",
  unloadModel: "unload_model",
  getStatus: "sidecar_get_status",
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

export async function loadModel(modelId: string, profile: ModelProfile): Promise<SidecarStatus> {
  return invoke<SidecarStatus>(SIDECAR_COMMANDS.loadModel, { modelId, profile });
}

export async function unloadModel(): Promise<UnloadResult> {
  return invoke<UnloadResult>(SIDECAR_COMMANDS.unloadModel);
}

export async function getSidecarStatus(): Promise<SidecarStatus> {
  return invoke<SidecarStatus>(SIDECAR_COMMANDS.getStatus);
}

export async function runSidecarProbe(): Promise<SidecarProbeSummary> {
  return invoke<SidecarProbeSummary>(SIDECAR_COMMANDS.runProbe);
}
