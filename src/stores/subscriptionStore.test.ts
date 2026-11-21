import { afterEach, beforeEach, expect, test, vi } from "vitest";
import type { SubscriptionStatus } from "../ipc/subscription";
import { REASONING_CAPABILITY_SCHEMA_VERSION } from "../lib/reasoningEfforts";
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

test("manual subscription refresh bypasses the stale window and replaces only that provider's catalog", async () => {
  const { useSubscriptionStore: store } = await import("./subscriptionStore");
  const terra = [{ id: "gpt-6.1-terra", label: "GPT-6.1 Terra", context_window: 272000 }];
  mocks.models.mockResolvedValue(terra);

  await store.getState().refreshModels({ force: true, providerId: "chatgpt" });
  expect(mocks.models).toHaveBeenCalledWith("chatgpt", true);
  expect(store.getState().modelsByProvider.chatgpt).toEqual(terra);
  expect(store.getState().modelsHydratedByProvider.chatgpt).toBe(true);
  expect(JSON.stringify(storage.get("cd_subscription_models"))).toContain("gpt-6.1-terra");

  // A second explicit click must fetch again, even inside the normal 30-second TTL.
  const updated = [{ id: "gpt-6.1-sol", label: "GPT-6.1 Sol", context_window: 272000 }];
  mocks.models.mockResolvedValue(updated);
  await store.getState().refreshModels({ force: true, providerId: "chatgpt" });
  expect(mocks.models).toHaveBeenCalledTimes(2);
  expect(store.getState().modelsByProvider.chatgpt).toEqual(updated);

  await store.getState().refreshModels({ providerId: "chatgpt" });
  expect(mocks.models).toHaveBeenCalledTimes(2);
  // A different connected subscription refresh uses its own identity.
  mocks.models.mockResolvedValue([{ id: "claude-model", label: "Claude", context_window: 200000 }]);
  await store.getState().refreshModels({ force: true, providerId: "claude-subscription" });
  expect(mocks.models).toHaveBeenLastCalledWith("claude-subscription", true);
  expect(store.getState().modelsByProvider.chatgpt).toEqual(updated);
});

test("a forced refresh arriving during a background request runs a separate forced fetch", async () => {
  const { useSubscriptionStore: store } = await import("./subscriptionStore");
  let finishBackground!: (rows: typeof models) => void;
  mocks.models.mockImplementationOnce(() =>
    new Promise<typeof models>((resolve) => { finishBackground = resolve; }));
  const background = store.getState().refreshModels({ providerId: "chatgpt" });
  expect(mocks.models).toHaveBeenCalledWith("chatgpt", false);

  const terra = [{ id: "gpt-6.1-terra", label: "Terra", context_window: 272000 }];
  mocks.models.mockResolvedValueOnce(terra);
  const forced = store.getState().refreshModels({ providerId: "chatgpt", force: true });
  const secondClick = store.getState().refreshModels({ providerId: "chatgpt", force: true });
  expect(mocks.models).toHaveBeenCalledTimes(1);
  finishBackground(models);
  await background;
  await Promise.all([forced, secondClick]);
  expect(mocks.models).toHaveBeenCalledTimes(2);
  expect(mocks.models).toHaveBeenLastCalledWith("chatgpt", true);
  expect(store.getState().modelsByProvider.chatgpt).toEqual(terra);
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
  await Promise.allSettled([store.getState().refresh(), store.getState().refreshModels()]);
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

test("pending ChatGPT device authorization retains the code and never refreshes the old credential", async () => {
  const pendingChatGPT: SubscriptionStatus = {
    ...status(false),
    pendingAuth: true,
    needsReauth: false,
    pending: {
      userCode: "ABCD-EFGH",
      verificationUri: "https://auth.openai.com/codex/device",
      verificationUriComplete: "https://auth.openai.com/codex/device?user_code=ABCD-EFGH",
      expiresAt: new Date(Date.now() + 60_000).toISOString(),
    },
  };
  mocks.start.mockResolvedValue(pendingChatGPT);
  const { useSubscriptionStore: store } = await import("./subscriptionStore");
  const result = await store.getState().startDeviceFlow("chatgpt");
  expect(result.pending?.userCode).toBe("ABCD-EFGH");
  expect(store.getState().status?.pending?.userCode).toBe("ABCD-EFGH");
  expect(mocks.models).not.toHaveBeenCalled();
  expect(store.getState().statusMessage).toBe("Device flow pending");
});

test("ChatGPT catalogs refresh only after the pending device code completes", async () => {
  vi.stubGlobal("__TAURI_INTERNALS__", {});
  let onEvent!: (event: Record<string, unknown>) => void;
  mocks.listen.mockImplementation(async (handler) => {
    onEvent = handler;
    return vi.fn();
  });
  const { useSubscriptionStore: store, ensureSubscriptionStatusSubscription } = await import("./subscriptionStore");
  const stop = await ensureSubscriptionStatusSubscription();
  store.getState().applyStatus({
    ...status(false), pendingAuth: true, needsReauth: false,
    pending: { userCode: "ABCD-EFGH", verificationUri: "https://example.test/auth",
      verificationUriComplete: "https://example.test/auth?code=ABCD-EFGH", expiresAt: "future" },
  });
  expect(mocks.models).not.toHaveBeenCalled();
  mocks.models.mockResolvedValue(models);
  onEvent({ type: "subscriptionStatusChanged", ...status(true) });
  await vi.waitFor(() => expect(mocks.models).toHaveBeenCalledTimes(1));
  expect(store.getState().status?.pendingAuth).toBe(false);
  onEvent({ type: "subscriptionStatusChanged", ...status(true) });
  expect(mocks.models).toHaveBeenCalledTimes(1);
  stop();
});

test("capability cache: a current envelope keeps fresh cacheVersions and strips stale or versionless ones", async () => {
  const fresh = { discovery: "exact", efforts: ["low"], cacheVersion: REASONING_CAPABILITY_SCHEMA_VERSION };
  const stale = { discovery: "exact", efforts: ["max"], cacheVersion: 0 };
  const versionless = { discovery: "gateway_vocab" };
  storage.set(
    "cd_subscription_models",
    JSON.stringify({
      capabilityCacheVersion: REASONING_CAPABILITY_SCHEMA_VERSION,
      providers: {
        chatgpt: [
          { id: "fresh-model", label: "Fresh", context_window: 1, supported_reasoning_efforts: ["low"], reasoningCapability: fresh },
          { id: "stale-model", label: "Stale", context_window: 1, supported_reasoning_efforts: ["max"], reasoningCapability: stale },
          { id: "versionless-model", label: "Versionless", context_window: 1, reasoningCapability: versionless },
          { id: "legacy-model", label: "Legacy", context_window: 1, supported_reasoning_efforts: ["high"] },
        ],
      },
    }),
  );
  const { useSubscriptionStore: store } = await import("./subscriptionStore");
  const rows = store.getState().modelsByProvider.chatgpt;
  // Rows survive: the remembered catalog list is still the honest list.
  expect(rows.map((row) => row.id)).toEqual(["fresh-model", "stale-model", "versionless-model", "legacy-model"]);
  // Only a capability whose own cacheVersion matches §2 is shown as current.
  expect(rows[0].reasoningCapability).toEqual(fresh);
  expect(rows[1].reasoningCapability).toBeUndefined();
  expect(rows[1].supported_reasoning_efforts).toBeUndefined();
  expect(rows[2].reasoningCapability).toBeUndefined();
  // Legacy rows written under the current schema keep their array metadata.
  expect(rows[3].supported_reasoning_efforts).toEqual(["high"]);
});

test("capability cache: an envelope written under another schema version strips every reasoning field", async () => {
  storage.set(
    "cd_subscription_models",
    JSON.stringify({
      capabilityCacheVersion: REASONING_CAPABILITY_SCHEMA_VERSION + 1,
      providers: {
        chatgpt: [
          {
            id: "row",
            label: "Row",
            context_window: 1,
            supported_reasoning_efforts: ["low"],
            default_reasoning_effort: "low",
            reasoningCapability: {
              discovery: "exact",
              efforts: ["low"],
              cacheVersion: REASONING_CAPABILITY_SCHEMA_VERSION + 1,
            },
          },
        ],
      },
    }),
  );
  const { useSubscriptionStore: store } = await import("./subscriptionStore");
  const rows = store.getState().modelsByProvider.chatgpt;
  // The row stays listed; nothing reasoning-shaped inside may be shown as
  // current when the cache was written under a different capability schema.
  expect(rows.map((row) => row.id)).toEqual(["row"]);
  expect(rows[0].reasoningCapability).toBeUndefined();
  expect(rows[0].supported_reasoning_efforts).toBeUndefined();
  expect(rows[0].default_reasoning_effort).toBeUndefined();
});

test("capability cache: legacy v1 Cline Pass no-control results cannot hide newly discovered efforts", async () => {
  storage.set(
    "cd_subscription_models",
    JSON.stringify({
      capabilityCacheVersion: 1,
      providers: {
        "cline-pass": [{
          id: "cline-pass/mimo-v2.6-flash",
          label: "MiMo V2.6 Flash",
          context_window: 1000000,
          supported_reasoning_efforts: [],
          reasoningCapability: { discovery: "no_control", cacheVersion: 1 },
        }],
      },
    }),
  );
  const { useSubscriptionStore: store } = await import("./subscriptionStore");
  const [model] = store.getState().modelsByProvider["cline-pass"];
  expect(model.id).toBe("cline-pass/mimo-v2.6-flash");
  expect(model.reasoningCapability).toBeUndefined();
  expect(model.supported_reasoning_efforts).toBeUndefined();
  expect(store.getState().modelsHydratedByProvider["cline-pass"]).not.toBe(true);
});

test("a failed models refresh surfaces the discovery failure so a retry sees it", async () => {
  mocks.models.mockRejectedValue(new Error("catalog offline"));
  const { useSubscriptionStore: store } = await import("./subscriptionStore");
  await expect(store.getState().refreshModels({ force: true })).rejects.toThrow("catalog offline");
  // The remembered rows stay visible, without pretending discovery succeeded.
  expect(store.getState().models).toEqual(models);
  // ...but the failure is NOT swallowed: the store reports it, so the
  // composer's retry path can display the discovery failure.
  expect(store.getState().error).toContain("catalog offline");
  // A retry actually refetches (the failure never became a cache hit) and a
  // success clears the surfaced error.
  mocks.models.mockResolvedValue(models);
  const retried = await store.getState().refreshModels({ force: true });
  expect(retried).toEqual(models);
  expect(mocks.models).toHaveBeenCalledTimes(2);
  expect(store.getState().error).toBeNull();
});
