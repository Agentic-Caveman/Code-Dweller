import { afterEach, describe, expect, test } from "bun:test";
import {
  createChatHistoryStore,
  resetChatHistoryRegistryForTests,
  type ChatTimelineMessage,
  type SmartPasteAttachment,
} from "../src/stores/chatHistoryStore";
import { useInferenceStreamStore } from "../src/stores/inferenceStreamStore";

const existingUser: ChatTimelineMessage = {
  id: "existing-user",
  role: "user",
  content: "Earlier context",
  status: "ready",
  createdAt: 0,
};

function painting(): SmartPasteAttachment {
  return {
    id: "painting-1",
    filename: "annotation.png",
    text: "Annotated screenshot",
    characterCount: 20,
    mode: "context",
    createdAt: 0,
    kind: "painting",
    imageBase64: "AAAA",
    imageMeta: {
      width: 640,
      height: 480,
      mimeType: "image/png",
      byteLength: 4,
      source: "painting",
    },
    hasUsefulAnchors: true,
  };
}

let restoreTestRuntime = () => {};

function installTestRuntime(options: { supportsVision: boolean; modelId: string }) {
  const runtime = globalThis as typeof globalThis & {
    window?: unknown;
    __TAURI_INTERNALS__?: unknown;
  };
  const hadWindow = Object.prototype.hasOwnProperty.call(runtime, "window");
  const previousWindow = runtime.window;
  const hadInternals = Object.prototype.hasOwnProperty.call(runtime, "__TAURI_INTERNALS__");
  const previousInternals = runtime.__TAURI_INTERNALS__;
  let saveCount = 0;

  runtime.window = runtime;
  runtime.__TAURI_INTERNALS__ = {
    invoke: async (command: string, args?: Record<string, unknown>) => {
      switch (command) {
        case "secret_detect_text":
          return { hadSecrets: false, count: 0, kinds: [] };
        case "inference_get_status":
          return {
            modelId: options.modelId,
            loaded: true,
            route: "local",
            contextUsed: 0,
            contextMax: 8192,
            cumulativeInferredTokens: 0,
            frontierCostUsd: 0,
            supportsVision: options.supportsVision,
          };
        case "session_image_asset_save":
          saveCount += 1;
          return {
            assetId: `asset-${saveCount}`,
            sessionId: args?.sessionId,
            sha256: "a".repeat(64),
            byteLength: 4,
            mimeType: args?.mimeType,
            width: 640,
            height: 480,
          };
        case "boot_get_context":
          return {
            content: "System prompt",
            path: "",
            bootPath: "",
            cavemanPath: "",
            dataRoot: "",
            exists: true,
            source: "caveman",
            firstRunBefore: false,
            firstRunAfter: false,
            agentName: "Codex",
            userName: "User",
            seededBoot: false,
            seededCaveman: false,
            seededAgenticCaveman: false,
            seededCodeDweller: false,
            repairedCavemanPaths: false,
            timestamp: "2026-08-04T00:00:00Z",
          };
        case "inference_model_change_preflight":
          return {
            modelId: options.modelId,
            contextMax: 8192,
            projectedPayloadTokens: 1,
            willCompact: false,
          };
        case "save_session": {
          const session = args?.session as Record<string, unknown>;
          return {
            ...session,
            createdAt: "2026-08-04T00:00:00Z",
            updatedAt: "2026-08-04T00:00:00Z",
            revision: 1,
          };
        }
        default:
          throw new Error(`unexpected Tauri command: ${command}`);
      }
    },
  };

  restoreTestRuntime = () => {
    if (hadWindow) runtime.window = previousWindow;
    else delete runtime.window;
    if (hadInternals) runtime.__TAURI_INTERNALS__ = previousInternals;
    else delete runtime.__TAURI_INTERNALS__;
  };
  return { getSaveCount: () => saveCount };
}

function testStore(options: { supportsVision: boolean; sessionModel?: { modelId: string } }) {
  const store = createChatHistoryStore();
  store.setState({
    sessionId: "session-1",
    workspaceSelection: "just_chatting",
    sessionRevision: 0,
    interactionMode: "caveman",
    sessionTitle: "Existing session",
    messages: [existingUser],
    sessionModel: options.sessionModel
      ? { ...options.sessionModel, route: "local", contextMax: 8192 }
      : null,
  });
  return store;
}

const originalStartStream = useInferenceStreamStore.getState().startStream;

afterEach(() => {
  restoreTestRuntime();
  restoreTestRuntime = () => {};
  useInferenceStreamStore.setState({ startStream: originalStartStream });
  resetChatHistoryRegistryForTests();
});

function finishNextStream() {
  useInferenceStreamStore.setState({
    startStream: (async (_messages, _params, requestId = "test-request") => ({
      requestId,
      subscribedAt: 0,
      commandStartedAt: 0,
      firstTokenAt: null,
      doneAt: 0,
      errorAt: null,
      tokenCount: 0,
      content: "done",
      reasoningContent: "",
      toolCallContent: "",
      done: { finishReason: "stop" },
      errors: [],
      error: null,
      subscribedBeforeCommand: true,
    })) as typeof originalStartStream,
  });
}

function savedUserAttachment(store: ReturnType<typeof testStore>) {
  const user = store.getState().messages.at(-2);
  return user?.attachments?.[0];
}

describe("deferred image evidence sends", () => {
  test("a cancelled vision warning does not write an unreferenced image asset", async () => {
    const runtime = installTestRuntime({ supportsVision: false, modelId: "model-current" });
    const store = testStore({ supportsVision: false });

    const paused = await store.getState().sendMessage("Inspect this", { attachments: [painting()] });

    expect(paused.kind).toBe("visionWarning");
    expect(runtime.getSaveCount()).toBe(0);
    store.getState().cancelVisionWarning();
    expect(store.getState().visionWarning).toBeNull();
    expect(runtime.getSaveCount()).toBe(0);
  });

  test("continuing a vision warning writes one reference and never re-saves its image", async () => {
    const runtime = installTestRuntime({ supportsVision: false, modelId: "model-current" });
    const store = testStore({ supportsVision: false });
    finishNextStream();

    expect((await store.getState().sendMessage("Inspect this", { attachments: [painting()] })).kind)
      .toBe("visionWarning");
    expect(runtime.getSaveCount()).toBe(0);

    expect((await store.getState().confirmVisionWarningSend())?.kind).toBe("streamed");
    expect(runtime.getSaveCount()).toBe(1);
    expect(savedUserAttachment(store)?.imageAsset).toMatchObject({ assetId: "asset-1" });
  });

  test("a cancelled model-change prompt does not write an unreferenced image asset", async () => {
    const runtime = installTestRuntime({ supportsVision: true, modelId: "model-current" });
    const store = testStore({ supportsVision: true, sessionModel: { modelId: "model-recorded" } });

    const paused = await store.getState().sendMessage("Inspect this", { attachments: [painting()] });

    expect(paused.kind).toBe("modelChange");
    expect(runtime.getSaveCount()).toBe(0);
    store.getState().dismissModelChange();
    expect(store.getState().pendingModelChange).toBeNull();
    expect(runtime.getSaveCount()).toBe(0);
  });

  test("continuing a model-change prompt writes one reference and never re-saves its image", async () => {
    const runtime = installTestRuntime({ supportsVision: true, modelId: "model-current" });
    const store = testStore({ supportsVision: true, sessionModel: { modelId: "model-recorded" } });
    finishNextStream();

    expect((await store.getState().sendMessage("Inspect this", { attachments: [painting()] })).kind)
      .toBe("modelChange");
    expect(runtime.getSaveCount()).toBe(0);

    expect((await store.getState().acknowledgeModelChange())?.kind).toBe("streamed");
    expect(runtime.getSaveCount()).toBe(1);
    expect(savedUserAttachment(store)?.imageAsset).toMatchObject({ assetId: "asset-1" });
  });
});
