import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { invoke } from "../diagnostics/transitionInstrumentation";
import type { ModelProfile, SidecarStatus } from "./sidecar";

export const MODEL_CONTROL_COMMANDS = {
  getState: "model_control_get_state",
  searchHuggingFace: "model_control_search_huggingface",
  listGgufFiles: "model_control_list_gguf_files",
  getLogo: "model_control_get_logo",
  deleteModel: "model_control_delete_model",
  downloadStart: "model_download_start",
  downloadPause: "model_download_pause",
  downloadResume: "model_download_resume",
  downloadCancel: "model_download_cancel",
  planFitPrint: "plan_fit_print",
} as const;

export const MODEL_DOWNLOAD_PROGRESS_EVENT = "model-download:progress";

export interface ModelLibraryEntry {
  id: string;
  name: string;
  path: string;
  sizeBytes: number;
  sizeMb: number;
  lastModified: string;
  quant: string;
  family: string;
  isMmproj: boolean;
  isEmbeddingCandidate: boolean;
  layerCount: number;
  contextLength: number;
  metadataAvailable: boolean;
}

export interface ModelGpuInfo {
  index: number;
  name: string;
  vramTotalMb: number;
  vramUsedMb: number;
  vramFreeMb: number;
}

export type RuntimeLane = "cuda-blackwell" | "cuda-modern" | "cuda-legacy" | "cpu-only" | "wsl2";

export interface RuntimeGpuInfo extends ModelGpuInfo {
  computeCapability?: string | null;
  sm?: number | null;
}

export interface RuntimeCpuCapabilities {
  architecture: string;
  logicalCores: number;
  avx2: boolean;
  avx512f: boolean;
}

export interface RuntimeDetection {
  gpus: RuntimeGpuInfo[];
  totalVramMb: number;
  cudaVersion?: string | null;
  cudaMajor?: number | null;
  cudaMinor?: number | null;
  cpu: RuntimeCpuCapabilities;
  wslAvailable: boolean;
  runningUnderWsl: boolean;
  wslOptInEnabled: boolean;
  ffmpegAvailable: boolean;
  ffmpegPath?: string | null;
  nvidiaSmiStatus: string;
  os: string;
  recommendedParallel: number;
  detectedAt: string;
}

export interface RuntimeLaneResolution {
  lane: RuntimeLane;
  laneLabel: string;
  sidecarName: string;
  binaryFile: string;
  externalBin: string;
  reason: string;
  compatibleFallbacks: RuntimeLane[];
  wslBlockedByOptIn: boolean;
  migrationNoticeRequired: boolean;
}

export interface RuntimeLaneState {
  chunk: "T-28";
  dataRoot: string;
  storePath: string;
  modelLaunchConfigPath: string;
  detection: RuntimeDetection;
  resolved: RuntimeLaneResolution;
  lastKnownCuda?: string | null;
  lastKnownGpus: RuntimeGpuInfo[];
  lastKnownLane: RuntimeLane;
  recommendedParallel: number;
  ffmpegAvailable: boolean;
  signature: string;
  timestamp: string;
}

export interface ModelHardwareSummary {
  gpus: ModelGpuInfo[];
  totalVramMb: number;
  nvidiaSmiStatus: string;
  cudaVersion?: string | null;
  ffmpegAvailable: boolean;
  ffmpegPath?: string | null;
  runtimeLane: RuntimeLane | string;
  recommendedParallel: number;
}

export interface ExplorerQuant {
  name: string;
  vramGb: number;
  recommended: boolean;
}

export interface ExplorerGgufFile {
  path: string;
  name: string;
  sizeBytes: number;
  quantization: string;
}

export interface HuggingFaceExplorerResult {
  id: string;
  name: string;
  family: string;
  provider: string;
  hfOrg: string;
  hfRepo: string;
  filename: string;
  description: string;
  quantization: string;
  sizeBytes: number;
  requiredVramGb: number;
  contextWindow: number;
  vision: boolean;
  tools: boolean;
  reasoning: boolean;
  fitsDetectedVram: boolean;
  source: string;
  quantizations: ExplorerQuant[];
}

export type ModelDownloadStatus =
  | "resolving"
  | "downloading"
  | "paused"
  | "complete"
  | "error"
  | "cancelled"
  | string;

export interface ModelDownloadProgress {
  downloadId: string;
  status: ModelDownloadStatus;
  downloadedBytes: number;
  totalBytes: number;
  percent: number;
  etaSeconds?: number | null;
  modelId?: string | null;
  filePath?: string | null;
  error?: string | null;
  modelName: string;
  filename: string;
  quantization?: string | null;
  hfRepo?: string | null;
}

export interface ModelDownloadRequest {
  downloadId: string;
  hfRepo: string;
  modelName: string;
  quantization?: string | null;
  filename?: string | null;
  sizeBytes?: number | null;
}

export interface ModelPlacementDevice {
  name: string;
  bufferSizeMiB: number;
  rawPreLoadUsedMiB?: number | null;
  rawPostLoadUsedMiB?: number | null;
  usedVramMiB?: number | null;
  vramTotalMiB?: number | null;
  measuredDeltaMiB?: number | null;
}

export interface MeasuredModelPlacement {
  modelId: string;
  source: string;
  profile: ModelProfile;
  devices: ModelPlacementDevice[];
  measuredAt: string;
}

export interface ModelControlState {
  dataRoot: string;
  models: ModelLibraryEntry[];
  embeddingModels: ModelLibraryEntry[];
  mmprojModels: ModelLibraryEntry[];
  hardware: ModelHardwareSummary;
  runtime: RuntimeLaneState;
  inferenceStatus: SidecarStatus;
  embeddingStatus: SidecarStatus;
  measuredPlacements: Record<string, MeasuredModelPlacement[]>;
  explorerResults: HuggingFaceExplorerResult[];
  downloads: ModelDownloadProgress[];
  timestamp: string;
}





function hasTauriRuntime() {
  return Boolean((globalThis as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__);
}

async function fetchDevModelControlJson<T>(path: string, init?: RequestInit): Promise<T> {
  const response = await fetch(path, { cache: "no-store", ...init });
  if (!response.ok) throw new Error(`Model control fallback unavailable: ${path}`);
  return response.json() as Promise<T>;
}

export async function getModelControlState(pollNvidia?: boolean): Promise<ModelControlState> {
  try {
    return await invoke<ModelControlState>(MODEL_CONTROL_COMMANDS.getState, { pollNvidia });
  } catch (error) {
    if (hasTauriRuntime()) throw error;
    return fetchDevModelControlJson<ModelControlState>("/__codedweller/model-control-state");
  }
}

export async function searchHuggingFaceModels(query: string, fitVramOnly: boolean): Promise<HuggingFaceExplorerResult[]> {
  try {
    return await invoke<HuggingFaceExplorerResult[]>(MODEL_CONTROL_COMMANDS.searchHuggingFace, {
      query,
      fitVramOnly,
    });
  } catch (error) {
    if (hasTauriRuntime()) throw error;
    const params = new URLSearchParams({ query, fitVramOnly: String(fitVramOnly) });
    return fetchDevModelControlJson<HuggingFaceExplorerResult[]>(`/__codedweller/model-control-hf-search?${params.toString()}`);
  }
}

export async function listGgufFiles(hfRepo: string): Promise<ExplorerGgufFile[]> {
  try {
    return await invoke<ExplorerGgufFile[]>(MODEL_CONTROL_COMMANDS.listGgufFiles, { hfRepo });
  } catch (error) {
    if (hasTauriRuntime()) throw error;
    return [];
  }
}

export async function getModelLogo(
  org: string,
  provider?: string,
  family?: string,
): Promise<string | null> {
  try {
    return await invoke<string | null>(MODEL_CONTROL_COMMANDS.getLogo, { org, provider, family });
  } catch (error) {
    if (hasTauriRuntime()) throw error;
    return null;
  }
}

// Permanently delete a local model file (and optionally its mmproj projector).
// Returns the deleted model ids.
export async function deleteLocalModel(
  modelId: string,
  options?: { deleteMmproj?: boolean; mmprojId?: string | null },
): Promise<string[]> {
  return invoke<string[]>(MODEL_CONTROL_COMMANDS.deleteModel, {
    modelId,
    deleteMmproj: options?.deleteMmproj ?? false,
    mmprojId: options?.mmprojId ?? null,
  });
}

export async function startModelDownload(request: ModelDownloadRequest): Promise<ModelDownloadProgress> {
  return invoke<ModelDownloadProgress>(MODEL_CONTROL_COMMANDS.downloadStart, { request });
}

export async function pauseModelDownload(downloadId: string): Promise<void> {
  await invoke(MODEL_CONTROL_COMMANDS.downloadPause, { downloadId });
}

export async function resumeModelDownload(downloadId: string): Promise<void> {
  await invoke(MODEL_CONTROL_COMMANDS.downloadResume, { downloadId });
}

export async function cancelModelDownload(downloadId: string): Promise<void> {
  await invoke(MODEL_CONTROL_COMMANDS.downloadCancel, { downloadId });
}

export async function listenModelDownloadProgress(
  handler: (payload: ModelDownloadProgress) => void,
): Promise<UnlistenFn> {
  return listen<ModelDownloadProgress>(MODEL_DOWNLOAD_PROGRESS_EVENT, (event) => handler(event.payload));
}

/**
 * Run `llama-fit-params --fit-print` for a model + profile to obtain an
 * allocator-grade pre-load placement before the model is ever loaded. The
 * backend rejects profiles fit-print cannot plan (mmproj / embedding /
 * speculative) with a descriptive error the caller can surface as the
 * metadata-unavailable reason.
 */
export async function planFitPrint(modelId: string, profile: ModelProfile): Promise<MeasuredModelPlacement> {
  return invoke<MeasuredModelPlacement>(MODEL_CONTROL_COMMANDS.planFitPrint, { modelId, profile });
}

export function defaultModelProfile(): ModelProfile {
  return {
    nGpuLayers: 0,
    tensorSplit: null,
    ctxSize: 4096,
    flashAttention: true,
    cacheTypeK: "f16",
    cacheTypeV: "f16",
    batchSize: 2048,
    ubatchSize: 512,
    mmap: true,
    mlock: false,
    parallel: 4,
    embeddingMode: false,
    specType: "disabled",
    specDraftNMax: 2,
  };
}
