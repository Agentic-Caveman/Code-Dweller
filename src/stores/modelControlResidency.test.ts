import { beforeEach, describe, expect, mock, test } from "bun:test";

const loadCalls: unknown[][] = [];
const reloadCalls: unknown[][] = [];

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

mock.module("../ipc/sidecar", () => ({
  ...actualSidecar,
  loadModel: async (...args: unknown[]) => {
    loadCalls.push(args);
    return residentStatus;
  },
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
  getModelControlState: async () => controlState,
}));

const { useModelControlStore } = await import("./modelControlStore");

describe("local model residency actions", () => {
  beforeEach(() => {
    profileReads.clear();
    loadCalls.length = 0;
    reloadCalls.length = 0;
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
