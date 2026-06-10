import { beforeEach, describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { useFrontierStore } from "../src/stores/frontierStore";
import { useMessagingStore } from "../src/stores/messagingStore";
import { useSubscriptionStore } from "../src/stores/subscriptionStore";
import { __resetTtsCacheForTests, refreshTtsState } from "../src/hooks/useTts";

const root = resolve(import.meta.dir, "..");
const mccSourcePath = resolve(root, "src/components/ModelControlCenter.tsx");

function jsonResponse(body: unknown) {
  return new Response(JSON.stringify(body), { status: 200, headers: { "content-type": "application/json" } });
}

function frontierState(label = "OpenAI") {
  return {
    chunk: "T-18",
    dataRoot: "test",
    oauthConfigSource: "test",
    timestamp: new Date().toISOString(),
    providers: [
      {
        id: "openai",
        label,
        description: "OpenAI",
        kind: "api-key",
        enabled: true,
        connected: false,
        models: [],
        modelCount: 0,
      },
    ],
  } as const;
}

function messagingState(label = "WhatsApp") {
  return {
    chunk: "T-30",
    dataRoot: "test",
    configPath: "test",
    whatsappAuthPath: "test",
    sidecar: {
      managed: true,
      runtime: "node",
      localChannel: "127.0.0.1:0",
      boundToLocalhost: true,
      lifecycleTiedToApp: true,
      rustOrchestrator: true,
      started: false,
      managedSpawnCount: 0,
    },
    bridges: [
      {
        id: "whatsapp",
        label,
        connected: false,
        status: "idle",
        account: "",
        allowlist: [],
        allowlistDefaultOnly: true,
        allowlistExpansionAllowed: false,
        allowlistExpansionWarning: "",
        requiresToken: false,
        tokenReturnedToRenderer: false,
        unofficialDisclaimerShown: true,
        dedicatedNumberRecommended: true,
        sessionExpiryFlowReady: true,
        managedSidecar: true,
        sidecarBoundToLocalhost: true,
        sidecarLifecycle: "app",
        secondaryStateSignal: "idle",
      },
    ],
    proactiveNotifications: [],
    taskCount: 0,
    timestamp: new Date().toISOString(),
  } as const;
}

function subscriptionStatus(connected = false) {
  return {
    chunk: "T-19",
    dataRoot: "test",
    connected,
    pendingAuth: false,
    needsReauth: false,
    persistenceDegraded: false,
    accessTokenCached: connected,
    configSource: "test",
    modelCount: 0,
    timestamp: new Date().toISOString(),
  } as const;
}

function ttsState(label = "Kokoro") {
  return {
    chunk: "T-29",
    dataRoot: "test",
    settingsPath: "test",
    voiceRoot: "test",
    ffmpegAvailable: true,
    hardwareRecommendation: "Kokoro recommended",
    recommendedEngine: "kokoro",
    inferenceSlotsSaturated: false,
    settings: {
      chatTtsEnabled: false,
      systemVoiceEnabled: false,
      selectedEngine: "kokoro",
      selectedVoice: "default",
      speed: 1,
      voiceProfileSaved: false,
      outputStreamOpenedBeforeGeneration: false,
      ttsRoute: "cpu",
      updatedAt: new Date().toISOString(),
    },
    providers: [
      {
        id: "kokoro",
        label,
        kind: "local",
        connected: true,
        enabled: true,
        selected: true,
        status: "ready",
        voices: ["default"],
        allowsClone: false,
        requiresApiKey: false,
        recommendation: "CPU-safe",
        managedSidecar: true,
        sidecarLifecycle: "backend-managed-sidecar",
        secretsReturnedToRenderer: false,
      },
    ],
    managedSpawnCount: 0,
    timestamp: new Date().toISOString(),
  } as const;
}

beforeEach(() => {
  useFrontierStore.setState({ state: null, providers: [], hydrated: false, lastRefreshAt: 0, isLoading: false, isRefreshing: false, statusMessage: null, error: null });
  useMessagingStore.setState({ state: null, bridges: [], hydrated: false, lastRefreshAt: 0, isLoading: false, isRefreshing: false, lastMessage: null, lastSend: null, lastTask: null, statusMessage: null, error: null });
  useSubscriptionStore.setState({
    status: null,
    models: [],
    statusHydrated: false,
    modelsHydrated: false,
    statusLastRefreshAt: 0,
    modelsLastRefreshAt: 0,
    isStatusLoading: false,
    isModelsLoading: false,
    isStatusRefreshing: false,
    isModelsRefreshing: false,
    statusMessage: null,
    error: null,
  });
  __resetTtsCacheForTests();
  delete (globalThis as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__;
});

describe("MCC refresh caching", () => {
  test("Frontier refresh returns fresh cached providers without another backend call and still dedupes force refreshes", async () => {
    let calls = 0;
    globalThis.fetch = async () => {
      calls += 1;
      return jsonResponse(frontierState(`OpenAI ${calls}`));
    };

    await useFrontierStore.getState().refresh();
    await useFrontierStore.getState().refresh();

    expect(calls).toBe(1);
    expect(useFrontierStore.getState().providers[0]?.label).toBe("OpenAI 1");

    const [forcedA, forcedB] = await Promise.all([
      useFrontierStore.getState().refresh({ force: true }),
      useFrontierStore.getState().refresh({ force: true }),
    ]);

    expect(calls).toBe(2);
    expect(forcedA).toBe(forcedB);
  });

  test("Messaging refresh returns fresh cached bridges without another backend call", async () => {
    let calls = 0;
    globalThis.fetch = async () => {
      calls += 1;
      return jsonResponse(messagingState(`WhatsApp ${calls}`));
    };

    await useMessagingStore.getState().refresh();
    await useMessagingStore.getState().refresh();

    expect(calls).toBe(1);
    expect(useMessagingStore.getState().bridges[0]?.label).toBe("WhatsApp 1");
  });

  test("TTS refresh returns fresh cached state without rechecking managed environment", async () => {
    let calls = 0;
    globalThis.fetch = async () => {
      calls += 1;
      return jsonResponse(ttsState(`Kokoro ${calls}`));
    };

    const first = await refreshTtsState();
    const second = await refreshTtsState();

    expect(calls).toBe(1);
    expect(second).toBe(first);
    expect(second.providers[0]?.label).toBe("Kokoro 1");
  });

  test("Subscription status and models use stale-time and in-flight dedupe", async () => {
    const calls: Record<string, number> = {};
    globalThis.fetch = async (input) => {
      const path = String(input);
      calls[path] = (calls[path] ?? 0) + 1;
      if (path.includes("subscription-models")) return jsonResponse([]);
      return jsonResponse(subscriptionStatus(true));
    };

    await useSubscriptionStore.getState().refresh();
    await useSubscriptionStore.getState().refresh();
    await Promise.all([
      useSubscriptionStore.getState().refreshModels({ force: true }),
      useSubscriptionStore.getState().refreshModels({ force: true }),
    ]);

    expect(calls["/__codedweller/subscription-status"]).toBe(1);
    expect(calls["/__codedweller/subscription-models"]).toBe(1);
  });

  test("provider feature flag UI is removed from Frontier cards", () => {
    const source = readFileSync(mccSourcePath, "utf8");
    expect(source).not.toContain("data-frontier-feature-toggle");
    expect(source).not.toContain("Feature flag");
    expect(source).not.toContain("setEnabled = useFrontierStore");
  });
});
