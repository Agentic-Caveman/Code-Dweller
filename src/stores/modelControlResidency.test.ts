import { beforeEach, describe, expect, mock, test } from "bun:test";

const loadCalls: unknown[][] = [];
const reloadCalls: unknown[][] = [];
const cancelCalls: string[] = [];
let deferredLoad: Promise<typeof residentStatus> | null = null;
let evidence = { attempt: { id: "old-attempt", modelId: "model-a.gguf", status: "failed" } } as unknown as import("../ipc/placementOptimization").PlacementEvidence;
const actualPlacement = await import("../ipc/placementOptimization");
mock.module("../ipc/placementOptimization", () => ({
  ...actualPlacement,
  placementEvidence: async () => evidence,
}));

const actualSidecar = await import("../ipc/sidecar");
const actualModelControl = await import("../ipc/modelControl");
const actualModelProfiles = await import("../ipc/modelProfiles");
const profileReads = new Map<string, (profile: ReturnType<typeof actualModelControl.defaultModelProfile>) => void>();
mock.module("../ipc/modelProfiles", () => ({
  ...actualModelProfiles,
  loadModelProfile: (id: string) => ["older.gguf", "newer.gguf"].includes(id)
    ? new Promise(resolve => profileReads.set(id, resolve))
    : Promise.resolve(actualModelControl.defaultModelProfile()),
}));

const residentStatus = {
  loaded: true,
  healthReady: true,
  modelId: "model-a.gguf",
  modelPath: "model-a.gguf",
  port: 4321,
  contextMax: 8192,
  role: "unified",
  serverId: "primary",
  loadGeneration: 1,
} as const;

const controlState = {
  dataRoot: "E:/models",
  models: [],
  embeddingModels: [],
  mmprojModels: [],
  hardware: {
    gpus: [],
    totalVramMb: 0,
    nvidiaSmiStatus: "ok",
    ffmpegAvailable: false,
    runtimeLane: "cpu-only",
    recommendedParallel: 1,
  },
  runtime: {} as never,
  inferenceStatus: residentStatus,
  embeddingStatus: { ...residentStatus, loaded: false, modelId: "" },
  localServers: [
    {
      serverId: "primary",
      modelId: "model-a.gguf",
      endpoint: "http://127.0.0.1:4321/v1/chat/completions",
      healthy: true,
      loaded: true,
      healthReady: true,
      activeOwners: [],
      unloadFailed: false,
    },
  ],
  measuredPlacements: {},
  explorerResults: [],
  downloads: [],
  timestamp: "now",
} as never;

let refreshedControlState = controlState;

mock.module("../ipc/sidecar", () => ({
  ...actualSidecar,
  loadModel: async (...args: unknown[]) => {
    loadCalls.push(args);
    return deferredLoad ?? residentStatus;
  },
  cancelModelLoad: async (id: string) => { cancelCalls.push(id); return true; },
  reloadModel: async (...args: unknown[]) => {
    reloadCalls.push(args);
    return {
      reloaded: true,
      affectedRuns: [],
      status: residentStatus,
    };
  },
}));

mock.module("../ipc/modelControl", () => ({
  ...actualModelControl,
  getModelControlState: async () => refreshedControlState,
}));

const { useModelControlStore } = await import("./modelControlStore");

describe("local model residency actions", () => {
  beforeEach(() => {
    profileReads.clear();
    loadCalls.length = 0;
    reloadCalls.length = 0;
    cancelCalls.length = 0;
    deferredLoad = null;
    refreshedControlState = controlState;
    useModelControlStore.setState({
      state: controlState,
      selectedModelId: "model-a.gguf",
      error: null,
      statusMessage: null,
    });
  });

  test("Load reuses/allocates residency and never restarts an already resident model", async () => {
    await useModelControlStore.getState().loadSelectedModel("session-a");

    expect(loadCalls).toHaveLength(1);
    expect(loadCalls[0]?.[0]).toBe("model-a.gguf");
    expect(loadCalls[0]?.[2]).toBe("session-a");
    expect(reloadCalls).toHaveLength(0);
  });

  test("MCC Load uses residency only, leaving every session unselected", async () => {
    await useModelControlStore.getState().loadSelectedModel(null);

    expect(loadCalls).toHaveLength(1);
    expect(loadCalls[0]?.[0]).toBe("model-a.gguf");
    expect(loadCalls[0]?.[2]).toBeNull();
    expect(reloadCalls).toHaveLength(0);
  });

  test("a delayed profile response cannot replace a newer selection", async () => {
    const store = useModelControlStore.getState();
    const older = store.selectModel("older.gguf");
    const newer = store.selectModel("newer.gguf");
    profileReads.get("newer.gguf")!({ ...actualModelControl.defaultModelProfile(), ctxSize: 8192, gpuLayersMode: "adaptive" });
    await newer;
    profileReads.get("older.gguf")!({ ...actualModelControl.defaultModelProfile(), ctxSize: 4096 });
    await older;
    expect(useModelControlStore.getState().selectedModelId).toBe("newer.gguf");
    expect(useModelControlStore.getState().profile.ctxSize).toBe(8192);
    await store.selectModel("newer.gguf");
    expect(useModelControlStore.getState().profile.ctxSize).toBe(8192);
  });

  test("MCC dispatch uses the captured Custom profile despite later editor changes", async () => {
    const snapshot = { ...actualModelControl.defaultModelProfile(), gpuLayersMode: "adaptive" as const,
      ctxSize: 8192, contextMode: "custom" as const, parallel: 1, cacheTypeK: "q8_0", cacheTypeV: "q8_0",
      pipelineParallelism: false };
    useModelControlStore.setState({ profile: { ...snapshot, contextMode: "recommended", ctxSize: 4096 } });
    // Keep refresh deterministic; it is unrelated to the dispatch assertion.
    const result = useModelControlStore.getState().loadSelectedModel(null, snapshot);
    expect(loadCalls[0]?.[1]).toMatchObject(snapshot);
    // The refresh after load may pick the resident default if the fixture has
    // no models; the captured IPC call is already established.
    await result;
  });

  test("MCC calibration survives navigation and cancels the original dispatch without a duplicate load", async () => {
    const store = useModelControlStore.getState();
    const modelId = "model-a.gguf";
    const profile = { ...actualModelControl.defaultModelProfile(), gpuLayersMode: "adaptive" as const };
    useModelControlStore.setState({ profile, activeTab: "Local", mccLoadOperation: null, mccLoadEvidence: null });
    evidence = { attempt: { id: "old-attempt", modelId, status: "failed" } } as typeof evidence;
    let rejectLoad!: (reason: Error) => void;
    deferredLoad = new Promise((_resolve, reject) => { rejectLoad = reject; });
    const pending = store.loadMccModel(modelId, false);
    try {
      await Bun.sleep(0);
      const operation = useModelControlStore.getState().mccLoadOperation!;
      expect(operation.dispatched).toBe(true);
      expect(useModelControlStore.getState().mccLoadEvidence).toBeNull();
      expect(loadCalls[0]?.[3]).toBe(operation.id);
      store.setActiveTab("Optimization");
      evidence = { attempt: { id: "new-attempt", modelId, status: "calibrating" } } as typeof evidence;
      await Bun.sleep(1100);
      store.setActiveTab("Local");
      const resumed = useModelControlStore.getState();
      expect(resumed.mccLoadOperation).toBe(operation);
      expect(resumed.mccLoadEvidence?.attempt?.id).toBe("new-attempt");
      expect(resumed.mccLoadElapsedSeconds).toBeGreaterThanOrEqual(1);
      expect(await resumed.loadMccModel(modelId, false)).toBe(false);
      expect(loadCalls).toHaveLength(1);
      await resumed.cancelMccLoad();
      expect(cancelCalls).toEqual([operation.id]);
      expect(operation.cancelled).toBe(true);
      evidence = { attempt: { id: "new-attempt", modelId, status: "cancelled" } } as typeof evidence;
      rejectLoad(new Error("Model load cancelled"));
      expect(await pending).toBe(false);
      expect(useModelControlStore.getState().mccLoadOperation).toBeNull();
      expect(useModelControlStore.getState().mccLoadEvidence?.attempt?.status).toBe("cancelled");
      expect(useModelControlStore.getState().mccPlacementRecovery).toBeNull();
    } finally {
      rejectLoad(new Error("Model load cancelled"));
      await pending;
      deferredLoad = null;
    }
  });

  test("first placement failure escalates even without a quantified memory deficit", async () => {
    const modelId = "model-a.gguf";
    const profile = { ...actualModelControl.defaultModelProfile(), gpuLayersMode: "adaptive" as const, tensorSplit: null };
    refreshedControlState = { ...controlState as object, models: [{ id: modelId, isMmproj: false }] } as never;
    for (const status of ["calibration_failed", "no_feasible_placement"] as const) {
      useModelControlStore.setState({ selectedModelId: modelId, profile, mccLoadOperation: null });
      evidence = { attempt: { id: "old-attempt", modelId, status: "failed" } } as typeof evidence;
      let rejectLoad!: (reason: Error) => void;
      deferredLoad = new Promise((_resolve, reject) => { rejectLoad = reject; });
      const pending = useModelControlStore.getState().loadMccModel(modelId, false);
      try {
        await Bun.sleep(0);
        expect(useModelControlStore.getState().mccLoadOperation?.dispatched).toBe(true);
        const detail = "Full-GPU feasibility is unresolved; insufficient capacity is not proven";
        evidence = { attempt: { id: "new-attempt", modelId, status, detail }, nearMiss: null } as typeof evidence;
        rejectLoad(new Error(detail));
        expect(await pending).toBe(false);
        const result = useModelControlStore.getState();
        expect(result.mccLoadOperation).toBeNull();
        expect(result.mccPlacementRecovery).toMatchObject({ modelId, profile, failureStatus: status, failureDetail: detail, nearMiss: null });
        expect(result.profile).toMatchObject(profile);
      } finally {
        rejectLoad(new Error("Model load cancelled"));
        await pending;
        deferredLoad = null;
      }
    }
    expect(loadCalls).toHaveLength(2);
  });

  test("Reload explicitly targets the resident server for the selected model", async () => {
    await useModelControlStore.getState().reloadSelectedModel("session-a");

    expect(reloadCalls).toHaveLength(1);
    expect(reloadCalls[0]?.[0]).toBe("model-a.gguf");
    expect(reloadCalls[0]?.[3]).toBe("primary");
    expect(loadCalls).toHaveLength(0);
  });

  test("MCC Reload does not bind a model to the active chat", async () => {
    await useModelControlStore.getState().reloadSelectedModel(null);

    expect(reloadCalls).toHaveLength(1);
    expect(reloadCalls[0]?.[3]).toBe("primary");
    expect(reloadCalls[0]?.[4]).toBeNull();
  });

  test("MCC load and secondary-server reload forward distinct operation identities", async () => {
    const store = useModelControlStore.getState();
    const profile = actualModelControl.defaultModelProfile();
    await store.loadSelectedModel(null, profile, "load-operation");
    expect(loadCalls[0]?.[3]).toBe("load-operation");
    useModelControlStore.setState({
      selectedModelId: "model-a.gguf",
      state: { ...controlState as object, localServers: [{
        serverId: "local-7", modelId: "model-a.gguf", loaded: true,
      }] } as never,
    });
    await store.reloadSelectedModel(null, "afterCompletion", profile, "reload-operation");
    expect(reloadCalls[0]?.[3]).toBe("local-7");
    expect(reloadCalls[0]?.[5]).toBe("reload-operation");
  });
});
