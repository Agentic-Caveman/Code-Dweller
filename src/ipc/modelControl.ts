import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { invoke } from "../diagnostics/transitionInstrumentation";
import type { ActiveInferenceRun, ModelProfile, SidecarStatus } from "./sidecar";

export const MODEL_CONTROL_COMMANDS = {
  getState: "model_control_get_state",
  storageGetState: "model_storage_get_state",
  storageSetDownloadDirectory: "model_storage_set_download_directory",
  storageAddDirectory: "model_storage_add_directory",
  storageRemoveDirectory: "model_storage_remove_directory",
  ejectServer: "eject_server",
  searchHuggingFace: "model_control_search_huggingface",
  listGgufFiles: "model_control_list_gguf_files",
  modelCard: "model_control_model_card",
  getLogo: "model_control_get_logo",
  deleteModel: "model_control_delete_model",
  downloadStart: "model_download_start",
  downloadList: "model_download_list",
  downloadPause: "model_download_pause",
  downloadResume: "model_download_resume",
  downloadCancel: "model_download_cancel",
  planFitPrint: "plan_fit_print",
} as const;

export const MODEL_DOWNLOAD_PROGRESS_EVENT = "model-download:progress";

export type ModelRole = "llm" | "mmproj" | "draft" | "embedding";

export interface ModelLibraryEntry {
  id: string;
  name: string;
  path: string;
  /** Linked user-owned model directories are discoverable and loadable, never deleted by MCC. */
  readOnly?: boolean;
  sizeBytes: number;
  sizeMb: number;
  lastModified: string;
  quant: string;
  family: string;
  /**
   * What the file actually is, decided from its GGUF header rather than its
   * name. Only `llm` belongs in a model list; the rest have their own
   * selectors.
   */
  role: ModelRole;
  /** Readable name, from the GGUF header where the converter wrote one. */
  displayName: string;
  /** `general.size_label` — "27B", "35B-A3B". */
  paramsLabel: string | null;
  /** Publisher, from the header or the download folder. */
  organization: string | null;
  /** `general.architecture` — what the model was built from. */
  architecture: string | null;
  /**
   * The model's self-declared identity from the converter-written header:
   * readable `general.name`, and `general.basename`. Branding uses their
   * presence to tell a model that is its own thing from an anonymous copy.
   */
  generalName?: string | null;
  generalBasename?: string | null;
  isMmproj: boolean;
  isEmbeddingCandidate: boolean;
  layerCount: number;
  contextLength: number;
  metadataAvailable: boolean;
}

export interface ModelStorageDirectory {
  id: string;
  path: string;
}

export interface ModelStorageState {
  downloadLocation: string;
  defaultDownloadLocation: string;
  usingDefaultDownloadLocation: boolean;
  additionalModelDirectories: ModelStorageDirectory[];
}

export async function getModelStorageState(): Promise<ModelStorageState> {
  return invoke<ModelStorageState>(MODEL_CONTROL_COMMANDS.storageGetState);
}

export async function setModelDownloadDirectory(directory: string | null): Promise<ModelStorageState> {
  return invoke<ModelStorageState>(MODEL_CONTROL_COMMANDS.storageSetDownloadDirectory, { directory });
}

export async function addModelDirectory(directory: string): Promise<ModelStorageState> {
  return invoke<ModelStorageState>(MODEL_CONTROL_COMMANDS.storageAddDirectory, { directory });
}

export async function removeModelDirectory(id: string): Promise<ModelStorageState> {
  return invoke<ModelStorageState>(MODEL_CONTROL_COMMANDS.storageRemoveDirectory, { id });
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

/** A GPU that is present but not NVIDIA — AMD, Intel, anything else. Detected
 *  separately because `gpus` comes from nvidia-smi and is NVIDIA-only. */
export interface RuntimeOtherGpuInfo {
  name: string;
  vendor: string;
  driverVersion?: string | null;
  vramTotalMb?: number | null;
}

export interface RuntimeDetection {
  gpus: RuntimeGpuInfo[];
  /** The backend has always sent this; it was missing from this interface, so
   *  every surface that listed GPUs silently listed only the NVIDIA ones. */
  otherGpus?: RuntimeOtherGpuInfo[];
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

/**
 * One `.gguf` in a repo, as the hub lists it.
 *
 * Turning this list into the choices a person has — shards collapsed,
 * projectors marked, quants read off the names — is `groupRepoFiles` in
 * `explorerViews.ts`, which is the only copy of those rules.
 */
export interface ExplorerRepoFile {
  path: string;
  name: string;
  sizeBytes: number;
}

/** What the repo says about itself, for the detail pane. */
export interface ModelCardInfo {
  repo: string;
  downloads: number;
  likes: number;
  lastModified?: string | null;
  license?: string | null;
  pipeline?: string | null;
  tags: string[];
  /** Read out of the GGUF header by the hub — not guessed from the name. */
  architecture?: string | null;
  parameters?: number | null;
  contextLength?: number | null;
  readme?: string | null;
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
  downloads: number;
  likes: number;
  updatedAt?: string | null;
}

export interface HuggingFaceExplorerPage {
  results: HuggingFaceExplorerResult[];
  nextCursor: string | null;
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
  runtimeSignature?: string;
  devices: ModelPlacementDevice[];
  measuredAt: string;
}

export interface ModelLoadFailureGpu {
  index: number;
  totalVramMiB: number;
  usedVramMiB: number;
  freeVramMiB: number;
}

export interface ModelLoadFailure {
  modelId: string;
  profile: ModelProfile;
  runtimeSignature: string;
  failedAt: string;
  failedGpuIndex?: number | null;
  requestedAllocationMiB?: number | null;
  gpusAtStart: ModelLoadFailureGpu[];
  message: string;
}

export interface ModelControlState {
  dataRoot: string;
  models: ModelLibraryEntry[];
  embeddingModels: ModelLibraryEntry[];
  mmprojModels: ModelLibraryEntry[];
  hardware: ModelHardwareSummary;
  runtime: RuntimeLaneState;
  runtimeBuildSignature?: string;
  lookupTableArchitectures?: string[];
  lookupTableHybridArchitectures?: string[];
  inferenceStatus: SidecarStatus;
  embeddingStatus: SidecarStatus;
  localServers: LocalServerStatus[];
  measuredPlacements: Record<string, MeasuredModelPlacement[]>;
  loadFailures?: Record<string, ModelLoadFailure[]>;
  explorerResults: HuggingFaceExplorerResult[];
  downloads: ModelDownloadProgress[];
  timestamp: string;
}

export interface LocalServerOwner {
  requestId: string;
  sessionId?: string | null;
  requiredContext: number;
}

export interface LocalServerStatus {
  serverId: string;
  modelId: string;
  endpoint: string;
  healthy: boolean;
  loaded: boolean;
  healthReady: boolean;
  pid?: number | null;
  loadedProfile?: ModelProfile | null;
  runtimePlacement?: RuntimePlacementReport | null;
  effectiveContext?: number | null;
  activeOwners: LocalServerOwner[];
  availableVramMiB?: number | null;
  orphanPid?: number | null;
  unloadFailed: boolean;
}

export interface RuntimePlacementReport {
  layerSplit: { total: number; devices: Record<string, number> } | null;
  layerSplitNotApplicable: boolean;
  pipelineParallelism: boolean | null;
  effectiveMmap?: boolean | null;
  modelBuffersMib?: Record<string, number>;
  fileBackedModelBytes?: number | null;
  fileBackedLookupBytes?: number;
  ramLookupBytes?: number;
  lookupCache?: Record<string, RuntimeLookupCacheTier>;
  mtp?: { sharedWeights: boolean; fileBackedModelBytes?: number | null; fileBackedLookupBytes?: number; ramLookupBytes?: number; lookupCache?: Record<string, RuntimeLookupCacheTier> } | null;
  partialRamOffload?: boolean | null;
}

export interface ServerEjectResult {
  serverId: string;
  modelId: string;
  pid?: number | null;
  killed: boolean;
  orphanProcessRunning: boolean;
  busy: boolean;
  activeOwners: LocalServerOwner[];
  affectedSessionIds: string[];
  poolRetired: boolean;
  availableVramMiB?: number | null;
  unloadFailed: boolean;
  orphanPid?: number | null;
  activeRuns: ActiveInferenceRun[];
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

export async function ejectServer(serverId: string, force = false): Promise<ServerEjectResult> {
  return invoke<ServerEjectResult>(MODEL_CONTROL_COMMANDS.ejectServer, { serverId, force });
}

export async function searchHuggingFaceModels(
  query: string,
  fitVramOnly: boolean,
  cursor?: string | null,
): Promise<HuggingFaceExplorerPage> {
  try {
    return await invoke<HuggingFaceExplorerPage>(MODEL_CONTROL_COMMANDS.searchHuggingFace, {
      query,
      fitVramOnly,
      cursor: cursor ?? null,
    });
  } catch (error) {
    if (hasTauriRuntime()) throw error;
    const params = new URLSearchParams({ query, fitVramOnly: String(fitVramOnly) });
    if (cursor) params.set("cursor", cursor);
    return fetchDevModelControlJson<HuggingFaceExplorerPage>(`/__codedweller/model-control-hf-search?${params.toString()}`);
  }
}

export async function listGgufFiles(hfRepo: string): Promise<ExplorerRepoFile[]> {
  try {
    return await invoke<ExplorerRepoFile[]>(MODEL_CONTROL_COMMANDS.listGgufFiles, { hfRepo });
  } catch (error) {
    if (hasTauriRuntime()) throw error;
    const params = new URLSearchParams({ hfRepo });
    return fetchDevModelControlJson<ExplorerRepoFile[]>(
      `/__codedweller/model-control-gguf-files?${params.toString()}`,
    );
  }
}

export async function getModelCard(hfRepo: string): Promise<ModelCardInfo> {
  try {
    return await invoke<ModelCardInfo>(MODEL_CONTROL_COMMANDS.modelCard, { hfRepo });
  } catch (error) {
    if (hasTauriRuntime()) throw error;
    const params = new URLSearchParams({ hfRepo });
    return fetchDevModelControlJson<ModelCardInfo>(
      `/__codedweller/model-control-model-card?${params.toString()}`,
    );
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

/** Downloads that survived a restart, rebuilt from the manifest and the
 *  `.part` files still on disk. Returns them paused and resumable. */
export async function listModelDownloads(): Promise<ModelDownloadProgress[]> {
  return invoke<ModelDownloadProgress[]>(MODEL_CONTROL_COMMANDS.downloadList);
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
    gpuLayersMode: "manual",
    pipelineParallelism: false,
    tensorSplit: null,
    splitMode: "layer",
    mainGpu: 0,
    ctxSize: 4096,
    flashAttention: true,
    cacheTypeK: "f16",
    cacheTypeV: "f16",
    batchSize: 2048,
    ubatchSize: 512,
    lookupTablePlacement: "auto",
    mmap: false,
    mlock: false,
    parallel: 4,
    kvMode: "unified",
    fit: true,
    fitTarget: 0,
    cachePrompt: true,
    cacheReuse: 0,
    cacheRam: 8192,
    warmup: false,
    perf: false,
    embeddingMode: false,
    specType: "disabled",
    specDraftNMax: 2,
  };
}

export interface RuntimeLookupCacheTier { device: string; requestedBytes: number; payloadBytes: number; tagBytes: number; rows: number; }
