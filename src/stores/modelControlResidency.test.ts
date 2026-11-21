import { beforeEach, describe, expect, mock, test } from "bun:test";

const loadCalls: unknown[][] = [];
const reloadCalls: unknown[][] = [];

const actualSidecar = await import("../ipc/sidecar");
const actualModelControl = await import("../ipc/modelControl");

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
});
