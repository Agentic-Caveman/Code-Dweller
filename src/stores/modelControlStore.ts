import { create } from "zustand";
import {
  cancelModelDownload,
  defaultModelProfile,
  getModelControlState,
  listGgufFiles,
  getModelLogo,
  listenModelDownloadProgress,
  pauseModelDownload,
  resumeModelDownload,
  searchHuggingFaceModels,
  startModelDownload,
  type ExplorerGgufFile,
  type HuggingFaceExplorerResult,
  type ModelControlState,
  type ModelDownloadProgress,
  type ModelDownloadRequest,
  type ModelGpuInfo,
  type ModelLibraryEntry,
} from "../ipc/modelControl";
import { loadModelProfile, saveModelProfile } from "../ipc/modelProfiles";
import {
  getSidecarStatus,
  loadEmbeddingModel,
  loadModel,
  unloadModel,
  type ModelProfile,
  type SidecarStatus } from "../ipc/sidecar";

interface ModelControlStore {
  state: ModelControlState | null;
  selectedModelId: string | null;
  profile: ModelProfile;
  explorerQuery: string;
  fitVramOnly: boolean;
  explorerResults: HuggingFaceExplorerResult[];
  explorerFiles: Record<string, ExplorerGgufFile[]>;
  explorerFileLoading: Record<string, boolean>;
  explorerFileErrors: Record<string, string | null>;
  logos: Record<string, string | null>;
  downloads: Record<string, ModelDownloadProgress>;
  statusMessage: string | null;
  error: string | null;
  refresh: (pollNvidia?: boolean) => Promise<ModelControlState>;
  selectModel: (modelId: string) => Promise<void>;
  updateProfile: (patch: Partial<ModelProfile>) => void;
  setOffloadLayers: (layers: number) => void;
  setTensorSplitText: (value: string) => void;
  loadSelectedModel: () => Promise<SidecarStatus>;
  unloadActiveModel: () => Promise<void>;
  selectEmbeddingModel: (modelId: string | null) => Promise<SidecarStatus | null>;
  searchExplorer: (query?: string, fitVramOnly?: boolean) => Promise<HuggingFaceExplorerResult[]>;
  loadGgufFiles: (modelId: string, hfRepo: string) => Promise<void>;
  loadLogo: (key: string, org: string, provider?: string, family?: string) => Promise<void>;
  startDownload: (request: ModelDownloadRequest) => Promise<void>;
  pauseDownload: (downloadId: string) => Promise<void>;
  resumeDownload: (downloadId: string) => Promise<void>;
  cancelDownload: (downloadId: string) => Promise<void>;
  initDownloadProgress: () => void;
  selectedModel: () => ModelLibraryEntry | null;
  projectedVramMb: () => number;
  tensorSplitValues: () => number[] | null;
}

function profileOrDefault(profile: ModelProfile | null | undefined): ModelProfile {
  return { ...defaultModelProfile(), ...(profile ?? {}) };
}

function parseTensorSplit(value: string | number[] | null | undefined): number[] | null {
  if (Array.isArray(value)) {
    const parsed = value.map(Number).filter((item) => Number.isFinite(item) && item >= 0);
    return parsed.length > 0 ? parsed : null;
  }
  if (!value) return null;
  const parsed = String(value)
    .split(",")
    .map((part) => Number(part.trim()))
    .filter((item) => Number.isFinite(item) && item >= 0);
  return parsed.length > 0 ? parsed : null;
}

function detectedGpus(state: ModelControlState | null): ModelGpuInfo[] {
  return state?.hardware.gpus ?? [];
}

function detectedGpuCount(state: ModelControlState | null): number {
  return state?.hardware.gpus.length ?? 0;
}

// VRAM-proportional default split, mirroring the Electron build's behaviour.
function defaultTensorSplitForGpus(gpus: ModelGpuInfo[]): number[] | null {
  if (gpus.length <= 1) return null;
  const total = gpus.reduce((sum, gpu) => sum + gpu.vramTotalMb, 0);
  if (total <= 0) return null;
  return gpus.map((gpu) => Number((gpu.vramTotalMb / total).toFixed(3)));
}

// On zero- and single-GPU systems tensor split is never valid, so drop any
// stale value so it can never leak back into the launch path. On multi-GPU
// systems keep the user-parsed value, or fill VRAM-ratio defaults when null.
function profileForDetectedHardware(profile: ModelProfile, gpus: ModelGpuInfo[]): ModelProfile {
  if (gpus.length <= 1) {
    return { ...profile, tensorSplit: null };
  }
  const parsed = parseTensorSplit(profile.tensorSplit);
  return { ...profile, tensorSplit: parsed ?? defaultTensorSplitForGpus(gpus) };
}

function tensorSplitLaunchError(profile: ModelProfile, gpuCount: number): string | null {
  if (gpuCount <= 1) return null;
  const tensorSplit = parseTensorSplit(profile.tensorSplit);
  if (!tensorSplit) return null;
  if (tensorSplit.length !== gpuCount) {
    return `Tensor split has ${tensorSplit.length} entries, but ${gpuCount} real GPUs are detected.`;
  }
  return null;
}

function profileForLaunch(profile: ModelProfile, gpuCount: number): ModelProfile {
  const error = tensorSplitLaunchError(profile, gpuCount);
  if (error) throw new Error(error);
  if (gpuCount <= 1) {
    return { ...profile, tensorSplit: null };
  }
  return { ...profile, tensorSplit: parseTensorSplit(profile.tensorSplit) };
}

// ---------------------------------------------------------------------------
// Auto-persist: every profile mutation is written to disk immediately.
// A short debounce (300 ms) batches rapid slider drags into a single write.
// ---------------------------------------------------------------------------
let autoPersistTimer: ReturnType<typeof setTimeout> | null = null;

function scheduleAutoPersist(): void {
  if (autoPersistTimer !== null) clearTimeout(autoPersistTimer);
  autoPersistTimer = setTimeout(() => {
    autoPersistTimer = null;
    const s = useModelControlStore.getState();
    const { selectedModelId } = s;
    if (!selectedModelId) return;
    const profileSnapshot = s.profile;
    const cleanProfile = profileForDetectedHardware(profileSnapshot, detectedGpus(s.state));
    saveModelProfile(selectedModelId, cleanProfile)
      .then((result) => {
        // Only apply Rust-normalized values if neither the model nor the
        // profile object has changed since this timer fired.
        useModelControlStore.setState((cur) => {
          if (cur.selectedModelId !== selectedModelId || cur.profile !== profileSnapshot) return {};
          return { profile: result.profile };
        });
      })
      .catch(() => undefined);
  }, 300);
}

// Guards a single app-lifetime subscription to the download-progress event so
// re-mounting the Explorer tab does not stack duplicate listeners.
let downloadListenerStarted = false;

export const useModelControlStore = create<ModelControlStore>((set, get) => ({
  state: null,
  selectedModelId: null,
  profile: defaultModelProfile(),
  explorerQuery: "",
  fitVramOnly: false,
  explorerResults: [],
  explorerFiles: {},
  explorerFileLoading: {},
  explorerFileErrors: {},
  logos: {},
  downloads: {},
  statusMessage: null,
  error: null,

  refresh: async (pollNvidia?: boolean) => {
    const nextState = await getModelControlState(pollNvidia);
    const existingSelected = get().selectedModelId;
    const selected = existingSelected && nextState.models.some((model) => model.id === existingSelected)
      ? existingSelected
      : nextState.models.find((model) => !model.isMmproj)?.id ?? null;
    let profile = get().profile;
    if (selected && selected !== existingSelected) {
      const raw = await loadModelProfile(selected).catch(() => null);
      profile = profileForDetectedHardware(profileOrDefault(raw), nextState.hardware.gpus);
    } else {
      profile = profileForDetectedHardware(profile, nextState.hardware.gpus);
    }
    set({
      state: nextState,
      selectedModelId: selected,
      profile,
      explorerResults: get().explorerResults.length > 0 ? get().explorerResults : nextState.explorerResults,
      error: null });
    return nextState;
  },

  selectModel: async (modelId) => {
    const gpus = detectedGpus(get().state);
    const raw = await loadModelProfile(modelId).catch(() => null);
    const profile = profileForDetectedHardware(profileOrDefault(raw), gpus);
    set({ selectedModelId: modelId, profile, error: null, statusMessage: "Profile loaded" });
  },

  updateProfile: (patch) => {
    // Strip undefined values so they can never shadow a user-set field.
    const safePatch = Object.fromEntries(
      Object.entries(patch).filter(([, v]) => v !== undefined)
    ) as Partial<ModelProfile>;
    set((state) => ({ profile: { ...state.profile, ...safePatch } }));
    scheduleAutoPersist();
  },

  setOffloadLayers: (layers) => {
    set((state) => ({
      profile: { ...state.profile, nGpuLayers: Math.max(0, Math.floor(layers)) } }));
    scheduleAutoPersist();
  },

  setTensorSplitText: (value) => {
    set((state) => ({
      profile: { ...state.profile, tensorSplit: parseTensorSplit(value) } }));
    scheduleAutoPersist();
  },

  loadSelectedModel: async () => {
    const selected = get().selectedModelId;
    if (!selected) throw new Error("No model selected.");
    const gpuCount = detectedGpuCount(get().state);
    const error = tensorSplitLaunchError(get().profile, gpuCount);
    if (error) {
      set({ error });
      throw new Error(error);
    }
    try {
      const status = await loadModel(selected, profileForLaunch(get().profile, gpuCount));
      set({ statusMessage: "Model loaded", error: null });
      return status;
    } catch (loadError) {
      const message = loadError instanceof Error ? loadError.message : String(loadError);
      // A user-initiated cancel is not a failure — no error banner.
      if (message.includes("Model load cancelled")) {
        set({ statusMessage: "Model load cancelled", error: null });
      } else {
        set({ error: message });
      }
      throw loadError;
    } finally {
      // Re-poll nvidia after every load attempt (pass or fail) so the allocator
      // baseline reflects what the GPU actually holds once the load resolves.
      await get().refresh(true);
    }
  },

  unloadActiveModel: async () => {
    await unloadModel();
    set({ statusMessage: "Model unloaded", error: null });
    await get().refresh(true);
  },

  selectEmbeddingModel: async (modelId) => {
    const nextProfile = {
      ...get().profile,
      embeddingModelId: modelId,
      embeddingMode: Boolean(modelId) };
    set({ profile: nextProfile });
    const selected = get().selectedModelId;
    if (selected) await saveModelProfile(selected, nextProfile).catch(() => undefined);
    if (!modelId) {
      await get().refresh(false);
      return null;
    }
    const status = await loadEmbeddingModel(modelId, nextProfile);
    set({ statusMessage: "Embedding model loaded", error: null });
    await get().refresh(true);
    return status;
  },

  searchExplorer: async (query = get().explorerQuery, fitVramOnly = get().fitVramOnly) => {
    const results = await searchHuggingFaceModels(query, fitVramOnly);
    set({ explorerQuery: query, fitVramOnly, explorerResults: results, error: null });
    return results;
  },

  loadGgufFiles: async (modelId, hfRepo) => {
    if (get().explorerFiles[modelId] || get().explorerFileLoading[modelId]) return;
    set((state) => ({
      explorerFileLoading: { ...state.explorerFileLoading, [modelId]: true },
      explorerFileErrors: { ...state.explorerFileErrors, [modelId]: null } }));
    try {
      const files = await listGgufFiles(hfRepo);
      set((state) => ({
        explorerFiles: { ...state.explorerFiles, [modelId]: files },
        explorerFileLoading: { ...state.explorerFileLoading, [modelId]: false } }));
    } catch (error) {
      set((state) => ({
        explorerFileLoading: { ...state.explorerFileLoading, [modelId]: false },
        explorerFileErrors: {
          ...state.explorerFileErrors,
          [modelId]: error instanceof Error ? error.message : "Failed to list GGUF files." } }));
    }
  },

  loadLogo: async (key, org, provider, family) => {
    if (Object.prototype.hasOwnProperty.call(get().logos, key)) return;
    set((state) => ({ logos: { ...state.logos, [key]: null } }));
    try {
      const logo = await getModelLogo(org, provider, family);
      set((state) => ({ logos: { ...state.logos, [key]: logo } }));
    } catch {
      // Leave the null fallback in place; the card renders provider initials.
    }
  },

  startDownload: async (request) => {
    const initial = await startModelDownload(request);
    set((state) => ({
      downloads: { ...state.downloads, [request.downloadId]: initial },
      statusMessage: `Downloading ${initial.filename || request.modelName}`,
      error: null }));
  },

  pauseDownload: async (downloadId) => {
    await pauseModelDownload(downloadId);
  },

  resumeDownload: async (downloadId) => {
    await resumeModelDownload(downloadId);
  },

  cancelDownload: async (downloadId) => {
    await cancelModelDownload(downloadId);
    set((state) => {
      const downloads = { ...state.downloads };
      delete downloads[downloadId];
      return { downloads };
    });
  },

  initDownloadProgress: () => {
    if (downloadListenerStarted) return;
    downloadListenerStarted = true;
    void listenModelDownloadProgress((progress) => {
      const isTerminal = progress.status === "complete" || progress.status === "cancelled";
      useModelControlStore.setState((state) => {
        const downloads = { ...state.downloads };
        if (progress.status === "cancelled") {
          delete downloads[progress.downloadId];
        } else {
          downloads[progress.downloadId] = progress;
        }
        return { downloads };
      });
      if (progress.status === "complete") {
        void useModelControlStore.getState().refresh(false);
      }
      void isTerminal;
    }).catch(() => {
      downloadListenerStarted = false;
    });
  },

  selectedModel: () => {
    const state = get().state;
    const selected = get().selectedModelId;
    return state?.models.find((model) => model.id === selected) ?? null;
  },

  projectedVramMb: () => 0,

  tensorSplitValues: () => parseTensorSplit(get().profile.tensorSplit) }));

import { useEffect } from "react";

const FALLBACK_SIDECAR_STATUS: SidecarStatus = {
  loaded: false,
  modelId: "",
  port: 0,
  contextMax: 0,
  healthReady: false,
  args: [],
  modelPath: "",
  runtimeLane: "",
  runtimeBinary: "",
  recommendedParallel: 0 };

let statusRefreshInFlight = false;

export async function refreshActiveModelStatus(): Promise<SidecarStatus> {
  if (statusRefreshInFlight) {
    return useModelControlStore.getState().state?.inferenceStatus ?? FALLBACK_SIDECAR_STATUS;
  }

  statusRefreshInFlight = true;
  try {
    const status = await getSidecarStatus();
    const current = useModelControlStore.getState().state;
    if (current) {
      const prev = current.inferenceStatus;
      const changed = !prev ||
        prev.loaded !== status.loaded ||
        prev.modelId !== status.modelId ||
        prev.healthReady !== status.healthReady ||
        prev.contextMax !== status.contextMax ||
        prev.pid !== status.pid;

      if (changed) {
        useModelControlStore.setState({
          state: { ...current, inferenceStatus: status } });
      }
    }
    return status;
  } catch (error) {
    console.warn("[model-control] failed to refresh active model status", error);
    return useModelControlStore.getState().state?.inferenceStatus ?? FALLBACK_SIDECAR_STATUS;
  } finally {
    statusRefreshInFlight = false;
  }
}

let pollerInterval: number | null = null;
let pollerSubscribers = 0;

export function useModelPoller() {
  useEffect(() => {
    pollerSubscribers++;
    if (pollerSubscribers === 1 && !pollerInterval) {
      pollerInterval = window.setInterval(() => void refreshActiveModelStatus(), 4000) as unknown as number;
      void refreshActiveModelStatus();
    }
    return () => {
      pollerSubscribers--;
      if (pollerSubscribers === 0 && pollerInterval) {
        window.clearInterval(pollerInterval);
        pollerInterval = null;
      }
    };
  }, []);
}
