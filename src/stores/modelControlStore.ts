import { create } from "zustand";
import {
  cancelModelDownload,
  defaultModelProfile,
  getModelControlState,
  listGgufFiles,
  getModelCard,
  getModelLogo,
  listenModelDownloadProgress,
  listModelDownloads,
  pauseModelDownload,
  resumeModelDownload,
  searchHuggingFaceModels,
  startModelDownload,
  type ExplorerRepoFile,
  type HuggingFaceExplorerResult,
  type ModelControlState,
  type ModelDownloadProgress,
  type ModelDownloadRequest,
  type ModelCardInfo,
  type ModelGpuInfo,
  type ModelLibraryEntry,
  ejectServer as ejectServerCommand,
  type ServerEjectResult,
} from "../ipc/modelControl";
import type { ExplorerSort } from "../components/mcc/explorerViews";

export type ModelControlTab = "Local" | "Explorer" | "Frontier" | "Integrations" | "Optimization";
import { loadModelProfile, saveModelProfile } from "../ipc/modelProfiles";
import {
  cancelModelLoad,
  getSidecarStatus,
  loadEmbeddingModel,
  loadModel,
  reloadModel,
  unloadModel,
  type ActiveInferenceRun,
  type ModelProfile,
  type ReloadDisposition,
  type ReloadPolicy,
  type SidecarStatus } from "../ipc/sidecar";
import { inferenceActiveRuns, inferenceCancel, inferenceCancelAll } from "../ipc/inference";
import { isAdaptivePlacement, resolveKvContext, samePlacementProfile } from "../components/modelControlSettings";
import { currentPlacementEvidence, placementEvidence, type PlacementEvidence } from "../ipc/placementOptimization";

interface MccLoadOperation {
  id: string;
  cancelled: boolean;
  dispatched: boolean;
  settled: boolean;
}

export async function requestMccLoadCancellation(
  operation: MccLoadOperation | null,
  current: () => MccLoadOperation | null,
  cancel = cancelModelLoad,
): Promise<void> {
  if (!operation || operation.cancelled || operation.settled) return;
  operation.cancelled = true;
  if (!operation.dispatched) return;
  // An IPC can arrive before its load command has registered. Retry only
  // while this exact dispatch owns the MCC load button.
  while (current() === operation && !operation.settled) {
    if (await cancel(operation.id).catch(() => false)) return;
    await new Promise(resolve => setTimeout(resolve, 50));
  }
}

interface MccPlacementRecovery {
  modelId: string;
  profile: ModelProfile;
  failureStatus: "no_feasible_placement" | "calibration_failed";
  failureDetail: string | null;
  nearMiss: PlacementEvidence["nearMiss"];
}

interface ModelControlStore {
  activeTab: ModelControlTab;
  setActiveTab: (tab: ModelControlTab) => void;
  state: ModelControlState | null;
  selectedModelId: string | null;
  profile: ModelProfile;
  explorerQuery: string;
  fitVramOnly: boolean;
  explorerResults: HuggingFaceExplorerResult[];
  explorerNextCursor: string | null;
  explorerSearchLoading: boolean;
  explorerSearchError: string | null;
  /** The repo file lists as the hub gave them; grouped for display by
   *  `groupRepoFiles`. */
  explorerFiles: Record<string, ExplorerRepoFile[]>;
  explorerFileLoading: Record<string, boolean>;
  explorerFileErrors: Record<string, string | null>;
  /** Model cards, keyed by repo. Fetched once per repo per session. */
  explorerCards: Record<string, ModelCardInfo>;
  explorerCardLoading: Record<string, boolean>;
  /** The repo whose detail pane is open; null shows the empty state. */
  selectedExplorerId: string | null;
  explorerSort: ExplorerSort;
  logos: Record<string, string | null>;
  downloads: Record<string, ModelDownloadProgress>;
  statusMessage: string | null;
  error: string | null;
  refresh: (pollNvidia?: boolean) => Promise<ModelControlState>;
  selectModel: (modelId: string) => Promise<void>;
  updateProfile: (patch: Partial<ModelProfile>) => void;
  setOffloadLayers: (layers: number) => void;
  setTensorSplitText: (value: string) => void;
  // The MCC command outlives its tab and panel. Keep its identity, progress,
  // evidence and recovery together in application state, not React state.
  mccLoadOperation: (MccLoadOperation & { modelId: string }) | null;
  mccLoadElapsedSeconds: number;
  mccLoadEvidence: PlacementEvidence | null;
  mccPlacementRecovery: MccPlacementRecovery | null;
  clearMccPlacementRecovery: () => void;
  loadMccModel: (modelId: string, reload: boolean, policy?: ReloadPolicy) => Promise<boolean>;
  cancelMccLoad: () => Promise<void>;
  loadSelectedModel: (sessionId: string | null, profileSnapshot?: ModelProfile, loadOperationId?: string) => Promise<SidecarStatus>;
  reloadSelectedModel: (sessionId: string | null, policy?: ReloadPolicy, profileSnapshot?: ModelProfile, loadOperationId?: string) => Promise<ReloadDisposition>;
  /** Runs currently blocking a graceful eject, surfaced by the last attempt. */
  activeRuns: ActiveInferenceRun[];
  ejectBlocked: boolean;
  /** A force eject left the model process alive. Loading is blocked until it is
   *  confirmed dead; Force Eject stays available, because retrying it is the
   *  way out. */
  unloadFailed: boolean;
  /** Graceful eject. Resolves false when generation holds the lifecycle lock;
   *  `activeRuns` then names what is blocking it. */
  unloadActiveModel: () => Promise<boolean>;
  /** Cancels every run, waits briefly, then kills the sidecar. */
  forceUnloadActiveModel: () => Promise<void>;
  ejectServer: (serverId: string, force?: boolean) => Promise<ServerEjectResult>;
  refreshActiveRuns: () => Promise<void>;
  stopRun: (requestId: string, sessionId: string | null) => Promise<void>;
  stopAllRuns: () => Promise<void>;
  selectEmbeddingModel: (modelId: string | null) => Promise<SidecarStatus | null>;
  searchExplorer: (query?: string, fitVramOnly?: boolean, append?: boolean) => Promise<HuggingFaceExplorerResult[]>;
  loadGgufFiles: (modelId: string, hfRepo: string) => Promise<void>;
  loadModelCard: (hfRepo: string) => Promise<void>;
  invalidateExplorerAccess: () => void;
  selectExplorerModel: (modelId: string | null) => void;
  setExplorerSort: (sort: ExplorerSort) => void;
  loadLogo: (key: string, org: string, provider?: string, family?: string) => Promise<void>;
  startDownload: (request: ModelDownloadRequest) => Promise<void>;
  /** One choice can be many files (shards, a projector); the queue takes them
   *  one at a time. */
  startDownloads: (requests: ModelDownloadRequest[]) => Promise<void>;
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
  const kv = resolveKvContext(profile);
  const launchProfile: ModelProfile = {
    ...profile,
    fitTarget: isAdaptivePlacement(profile.gpuLayersMode) ? 0 : profile.fitTarget ?? 0,
    kvMode: kv.mode,
    parallel: kv.parallel,
    parallelSlots: undefined,
    ctxSize: kv.totalContext,
    contextPerSlot: kv.mode === "reserved" ? kv.contextPerSlot : undefined,
  };
  if (gpuCount <= 1) {
    return { ...launchProfile, tensorSplit: null };
  }
  return { ...launchProfile, tensorSplit: parseTensorSplit(profile.tensorSplit) };
}

// ---------------------------------------------------------------------------
// Auto-persist: every profile mutation is written to disk immediately.
// A short debounce (300 ms) batches rapid slider drags into a single write.
// ---------------------------------------------------------------------------
// A delayed write owns the model/profile that scheduled it, not whatever
// happens to be selected when the timer expires. Serialize writes per model.
let selectionEpoch = 0;
const pendingProfiles = new Map<string, { profile: ModelProfile; timer: ReturnType<typeof setTimeout> }>();
const profileWrites = new Map<string, Promise<void>>();

function scheduleAutoPersist(): void {
  const s = useModelControlStore.getState();
  const modelId = s.selectedModelId;
  if (!modelId) return;
  const profileSnapshot = s.profile;
  const pending = pendingProfiles.get(modelId);
  if (pending) clearTimeout(pending.timer);
  const timer = setTimeout(() => {
    const previous = profileWrites.get(modelId) ?? Promise.resolve();
    const write = previous.catch(() => undefined).then(async () => {
      const cleanProfile = profileForDetectedHardware(profileSnapshot, detectedGpus(useModelControlStore.getState().state));
      const result = await saveModelProfile(modelId, cleanProfile);
      useModelControlStore.setState(cur => {
        if (cur.selectedModelId !== modelId || cur.profile !== profileSnapshot) return {};
        return { profile: result.profile };
      });
    }).catch(() => undefined).finally(() => {
      if (pendingProfiles.get(modelId)?.profile === profileSnapshot) pendingProfiles.delete(modelId);
      if (profileWrites.get(modelId) === write) profileWrites.delete(modelId);
    });
    profileWrites.set(modelId, write);
  }, 300);
  pendingProfiles.set(modelId, { profile: profileSnapshot, timer });
}

async function readSelectedProfile(modelId: string): Promise<ModelProfile> {
  const pending = pendingProfiles.get(modelId);
  if (pending) return pending.profile;
  const raw = await loadModelProfile(modelId).catch(() => null);
  return pendingProfiles.get(modelId)?.profile ?? profileOrDefault(raw);
}

// Guards a single app-lifetime subscription to the download-progress event so
// re-mounting the Explorer tab does not stack duplicate listeners.
let downloadListenerStarted = false;
let explorerSearchRequestId = 0;
let explorerAccessEpoch = 0;

const LAST_SELECTED_MODEL_KEY = "cd.mcc.lastSelectedModel";

function rememberSelectedModel(modelId: string | null) {
  try {
    if (modelId) globalThis.localStorage?.setItem(LAST_SELECTED_MODEL_KEY, modelId);
    else globalThis.localStorage?.removeItem(LAST_SELECTED_MODEL_KEY);
  } catch {
    // A full or unavailable localStorage must never break model selection.
  }
}

function recallSelectedModel(): string | null {
  try {
    return globalThis.localStorage?.getItem(LAST_SELECTED_MODEL_KEY) ?? null;
  } catch {
    return null;
  }
}

/** Which model the panel should open on.
 *
 *  `selectedModelId` starts null on every launch and was never persisted, so the
 *  fallback -- first non-mmproj entry in whatever order the backend listed -- ran
 *  every single time. That is why the panel always opened on the same arbitrary
 *  model rather than the one last used.
 *
 *  Order: whatever is actually loaded right now, else the last model the user
 *  picked, else the old first-in-list fallback. Each candidate is checked against
 *  the current library so a deleted or renamed model cannot pin the panel to a
 *  dead id. */
function pickDefaultModel(state: ModelControlState): string | null {
  const has = (id: string | null | undefined) =>
    !!id && state.models.some((model) => model.id === id && !model.isMmproj);

  const live = state.inferenceStatus?.loaded ? state.inferenceStatus.modelId : null;
  if (has(live)) return live as string;

  const remembered = recallSelectedModel();
  if (has(remembered)) return remembered as string;

  return state.models.find((model) => !model.isMmproj)?.id ?? null;
}

export const useModelControlStore = create<ModelControlStore>((set, get) => ({
  activeTab: "Local",
  setActiveTab: (activeTab) => set({ activeTab }),
  state: null,
  selectedModelId: null,
  profile: defaultModelProfile(),
  explorerQuery: "",
  fitVramOnly: false,
  explorerResults: [],
  explorerNextCursor: null,
  explorerSearchLoading: false,
  explorerSearchError: null,
  explorerFiles: {},
  explorerFileLoading: {},
  explorerFileErrors: {},
  explorerCards: {},
  explorerCardLoading: {},
  selectedExplorerId: null,
  explorerSort: "relevance",
  logos: {},
  downloads: {},
  statusMessage: null,
  error: null,
  mccLoadOperation: null,
  mccLoadElapsedSeconds: 0,
  mccLoadEvidence: null,
  mccPlacementRecovery: null,
  clearMccPlacementRecovery: () => set({ mccPlacementRecovery: null }),
  cancelMccLoad: () => requestMccLoadCancellation(get().mccLoadOperation, () => get().mccLoadOperation),

  loadMccModel: async (modelId, reload, policy = "afterCompletion") => {
    if (get().mccLoadOperation || get().selectedModelId !== modelId) return false;
    const operation = { id: crypto.randomUUID(), modelId, cancelled: false, dispatched: false, settled: false };
    const attemptedProfile = get().profile;
    const startedAt = performance.now();
    let previousAttemptId: string | null | undefined;
    let stopped = false;
    let loadFailed = false;
    let pollTimer: ReturnType<typeof setTimeout> | undefined;
    const readAttempt = async () => {
      if (previousAttemptId === undefined) return null;
      const evidence = currentPlacementEvidence(await placementEvidence(modelId), modelId, previousAttemptId);
      if (evidence && get().mccLoadOperation === operation) set({ mccLoadEvidence: evidence });
      return evidence;
    };
    const poll = async () => {
      try {
        if (previousAttemptId !== undefined) {
          const evidence = currentPlacementEvidence(await placementEvidence(modelId), modelId, previousAttemptId);
          if (!stopped && evidence && get().mccLoadOperation === operation) set({ mccLoadEvidence: evidence });
        }
      } catch { /* Status retrieval must never prevent model loading. */ }
      finally { if (!stopped) pollTimer = setTimeout(poll, 500); }
    };
    set({ mccLoadOperation: operation, mccLoadEvidence: null, mccLoadElapsedSeconds: 0,
      mccPlacementRecovery: null, error: null });
    const progressTimer = setInterval(() => {
      set({ mccLoadElapsedSeconds: Math.floor((performance.now() - startedAt) / 1000) });
    }, 1000);
    try {
      if (isAdaptivePlacement(attemptedProfile.gpuLayersMode)) {
        try { previousAttemptId = (await placementEvidence(modelId)).attempt?.id ?? null; }
        catch { /* Unknown prior identity: do not show stale evidence. */ }
      }
      if (operation.cancelled || get().selectedModelId !== modelId) return false;
      operation.dispatched = true;
      if (previousAttemptId !== undefined) void poll();
      // MCC residency never binds an individual chat session.
      if (reload) await get().reloadSelectedModel(null, policy, attemptedProfile, operation.id);
      else await get().loadSelectedModel(null, attemptedProfile, operation.id);
      return true;
    } catch (error) {
      loadFailed = true;
      const message = describeError(error);
      if (message.includes("Model load cancelled")) set({ statusMessage: "Model load cancelled", error: null });
      else set({ error: message });
      return false;
    } finally {
      operation.settled = true;
      stopped = true;
      clearTimeout(pollTimer);
      clearInterval(progressTimer);
      if (operation.dispatched) {
        const evidence = await readAttempt().catch(() => null);
        const live = get();
        const attempt = evidence?.attempt;
        const status = attempt?.status;
        // Recovery is a user decision, not a capacity verdict. A quantified
        // memory deficit is useful evidence but is not required for escalation.
        if (loadFailed && !operation.cancelled && (status === "no_feasible_placement" || status === "calibration_failed")
          && live.selectedModelId === modelId && samePlacementProfile(live.profile, attemptedProfile)) {
          set({ mccPlacementRecovery: {
            modelId, profile: attemptedProfile, failureStatus: status,
            failureDetail: attempt?.detail ?? null, nearMiss: evidence?.nearMiss ?? null,
          } });
        }
      }
      if (get().mccLoadOperation === operation) set({ mccLoadOperation: null });
    }
  },

  refresh: async (pollNvidia?: boolean) => {
    const nextState = await getModelControlState(pollNvidia);
    const existingSelected = get().selectedModelId;
    const selected = existingSelected && nextState.models.some((model) => model.id === existingSelected)
      ? existingSelected
      : pickDefaultModel(nextState);
    const epoch = selectionEpoch;
    const snapshot = get().profile;
    let profile = snapshot;
    if (selected && selected !== existingSelected) {
      profile = await readSelectedProfile(selected);
    }
    // A polling refresh must never overwrite a newer selection or editor
    // revision with a profile loaded before that change.
    const current = get();
    const canApplySelection = epoch === selectionEpoch && current.selectedModelId === existingSelected
      && current.profile === snapshot;
    set({
      state: nextState,
      ...(canApplySelection ? { selectedModelId: selected,
        profile: profileForDetectedHardware(profile, nextState.hardware.gpus) } : {}),
      explorerResults: current.explorerResults.length > 0 ? current.explorerResults : nextState.explorerResults,
      error: null });
    return nextState;
  },

  selectModel: async (modelId) => {
    const epoch = ++selectionEpoch;
    // Re-clicking the current model must not re-read a stale disk snapshot
    // and replace unsaved edits while the user is preparing a load.
    if (get().selectedModelId === modelId) return;
    const raw = await readSelectedProfile(modelId);
    if (epoch !== selectionEpoch) return;
    const profile = profileForDetectedHardware(raw, detectedGpus(get().state));
    rememberSelectedModel(modelId);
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

  loadSelectedModel: async (sessionId, profileSnapshot = get().profile, loadOperationId) => {
    const selected = get().selectedModelId;
    if (!selected) throw new Error("No model selected.");
    const gpuCount = detectedGpuCount(get().state);
    const error = tensorSplitLaunchError(profileSnapshot, gpuCount);
    if (error) {
      set({ error });
      throw new Error(error);
    }
    try {
      const launchProfile = profileForLaunch(profileSnapshot, gpuCount);
      // The MCC supplies null for residency only. Session pickers supply the
      // owner id to select that same model for one chat. In either case the
      // backend reuses an already-resident server or allocates a new one;
      // restarting an existing server requires the explicit Reload action.
      const status = await loadModel(
        selected,
        launchProfile,
        sessionId ?? null,
        loadOperationId,
      );
      set({ statusMessage: "Model loaded", error: null });
      return status;
    } catch (loadError) {
      const message = describeError(loadError);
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

  activeRuns: [],
  ejectBlocked: false,
  unloadFailed: false,

  unloadActiveModel: async () => {
    const result = await unloadModel(false);
    if (result.busy) {
      // Never queue behind the generation: say what holds the lock and let the
      // user decide whether to force it.
      set({
        activeRuns: result.activeRuns ?? [],
        ejectBlocked: true,
        statusMessage: "Model busy — generation in progress",
        error: null });
      return false;
    }
    set({ activeRuns: [], ejectBlocked: false, unloadFailed: false, statusMessage: "Model unloaded", error: null });
    await get().refresh(true);
    return true;
  },

  forceUnloadActiveModel: async () => {
    const result = await unloadModel(true);
    // The backend re-checks the PID after the hard kill, so a surviving process
    // is a fact, not a guess. Reporting "force-ejected" over it would tell the
    // user the VRAM is free while the server still holds it.
    if (result.orphanProcessRunning || result.poolRetired === false) {
      // `ejectBlocked` stays true: the backend refuses to load another model
      // while the orphan lives, so the Load button must not look available.
      // Force Eject itself stays usable — retrying it is the way out, and the
      // backend retargets the orphan PID on the second attempt.
      set({
        activeRuns: [],
        ejectBlocked: true,
        unloadFailed: true,
        statusMessage: null,
        error: `Force eject did not fully retire the local server${
          result.pid ? ` (pid ${result.pid})` : ""
        }. Active work must finish before it can be reused.` });
      await get().refresh(true);
      return;
    }
    set({ activeRuns: [], ejectBlocked: false, unloadFailed: false, statusMessage: "Model force-ejected", error: null });
    await get().refresh(true);
  },

  reloadSelectedModel: async (sessionId, policy = "afterCompletion", profileSnapshot = get().profile, loadOperationId) => {
    const selected = get().selectedModelId;
    if (!selected) throw new Error("No model selected.");
    try {
      const gpuCount = detectedGpuCount(get().state);
      const normalizedSelected = selected.replace(/\\/g, "/");
      const resident = get().state?.localServers.find(
        (server) =>
          server.loaded &&
          server.modelId.replace(/\\/g, "/") === normalizedSelected,
      );
      const disposition = await reloadModel(
        selected,
        profileForLaunch(profileSnapshot, gpuCount),
        policy,
        resident?.serverId ?? "primary",
        sessionId,
        loadOperationId,
      );
      if (!disposition.reloaded || !disposition.status) {
        const affected = disposition.affectedRuns.map((run) => run.requestId).join(", ");
        throw new Error(
          `Model reload is waiting for active requests${affected ? `: ${affected}` : "."}`,
        );
      }
      set({ statusMessage: "Model reloaded", error: null });
      return disposition;
    } catch (reloadError) {
      const message = describeError(reloadError);
      if (message.includes("Model load cancelled")) {
        set({ statusMessage: "Model load cancelled", error: null });
      } else {
        set({ error: message });
      }
      throw reloadError;
    } finally {
      await get().refresh(true);
    }
  },

  ejectServer: async (serverId, force = false) => {
    const result = await ejectServerCommand(serverId, force);
    if (result.busy && !force) {
      set({
        activeRuns: result.activeRuns ?? [],
        ejectBlocked: true,
        statusMessage: "Server busy — generation in progress",
        error: null,
      });
      return result;
    }
    if (result.orphanProcessRunning || !result.poolRetired) {
      set({
        activeRuns: result.activeRuns ?? [],
        ejectBlocked: true,
        unloadFailed: result.unloadFailed || result.orphanProcessRunning,
        statusMessage: null,
        error: `Server ${serverId} was not fully retired${result.pid ? ` (pid ${result.pid})` : ""}.`,
      });
    } else {
      set({
        activeRuns: [],
        ejectBlocked: false,
        unloadFailed: false,
        statusMessage: `Server ${serverId} ejected`,
        error: null,
      });
    }
    await get().refresh(true);
    return result;
  },

  refreshActiveRuns: async () => {
    const runs = await inferenceActiveRuns().catch(() => [] as ActiveInferenceRun[]);
    // A surviving orphan keeps the block regardless of run count: there are no
    // runs left, and clearing on that basis would re-enable Load over a process
    // the backend will refuse to load alongside.
    set({ activeRuns: runs, ejectBlocked: get().unloadFailed || (get().ejectBlocked && runs.length > 0) });
  },

  stopRun: async (requestId, sessionId) => {
    if (sessionId) {
      await inferenceCancel(requestId, sessionId).catch(() => false);
    }
    await get().refreshActiveRuns();
  },

  stopAllRuns: async () => {
    await inferenceCancelAll().catch(() => [] as string[]);
    await get().refreshActiveRuns();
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

  searchExplorer: async (query = get().explorerQuery, fitVramOnly = get().fitVramOnly, append = false) => {
    const current = get();
    const cursor = append ? current.explorerNextCursor : null;
    if (append && (!cursor || current.explorerSearchLoading)) return current.explorerResults;
    const requestId = ++explorerSearchRequestId;
    set(append
      ? { explorerSearchLoading: true, explorerSearchError: null }
      : {
          explorerQuery: query,
          fitVramOnly,
          explorerResults: [],
          explorerNextCursor: null,
          explorerSearchLoading: true,
          explorerSearchError: null,
          error: null,
        });
    try {
      const page = await searchHuggingFaceModels(query, fitVramOnly, cursor);
      if (requestId !== explorerSearchRequestId) return get().explorerResults;
      const results = append
        ? [...new Map([...get().explorerResults, ...page.results].map((model) => [model.id, model])).values()]
        : page.results;
      set({
        explorerResults: results,
        explorerNextCursor: page.nextCursor,
        explorerSearchLoading: false,
        explorerSearchError: null,
      });
      return results;
    } catch (error) {
      if (requestId === explorerSearchRequestId) {
        set({
          explorerSearchLoading: false,
          explorerSearchError: error instanceof Error ? error.message : "Could not load Hugging Face results.",
        });
      }
      return get().explorerResults;
    }
  },

  invalidateExplorerAccess: () => {
    // Never reuse content or pending results authorized under a prior account.
    explorerAccessEpoch++;
    set({ explorerFiles: {}, explorerFileLoading: {}, explorerFileErrors: {}, explorerCards: {}, explorerCardLoading: {} });
  },

  loadGgufFiles: async (modelId, hfRepo) => {
    if (get().explorerFiles[modelId] || get().explorerFileLoading[modelId]) return;
    const epoch = explorerAccessEpoch;
    set((state) => ({
      explorerFileLoading: { ...state.explorerFileLoading, [modelId]: true },
      explorerFileErrors: { ...state.explorerFileErrors, [modelId]: null } }));
    try {
      const files = await listGgufFiles(hfRepo);
      if (epoch !== explorerAccessEpoch) return;
      set((state) => ({
        explorerFiles: { ...state.explorerFiles, [modelId]: files },
        explorerFileLoading: { ...state.explorerFileLoading, [modelId]: false } }));
    } catch (error) {
      if (epoch !== explorerAccessEpoch) return;
      set((state) => ({
        explorerFileLoading: { ...state.explorerFileLoading, [modelId]: false },
        explorerFileErrors: {
          ...state.explorerFileErrors,
          [modelId]: error instanceof Error ? error.message : "Failed to list GGUF files." } }));
    }
  },

  loadModelCard: async (hfRepo) => {
    const store = get();
    if (store.explorerCards[hfRepo] || store.explorerCardLoading[hfRepo]) return;
    const epoch = explorerAccessEpoch;
    set((state) => ({ explorerCardLoading: { ...state.explorerCardLoading, [hfRepo]: true } }));
    try {
      const card = await getModelCard(hfRepo);
      if (epoch !== explorerAccessEpoch) return;
      set((state) => ({
        explorerCards: { ...state.explorerCards, [hfRepo]: card },
        explorerCardLoading: { ...state.explorerCardLoading, [hfRepo]: false } }));
    } catch {
      if (epoch !== explorerAccessEpoch) return;
      // The card is extra detail, never the thing itself — a repo with no
      // reachable card still lists, selects and downloads.
      set((state) => ({ explorerCardLoading: { ...state.explorerCardLoading, [hfRepo]: false } }));
    }
  },

  selectExplorerModel: (modelId) => set({ selectedExplorerId: modelId }),

  setExplorerSort: (sort) => set({ explorerSort: sort }),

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

  startDownloads: async (requests) => {
    for (const request of requests) {
      await get().startDownload(request);
    }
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
    // The job registry dies with the process; the manifest and the `.part`
    // files do not. Asking the backend to rebuild the list is what makes a
    // download interrupted by a crash or a quit visible -- and resumable --
    // instead of a stranded file nothing in the UI admits to.
    //
    // A live download always wins: a row that arrived by event during this
    // session is newer than any snapshot taken at boot.
    void listModelDownloads()
      .then((restored) => {
        useModelControlStore.setState((state) => ({
          downloads: {
            ...Object.fromEntries(restored.map((download) => [download.downloadId, download])),
            ...state.downloads,
          },
        }));
      })
      .catch(() => undefined);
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
import { describeError } from "../lib/describeError";

const FALLBACK_SIDECAR_STATUS: SidecarStatus = {
  serverId: "primary",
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
