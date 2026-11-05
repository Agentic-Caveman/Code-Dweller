import { afterEach, beforeEach, expect, test, vi } from "vitest";
import type { SubscriptionStatus } from "../ipc/subscription";
import { buildCanonicalCatalog } from "../models/modelCatalog";
import { subscriptionCatalogSources } from "../models/subscriptionCatalogSources";

const mocks = vi.hoisted(() => ({
  status: vi.fn(), models: vi.fn(), disconnect: vi.fn(), start: vi.fn(), listen: vi.fn(),
}));
vi.mock("../ipc/subscription", () => ({
  getSubscriptionStatus: mocks.status,
  listSubscriptionModels: mocks.models,
  disconnectSubscription: mocks.disconnect,
  startSubscriptionDeviceFlow: mocks.start,
  cancelSubscriptionDeviceFlow: vi.fn(),
  completeSubscriptionManualCode: vi.fn(),
}));
vi.mock("../ipc/executionStream", () => ({ listenExecutionEvents: mocks.listen }));

const models = [{ id: "gpt-5.6-luna", label: "Luna", context_window: 128000 }];
const status = (connected: boolean, providerId = "chatgpt"): SubscriptionStatus => ({
  chunk: "T-19", dataRoot: "", providerId, providerLabel: providerId,
  connected, pendingAuth: false, needsReauth: !connected, persistenceDegraded: false,
  accessTokenCached: connected, configSource: "test", modelCount: 1, timestamp: new Date().toISOString(),
});
const storage = new Map<string, string>();

function availability(state: Parameters<typeof subscriptionCatalogSources>[0]) {
  return buildCanonicalCatalog({
    localModels: [], localServers: [], frontierProviders: [], favorites: new Set(),
    subscriptionProviders: subscriptionCatalogSources(state),
  }).models.find((model) => model.modelId === models[0].id)?.availability;
}

beforeEach(() => {
  vi.resetModules();
  vi.clearAllMocks();
  storage.clear();
  storage.set("cd_subscription_models", JSON.stringify({ chatgpt: models }));
  storage.set("cd_subscription_connections", JSON.stringify({ chatgpt: true }));
  vi.stubGlobal("localStorage", {
    getItem: (key: string) => storage.get(key) ?? null,
    setItem: (key: string, value: string) => storage.set(key, value),
  });
});
afterEach(() => { vi.unstubAllGlobals(); });

test("remembered Luna remains selectable throughout a two-minute refresh", async () => {
  vi.useFakeTimers();
  try {
    mocks.status.mockImplementation(() => new Promise((resolve) => setTimeout(() => resolve(status(true)), 120000)));
    mocks.models.mockImplementation(() => new Promise((resolve) => setTimeout(() => resolve(models), 120000)));
    const { useSubscriptionStore: store } = await import("./subscriptionStore");
    expect(availability(store.getState())).toBe("available");
    const pending = Promise.all([store.getState().refresh(), store.getState().refreshModels()]);
    await vi.advanceTimersByTimeAsync(119000);
    expect(store.getState().statusHydrated).toBe(false);
    expect(store.getState().isModelsLoading).toBe(false);
    expect(store.getState().isModelsRefreshing).toBe(true);
    expect(availability(store.getState())).toBe("available");
    await vi.advanceTimersByTimeAsync(1000);
    await pending;
    expect(availability(store.getState())).toBe("available");
  } finally { vi.useRealTimers(); }
});

test("live disconnect overrides the remembered flag and survives restart", async () => {
  const { useSubscriptionStore: store } = await import("./subscriptionStore");
  mocks.status.mockResolvedValue(status(false));
  await store.getState().refresh();
  expect(availability(store.getState())).toBe("disconnected");
  vi.resetModules();
  const reloaded = (await import("./subscriptionStore")).useSubscriptionStore;
  expect(availability(reloaded.getState())).toBe("disconnected");
});

test("a failed background refresh preserves the last usable catalog and connection", async () => {
  mocks.status.mockRejectedValue(new Error("temporarily offline"));
  mocks.models.mockRejectedValue(new Error("temporarily offline"));
  const { useSubscriptionStore: store } = await import("./subscriptionStore");
  await Promise.all([store.getState().refresh(), store.getState().refreshModels()]);
  expect(availability(store.getState())).toBe("available");
  expect(store.getState().models).toEqual(models);
});

test("backend status events immediately enable the model and supersede an older response", async () => {
  storage.set("cd_subscription_connections", JSON.stringify({ chatgpt: false }));
  vi.stubGlobal("__TAURI_INTERNALS__", {});
  let onEvent!: (event: Record<string, unknown>) => void;
  const unlisten = vi.fn();
  mocks.listen.mockImplementation(async (handler) => { onEvent = handler; return unlisten; });
  let finish!: (value: SubscriptionStatus) => void;
  mocks.status.mockImplementation(() => new Promise<SubscriptionStatus>((resolve) => { finish = resolve; }));
  const { useSubscriptionStore: store, ensureSubscriptionStatusSubscription } = await import("./subscriptionStore");
  const stop = await ensureSubscriptionStatusSubscription();
  await ensureSubscriptionStatusSubscription();
  expect(mocks.listen).toHaveBeenCalledTimes(1);
  const pending = store.getState().refresh();
  expect(availability(store.getState())).toBe("disconnected");
  onEvent({ type: "subscriptionStatusChanged", ...status(true) });
  expect(availability(store.getState())).toBe("available");
  finish(status(false));
  await pending;
  expect(availability(store.getState())).toBe("available");
  onEvent({ type: "subscriptionStatusChanged", ...status(false) });
  expect(availability(store.getState())).toBe("disconnected");
  stop(); stop();
  expect(unlisten).toHaveBeenCalledTimes(1);
});

test("an older models-only cache stays selectable until a live status answers", async () => {
  storage.delete("cd_subscription_connections");
  const { useSubscriptionStore: store } = await import("./subscriptionStore");
  expect(availability(store.getState())).toBe("available");
  store.getState().applyStatus(status(false));
  expect(availability(store.getState())).toBe("disconnected");
});

test("persists only per-provider connection flags, never pending OAuth details", async () => {
  const { useSubscriptionStore: store } = await import("./subscriptionStore");
  store.getState().applyStatus({
    ...status(true, "claude-subscription"),
    pending: { userCode: "private", verificationUri: "", verificationUriComplete: "", expiresAt: "",
      manualExchange: { tokenEndpoint: "", redirectUri: "", codeVerifier: "secret-verifier" } },
  });
  expect(JSON.parse(storage.get("cd_subscription_connections")!)).toEqual({ chatgpt: true, "claude-subscription": true });
  expect([...storage.values()].join("")).not.toContain("secret-verifier");
  mocks.disconnect.mockResolvedValue(status(false));
  await store.getState().disconnect();
  expect(store.getState().models).toEqual([]);
  expect(JSON.parse(storage.get("cd_subscription_connections")!).chatgpt).toBe(false);
});

test("pending Claude OAuth does not refresh models with the stale credential", async () => {
  vi.useFakeTimers();
  try {
    const pendingClaude: SubscriptionStatus = {
      ...status(false, "claude-subscription"),
      pendingAuth: true,
      needsReauth: false,
      pending: {
        userCode: "Browser OAuth",
        verificationUri: "https://claude.ai/oauth/authorize",
        verificationUriComplete: "https://claude.ai/oauth/authorize?state=test",
        expiresAt: new Date(Date.now() + 60_000).toISOString(),
        manualExchange: {
          tokenEndpoint: "https://platform.claude.com/v1/oauth/token",
          redirectUri: "http://localhost:53692/callback",
          codeVerifier: "verifier",
        },
      },
    };
    mocks.start.mockResolvedValue(pendingClaude);
    const { useSubscriptionStore: store } = await import("./subscriptionStore");
    await store.getState().startDeviceFlow("claude-subscription");
    expect(mocks.models).not.toHaveBeenCalled();
    expect(store.getState().statusesByProvider["claude-subscription"]?.pendingAuth).toBe(true);
  } finally {
    vi.clearAllTimers();
    vi.useRealTimers();
  }
});
