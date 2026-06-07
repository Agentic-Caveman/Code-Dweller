import { create } from "zustand";
import {
  defaultModelProfile,
  downloadHuggingFaceModel,
  getModelControlState,
  searchHuggingFaceModels,
  type HuggingFaceExplorerResult,
  type ModelControlState,
  type ModelDownloadProgress,
  type ModelLibraryEntry,
} from "../ipc/modelControl";
import { loadModelProfile, saveModelProfile, type ModelProfileSaveResult } from "../ipc/modelProfiles";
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
  activeDownload: ModelDownloadProgress | null;
  statusMessage: string | null;
  error: string | null;
  refresh: (pollNvidia?: boolean) => Promise<ModelControlState>;
  selectModel: (modelId: string) => Promise<void>;
  updateProfile: (patch: Partial<ModelProfile>) => void;
  setOffloadLayers: (layers: number) => void;
  setTensorSplitText: (value: string) => void;
  saveSelectedProfile: () => Promise<ModelProfileSaveResult>;
  loadSelectedModel: () => Promise<SidecarStatus>;
  unloadActiveModel: () => Promise<void>;
  selectEmbeddingModel: (modelId: string | null) => Promise<SidecarStatus | null>;
  searchExplorer: (query?: string, fitVramOnly?: boolean) => Promise<HuggingFaceExplorerResult[]>;
  downloadExplorerModel: (model: HuggingFaceExplorerResult) => Promise<ModelDownloadProgress>;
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

function detectedGpuCount(state: ModelControlState | null): number {
  return state?.hardware.gpus.length ?? 0;
}

// On zero- and single-GPU systems tensor split is never valid, so drop any
// stale value so it can never leak back into the launch path. On multi-GPU
// systems keep the parsed value as-is (count is validated separately).
function profileForDetectedHardware(profile: ModelProfile, gpuCount: number): ModelProfile {
  if (gpuCount <= 1) {
    return { ...profile, tensorSplit: null };
  }
  return { ...profile, tensorSplit: parseTensorSplit(profile.tensorSplit) };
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

export const useModelControlStore = create<ModelControlStore>((set, get) => ({
  state: null,
  selectedModelId: null,
  profile: defaultModelProfile(),
  explorerQuery: "",
  fitVramOnly: false,
  explorerResults: [],
  activeDownload: null,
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
      profile = profileForDetectedHardware(
        profileOrDefault(await loadModelProfile(selected).catch(() => null)),
        nextState.hardware.gpus.length,
      );
    } else {
      profile = profileForDetectedHardware(profile, nextState.hardware.gpus.length);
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
    const profile = profileForDetectedHardware(
      profileOrDefault(await loadModelProfile(modelId).catch(() => null)),
      detectedGpuCount(get().state),
    );
    set({ selectedModelId: modelId, profile, error: null, statusMessage: "Profile loaded" });
  },

  updateProfile: (patch) => {
    set((state) => ({ profile: { ...state.profile, ...patch } }));
  },

  setOffloadLayers: (layers) => {
    set((state) => ({
      profile: { ...state.profile, nGpuLayers: Math.max(0, Math.floor(layers)) } }));
  },

  setTensorSplitText: (value) => {
    set((state) => ({
      profile: { ...state.profile, tensorSplit: parseTensorSplit(value) } }));
  },

  saveSelectedProfile: async () => {
    const selected = get().selectedModelId;
    if (!selected) throw new Error("No model selected.");
    const profile = profileForDetectedHardware(get().profile, detectedGpuCount(get().state));
    const result = await saveModelProfile(selected, profile);
    set({ profile: result.profile, statusMessage: "Profile saved", error: null });
    await get().refresh(false);
    return result;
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
      set({ error: loadError instanceof Error ? loadError.message : String(loadError) });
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

  downloadExplorerModel: async (model) => {
    const downloadId = `download-${Date.now()}`;
    set({
      activeDownload: {
        downloadId,
        status: "resolving",
        downloadedBytes: 0,
        totalBytes: model.sizeBytes,
        percent: 0,
        modelName: model.name,
        filename: model.filename } });
    const progress = await downloadHuggingFaceModel({
      downloadId,
      hfRepo: model.hfRepo,
      modelName: model.name,
      filename: model.filename,
      sizeBytes: model.sizeBytes });
    set({ activeDownload: progress, statusMessage: "Download complete", error: null });
    await get().refresh(false);
    return progress;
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
