import { invoke } from "../diagnostics/transitionInstrumentation";
import type { ModelProfile, SidecarStatus } from "./sidecar";

export const MODEL_CONTROL_COMMANDS = {
  getState: "model_control_get_state",
  searchHuggingFace: "model_control_search_huggingface",
  downloadHuggingFace: "model_control_download_huggingface",
  runHuggingFaceProbe: "model_control_run_huggingface_probe",
  runProbe: "model_control_run_probe",
} as const;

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

export interface RuntimeProbeState {
  systemChanged: boolean;
  probeRan: boolean;
  probeSkipped: boolean;
  probeSucceeded: boolean;
  fallbackUsed: boolean;
  primaryLane: RuntimeLane;
  finalLane: RuntimeLane;
  notice?: string | null;
  updateSuggestion?: string | null;
  latencyMs: number;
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
  probe: RuntimeProbeState;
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

export interface HuggingFaceExplorerResult {
  id: string;
  name: string;
  family: string;
  provider: string;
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
}

export interface ModelDownloadProgress {
  downloadId: string;
  status: "resolving" | "downloading" | "complete" | "error" | "cancelled" | string;
  downloadedBytes: number;
  totalBytes: number;
  percent: number;
  modelId?: string | null;
  filePath?: string | null;
  error?: string | null;
  modelName: string;
  filename: string;
}

export interface ModelDownloadRequest {
  downloadId: string;
  hfRepo: string;
  modelName: string;
  filename: string;
  sizeBytes?: number | null;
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
  explorerResults: HuggingFaceExplorerResult[];
  downloads: ModelDownloadProgress[];
  timestamp: string;
}

export interface ModelControlProbeSummary {
  chunk: "T-14";
  dataRoot: string;
  libraryListsAllGguf: boolean;
  libraryModelCount: number;
  layerOffloadVramUpdatesLive: boolean;
  tensorSplitControlWorks: boolean;
  profileSaveLoadWithSnapshot: boolean;
  embeddingDropdownLoadsSidecar: boolean;
  huggingFaceSearchReturnsResults: boolean;
  huggingFaceDownloadCompletes: boolean;
  activeModelIndicatorVisible: boolean;
  activeModelId?: string | null;
  downloadProgress: ModelDownloadProgress;
  timestamp: string;
}

export interface HuggingFaceExplorerProbeSummary {
  chunk: "T-17";
  dataRoot: string;
  liveSearchReturnsResults: boolean;
  liveSearchError?: string | null;
  searchResultCount: number;
  ggufFileResolved: boolean;
  ggufResolveError?: string | null;
  hardwareFilterApplies: boolean;
  safeRepoRejected: boolean;
  pathTraversalRejected: boolean;
  encodedResolveUrl: boolean;
  downloadProgressPersisted: boolean;
  downloadProgressComplete: boolean;
  browserDomConfirmed: boolean;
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

export async function getModelControlState(): Promise<ModelControlState> {
  try {
    return await invoke<ModelControlState>(MODEL_CONTROL_COMMANDS.getState);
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

export async function downloadHuggingFaceModel(request: ModelDownloadRequest): Promise<ModelDownloadProgress> {
  try {
    return await invoke<ModelDownloadProgress>(MODEL_CONTROL_COMMANDS.downloadHuggingFace, { request });
  } catch (error) {
    if (hasTauriRuntime()) throw error;
    return fetchDevModelControlJson<ModelDownloadProgress>("/__codedweller/model-control-hf-download", {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify(request),
    });
  }
}

export async function runModelControlProbe(): Promise<ModelControlProbeSummary> {
  try {
    return await invoke<ModelControlProbeSummary>(MODEL_CONTROL_COMMANDS.runProbe);
  } catch (error) {
    if (hasTauriRuntime()) throw error;
    return fetchDevModelControlJson<ModelControlProbeSummary>("/__codedweller/model-control-verification-state");
  }
}

export async function runHuggingFaceExplorerProbe(): Promise<HuggingFaceExplorerProbeSummary> {
  try {
    return await invoke<HuggingFaceExplorerProbeSummary>(MODEL_CONTROL_COMMANDS.runHuggingFaceProbe);
  } catch (error) {
    if (hasTauriRuntime()) throw error;
    return fetchDevModelControlJson<HuggingFaceExplorerProbeSummary>("/__codedweller/hf-explorer-verification-state");
  }
}

export function defaultModelProfile(): ModelProfile {
  return {
    nGpuLayers: 0,
    tensorSplit: [1],
    ctxSize: 4096,
    flashAttention: true,
    cacheTypeK: "f16",
    cacheTypeV: "f16",
    batchSize: 2048,
    ubatchSize: 512,
    mmap: true,
    mlock: false,
    parallel: 2,
    embeddingMode: false,
    specType: "disabled",
    specDraftNMax: 2,
  };
}
