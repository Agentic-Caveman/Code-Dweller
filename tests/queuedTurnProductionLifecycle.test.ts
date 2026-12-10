import { afterEach, beforeEach, describe, expect, setSystemTime, test } from "bun:test";
import { __resetChatExecutionGateForTests } from "../src/lib/chatExecutionGate";
import type { ChatMessage, InferenceTokenPayload } from "../src/ipc/inference";
import { dispatchAssistantRenderSegmentRoll } from "../src/lib/assistantRenderSegments";
import {
  COURSE_CORRECTION_SYSTEM_BLOCK,
  createChatHistoryStore,
  resetChatHistoryRegistryForTests,
  restoreSessionMessage,
  toModelHistory,
  type ChatTimelineMessage,
  type SmartPasteAttachment,
} from "../src/stores/chatHistoryStore";
import {
  useInferenceStreamStore,
  type InferenceStreamRun,
} from "../src/stores/inferenceStreamStore";
import { useSessionRuntimeStore } from "../src/stores/sessionRuntimeStore";
import { useStreamingMessageStore } from "../src/stores/streamingMessageStore";

type InboxState =
  | { state: "pending" }
  | { state: "queued_to_request"; requestId: string; alreadyInContext?: boolean }
  | { state: "consumed"; requestId: string };

type FakeInboxItem = {
  itemId: string;
  kind: "human" | "agent" | "workflow";
  priority: "normal" | "now" | "agent_interrupt";
  pausedResume?: { correction: boolean };
  reportIds?: string[];
  content: string;
  messageId: string | null;
  createdAtMs: number;
  state: InboxState;
};

type FakeSession = {
  sessionId: string;
  createdAt: string;
  updatedAt: string;
  messages: ChatTimelineMessage[];
  tokenCount: number;
  contextSize: number;
  compactBoundaryMessageCount: number;
  title: string;
  interactionMode: "caveman";
  permissionMode: "ask";
  revision: number;
  modelId: string;
  modelRoute: string;
  modelContextMax: number;
};

type AssetRecord = {
  assetId: string;
  sessionId: string;
  sha256: string;
  byteLength: number;
  mimeType: "image/png" | "image/jpeg" | "image/webp";
  width: number;
  height: number;
  imageBase64: string;
};

type FakeExecutionHold = "user_stopped" | "terminal_provider";

class FakeSessionBackend {
  readonly sessions = new Map<string, FakeSession>();
  readonly inbox = new Map<string, FakeInboxItem[]>();
  readonly assets = new Map<string, AssetRecord>();
  readonly executionHolds = new Map<string, FakeExecutionHold>();
  readonly workerSessions = new Set<string>();
  interruptError: unknown = null;
  readonly commands: string[] = [];
  readonly interrupts: Array<{ sessionId: string; itemId: string }> = [];
  failAssetSave = false;
  /** When set, `inference_get_status` reports no loaded model (noModel gate). */
  noModel = false;
  /** When set, `inference_get_status` reports no vision support (vision gate). */
  supportsVision = true;
  /** Model id reported by `inference_get_status`; used to raise the
   * model-change gate by disagreeing with the session's stored model. */
  statusModelId = "test-local";
  bridgeSessionId: string | null = null;
  publishedReplies: Array<Record<string, any>> = [];
  private itemCounter = 0;
  private assetCounter = 0;

  ensureSession(sessionId: string, messages: ChatTimelineMessage[] = []): FakeSession {
    const existing = this.sessions.get(sessionId);
    if (existing) return existing;
    const session: FakeSession = {
      sessionId,
      createdAt: "2026-09-04T00:00:00Z",
      updatedAt: "2026-09-04T00:00:00Z",
      messages: structuredClone(messages),
      tokenCount: 0,
      contextSize: 8192,
      compactBoundaryMessageCount: 0,
      title: "Queued lifecycle test",
      interactionMode: "caveman",
      permissionMode: "ask",
      revision: 0,
      modelId: "test-local",
      modelRoute: "local",
      modelContextMax: 8192,
    };
    this.sessions.set(sessionId, session);
    this.inbox.set(sessionId, []);
    return session;
  }

  unread(sessionId: string): FakeInboxItem[] {
    // Faithful to the backend contract: explicit interrupts first, then
    // durable insertion order. Wall-clock createdAtMs is never the authority.
    const unread = (this.inbox.get(sessionId) ?? [])
      .map((item, index) => ({ item, index }))
      .filter(({ item }) => item.state.state !== "consumed");
    unread.sort((a, b) => {
      const aNow = a.item.priority === "now" ? 0 : 1;
      const bNow = b.item.priority === "now" ? 0 : 1;
      if (aNow !== bNow) return aNow - bNow;
      return a.index - b.index;
    });
    return unread.map(({ item }) => structuredClone(item));
  }

  consumeForRequest(requestId: string): void {
    for (const items of this.inbox.values()) {
      for (const item of items) {
        if (item.state.state === "queued_to_request" && item.state.requestId === requestId) {
          item.state = { state: "consumed", requestId };
        }
      }
    }
  }

  async invoke(command: string, args: Record<string, any> = {}): Promise<any> {
    this.commands.push(command);
    switch (command) {
      case "session_execution_stop": {
        const sessionId = args.sessionId as string;
        this.ensureSession(sessionId);
        // An explicit Stop must not overwrite a recorded terminal-provider hold.
        if (!this.executionHolds.has(sessionId)) this.executionHolds.set(sessionId, "user_stopped");
        return { sessionId, stopped: true, cancelledRequests: 0, undeliverable: 0 };
      }
      case "session_auto_resume_allowed":
        // Background delivery and queued successors cannot bypass either hold.
        return !this.executionHolds.has(args.sessionId) && !this.workerSessions.has(args.sessionId);
      case "session_execution_resume": {
        const sessionId = args.sessionId as string;
        const hold = this.executionHolds.get(sessionId);
        if (hold === "user_stopped") {
          this.executionHolds.delete(sessionId);
          return { sessionId, resumed: true };
        }
        if (hold === "terminal_provider") {
          // The *inference* gate, not resume preflight, decides whether a fresh
          // Human message can retry a terminally failed model.
          if (args.forUserSend === true) return { sessionId, resumed: false };
          throw new Error("A terminal provider failure cannot be resumed with /resume.");
        }
        return { sessionId, resumed: false };
      }
      case "messaging_validate_ingress":
        if (!this.bridgeSessionId) throw new Error("The bridge tag moved.");
        return { sessionId: this.bridgeSessionId };
      case "messaging_publish_session_reply":
        this.publishedReplies.push(args);
        return;

      case "secret_detect_text":
        return { hadSecrets: false, count: 0, kinds: [] };
      case "inference_get_status":
        return {
          modelId: this.statusModelId,
          loaded: !this.noModel,
          route: "local",
          contextUsed: 0,
          contextMax: 8192,
          cumulativeInferredTokens: 0,
          frontierCostUsd: 0,
          supportsVision: this.supportsVision,
        };
      case "inference_model_change_preflight":
        // A real model-change gate reads this before showing the user a
        // confirmation. Don't let a missing fake IPC silently exercise the
        // fallback path instead of the successful preflight contract.
        return {
          modelId: this.statusModelId,
          contextMax: 8192,
          projectedPayloadTokens: 1,
          willCompact: false,
        };
      case "boot_get_context":
        return {
          // Names the soul it was asked for, so a test can see which mode a
          // request was built under.
          content: `System prompt for queued lifecycle test (${args?.mode ?? "caveman"})`,
          path: "",
          bootPath: "",
          cavemanPath: "",
          dataRoot: "",
          exists: true,
          source: "caveman",
          firstRunBefore: false,
          firstRunAfter: false,
          agentName: "CAVEMAN",
          userName: "User",
          seededBoot: false,
          seededCaveman: false,
          seededAgenticCaveman: false,
          seededCodeDweller: false,
          repairedCavemanPaths: false,
          timestamp: "2026-09-04T00:00:00Z",
        };
      case "save_session": {
        const input = args.session as Record<string, any>;
        const current = this.ensureSession(input.sessionId);
        const saved: FakeSession = {
          ...current,
          ...structuredClone(input),
          createdAt: current.createdAt,
          updatedAt: "2026-09-04T00:00:01Z",
          revision: current.revision + 1,
          permissionMode: "ask",
          modelId: input.modelId ?? current.modelId,
          modelRoute: input.modelRoute ?? current.modelRoute,
          modelContextMax: input.modelContextMax ?? current.modelContextMax,
        };
        this.sessions.set(input.sessionId, saved);
        return structuredClone(saved);
      }
      case "load_session":
        return structuredClone(this.ensureSession(args.sessionId));
      case "list_sessions":
        return [];
      case "segment_anchors_for_session":
        return [];
      case "inference_rebase_token_counter":
      case "inference_restore_session_bindings":
      case "session_redrive_pending_delivery":
        return null;
      case "infer_session_title":
        return { title: "Queued lifecycle test" };
      case "session_queue_human_input": {
        const session = this.ensureSession(args.sessionId);
        const items = this.inbox.get(args.sessionId)!;
        const duplicate = items.find((item) => item.messageId === args.messageId);
        if (duplicate) {
          return {
            itemId: duplicate.itemId,
            messageId: duplicate.messageId,
            revision: session.revision,
            outcome: "duplicate",
          };
        }
        const item: FakeInboxItem = {
          itemId: `inbox-${++this.itemCounter}`,
          kind: "human",
          priority: "normal",
          content: args.content,
          messageId: args.messageId ?? null,
          createdAtMs: this.itemCounter,
          state: { state: "pending" },
        };
        items.push(item);
        if (!session.messages.some((message) => message.id === item.messageId)) {
          session.messages.push({
            id: item.messageId ?? `queued-${this.itemCounter}`,
            role: "user",
            content: args.content,
            attachments: args.attachments ?? undefined,
            status: "ready",
            createdAt: Date.now(),
          });
        }
        session.revision += 1;
        return {
          itemId: item.itemId,
          messageId: item.messageId,
          revision: session.revision,
          outcome: "enqueued",
        };
      }
      case "session_unread_input":
        return this.unread(args.sessionId);
      case "session_claim_human_input_for_request": {
        const item = (this.inbox.get(args.sessionId) ?? []).find(
          (candidate) => candidate.itemId === args.itemId,
        );
        if (!item || item.kind !== "human" || item.state.state !== "pending") return false;
        item.state = {
          state: "queued_to_request",
          requestId: args.requestId,
          alreadyInContext: true,
        };
        return true;
      }
      case "session_release_input_lease_for_request": {
        let released = 0;
        for (const item of this.inbox.get(args.sessionId) ?? []) {
          if (item.state.state === "queued_to_request" && item.state.requestId === args.requestId) {
            item.state = { state: "pending" };
            released += 1;
          }
        }
        return released;
      }
      case "session_interrupt_with_input": {
        if (this.interruptError) throw this.interruptError;
        const item = (this.inbox.get(args.sessionId) ?? []).find(
          (candidate) => candidate.itemId === args.itemId,
        );
        if (!item || item.state.state === "consumed") return false;
        if (this.workerSessions.has(args.sessionId)) {
          if (item.kind === "workflow" || item.reportIds?.length || item.state.state !== "pending") return false;
          item.priority = "agent_interrupt";
          item.pausedResume = { correction: false };
        } else {
          if (item.kind !== "human") return false;
          item.priority = "now";
        }
        if (this.executionHolds.get(args.sessionId) === "user_stopped") this.executionHolds.delete(args.sessionId);
        this.interrupts.push({ sessionId: args.sessionId, itemId: args.itemId });
        return true;
      }
      case "session_image_asset_save": {
        if (this.failAssetSave) throw new Error("forced asset persistence failure");
        const assetId = `asset-${++this.assetCounter}`;
        const record: AssetRecord = {
          assetId,
          sessionId: args.sessionId,
          sha256: "a".repeat(64),
          byteLength: 4,
          mimeType: args.mimeType,
          width: 1,
          height: 1,
          imageBase64: args.imageBase64,
        };
        this.assets.set(assetId, record);
        const { imageBase64: _imageBase64, ...saved } = record;
        return saved;
      }
      case "session_image_asset_read": {
        const asset = this.assets.get(args.assetId);
        if (!asset || asset.sessionId !== args.sessionId) throw new Error("asset not found");
        return structuredClone(asset);
      }
      case "session_image_asset_delete":
        this.assets.delete(args.assetId);
        return null;
      default:
        // Hydration kicks a few best-effort background projections. They are
        // irrelevant to this lifecycle fixture, but returning an empty list is
        // safer than making a detached promise reject after the test exits.
        if (command.includes("plan") || command.includes("artifact")) return [];
        throw new Error(`unexpected Tauri command: ${command}`);
    }
  }
}

type PendingStream = {
  requestId: string;
  messages: ChatMessage[];
  hostMessageId: string | null;
  sessionId: string | null;
  interactionMode?: string;
  onToken?: (payload: InferenceTokenPayload, run: InferenceStreamRun) => void;
  resolve: (run: InferenceStreamRun) => void;
  reject: (error: unknown) => void;
};

const originalStartStream = useInferenceStreamStore.getState().startStream;
let backend: FakeSessionBackend;
let pendingStreams: PendingStream[];
let restoreRuntime = () => {};

function installRuntime(): void {
  const runtime = globalThis as typeof globalThis & {
    window?: unknown;
    __TAURI_INTERNALS__?: unknown;
  };
  const hadWindow = Object.prototype.hasOwnProperty.call(runtime, "window");
  const previousWindow = runtime.window;
  const hadInternals = Object.prototype.hasOwnProperty.call(runtime, "__TAURI_INTERNALS__");
  const previousInternals = runtime.__TAURI_INTERNALS__;
  runtime.window = runtime;
  runtime.__TAURI_INTERNALS__ = {
    invoke: (command: string, args?: Record<string, unknown>) => backend.invoke(command, args),
  };
  restoreRuntime = () => {
    if (hadWindow) runtime.window = previousWindow;
    else delete runtime.window;
    if (hadInternals) runtime.__TAURI_INTERNALS__ = previousInternals;
    else delete runtime.__TAURI_INTERNALS__;
  };
}

function installFakeInference(): void {
  useInferenceStreamStore.setState({
    startStream: ((messages, _params, requestId = "missing-request", options = {}) => {
      const sessionId = options.sessionId ?? null;
      if (sessionId) {
        useSessionRuntimeStore.getState().applyEvent({
          sessionId,
          requestId,
          status: "streaming",
          streamingMessageId: options.hostMessageId ?? null,
        });
      }
      return new Promise<InferenceStreamRun>((resolve, reject) => {
        pendingStreams.push({
          requestId,
          messages: structuredClone(messages),
          hostMessageId: options.hostMessageId ?? null,
          sessionId,
          interactionMode: options.interactionMode,
          onToken: options.onToken,
          resolve,
          reject,
        });
      });
    }) as typeof originalStartStream,
  });
}

function emitStreamToken(
  index: number,
  token: string,
  kind: "content" | "reasoning" = "content",
): void {
  const stream = pendingStreams[index];
  if (!stream) throw new Error(`missing pending stream ${index}`);
  stream.onToken?.(
    { requestId: stream.requestId, token, kind },
    {} as InferenceStreamRun,
  );
}

function failStream(index: number, error = new Error("provider continuation failed")): void {
  const stream = pendingStreams[index];
  if (!stream) throw new Error(`missing pending stream ${index}`);
  stream.reject(error);
}

function finishStream(index: number, content: string, finishReason: "stop" | "abort" = "stop"): void {
  const stream = pendingStreams[index];
  if (!stream) throw new Error(`missing pending stream ${index}`);
  backend.consumeForRequest(stream.requestId);
  if (stream.sessionId) {
    useSessionRuntimeStore.getState().applyEvent({
      sessionId: stream.sessionId,
      requestId: stream.requestId,
      status: "idle",
    });
  }
  stream.resolve({
    requestId: stream.requestId,
    sessionId: stream.sessionId,
    status: finishReason === "abort" ? "cancelled" : "done",
    subscribedAt: 0,
    commandStartedAt: 0,
    firstTokenAt: null,
    doneAt: 1,
    errorAt: null,
    tokenCount: 0,
    content,
    reasoningContent: "",
    toolCallContent: "",
    done: { finishReason },
    errors: [],
    error: null,
    subscribedBeforeCommand: true,
  } as InferenceStreamRun);
}

async function waitFor(predicate: () => boolean, label: string, timeoutMs = 2000): Promise<void> {
  const started = performance.now();
  while (!predicate()) {
    if (performance.now() - started > timeoutMs) throw new Error(`timed out waiting for ${label}`);
    await new Promise((resolve) => setTimeout(resolve, 2));
  }
}

function makeStore(sessionId: string) {
  const store = createChatHistoryStore();
  backend.ensureSession(sessionId);
  store.setState({
    sessionId,
    workspaceSelection: "just_chatting",
    sessionRevision: 0,
    interactionMode: "caveman",
    sessionTitle: "Queued lifecycle test",
    messages: [],
    sessionModel: null,
  });
  return store;
}

function imageAttachment(): SmartPasteAttachment {
  return {
    id: "queued-image",
    kind: "painting",
    filename: "queued.png",
    text: "queued screenshot",
    characterCount: 17,
    mode: "context",
    createdAt: 0,
    imageBase64: "AAAA",
    imageMeta: {
      width: 1,
      height: 1,
      mimeType: "image/png",
      byteLength: 4,
      source: "painting",
    },
    hasUsefulAnchors: true,
  };
}

function payloadText(messages: ChatMessage[]): string {
  return JSON.stringify(messages);
}

function payloadHasImage(messages: ChatMessage[]): boolean {
  return messages.some((message) =>
    Array.isArray(message.content)
      && message.content.some((part) => part.type === "image_url"),
  );
}

beforeEach(() => {
  backend = new FakeSessionBackend();
  pendingStreams = [];
  installRuntime();
  installFakeInference();
  useSessionRuntimeStore.getState().resetAll();
  __resetChatExecutionGateForTests();
});

afterEach(() => {
  useInferenceStreamStore.setState({ startStream: originalStartStream });
  useSessionRuntimeStore.getState().resetAll();
  useStreamingMessageStore.getState().clearStream();
  resetChatHistoryRegistryForTests();
  __resetChatExecutionGateForTests();
  restoreRuntime();
  restoreRuntime = () => {};
});

describe("fake backend execution holds", () => {
  test("a manual Stop blocks queued wake until explicitly resumed", async () => {
    const sessionId = "stopped-session";
    backend.ensureSession(sessionId);
    expect(await backend.invoke("session_auto_resume_allowed", { sessionId })).toBe(true);
    expect(await backend.invoke("session_execution_resume", { sessionId, forUserSend: true }))
      .toEqual({ sessionId, resumed: false });

    expect(await backend.invoke("session_execution_stop", { sessionId }))
      .toMatchObject({ sessionId, stopped: true, undeliverable: 0 });
    expect(await backend.invoke("session_auto_resume_allowed", { sessionId })).toBe(false);
    expect(await backend.invoke("session_execution_resume", { sessionId, forUserSend: true }))
      .toEqual({ sessionId, resumed: true });
    expect(await backend.invoke("session_auto_resume_allowed", { sessionId })).toBe(true);
  });

  test("a terminal provider hold survives Stop and fresh-send preflight", async () => {
    const sessionId = "terminal-session";
    backend.ensureSession(sessionId);
    backend.executionHolds.set(sessionId, "terminal_provider");
    await backend.invoke("session_execution_stop", { sessionId });
    expect(backend.executionHolds.get(sessionId)).toBe("terminal_provider");
    expect(await backend.invoke("session_execution_resume", { sessionId, forUserSend: true }))
      .toEqual({ sessionId, resumed: false });
    expect(await backend.invoke("session_auto_resume_allowed", { sessionId })).toBe(false);
    expect(backend.invoke("session_execution_resume", { sessionId }))
      .rejects.toThrow("terminal provider failure");
  });
});

describe("switching interaction mode during a streaming request (three-mode plan §18.1)", () => {
  test("the running request keeps the soul and mode it started with; the next request uses the new mode", async () => {
    const sessionId = "session-mode-switch";
    const store = makeStore(sessionId);
    const sendA = store.getState().sendMessage("User A", { userMessageId: "user-a" });
    await waitFor(() => pendingStreams.length === 1, "request A to reach the fake provider");
    const requestA = pendingStreams[0];
    expect(requestA.interactionMode).toBe("caveman");
    expect(payloadText(requestA.messages)).toContain("(caveman)");

    // Presentation re-projects immediately; the request already running does not.
    await store.getState().setInteractionMode("code");
    expect(store.getState().interactionMode).toBe("code");
    emitStreamToken(0, "Partial answer");
    finishStream(0, "Assistant A");
    await sendA;
    await waitFor(() => !store.getState().isStreaming, "request A retirement");
    expect(pendingStreams).toHaveLength(1);
    expect(requestA.interactionMode).toBe("caveman");
    // No duplicate turn state from the switch.
    expect(store.getState().messages.map((message) => message.id)).toEqual(["user-a", requestA.hostMessageId]);

    const sendB = store.getState().sendMessage("User B", { userMessageId: "user-b" });
    await waitFor(() => pendingStreams.length === 2, "request B to reach the fake provider");
    const requestB = pendingStreams[1];
    expect(requestB.interactionMode).toBe("code");
    expect(payloadText(requestB.messages)).toContain("(code)");
    expect(payloadText(requestB.messages)).not.toContain("(caveman)");
    finishStream(1, "Assistant B");
    await sendB;
  });
});

describe("queued Human production lifecycle", () => {
  test("A: busy Send queues B, retires A, then starts exactly one new B request and assistant", async () => {
    const sessionId = "session-a-b";
    const store = makeStore(sessionId);
    const sendA = store.getState().sendMessage("User A", { userMessageId: "user-a" });
    await waitFor(() => pendingStreams.length === 1, "request A to reach the fake provider");
    const requestA = pendingStreams[0];

    const itemB = await store.getState().queueInput("User B", { userMessageId: "user-b" });
    expect(itemB).toBeTruthy();
    expect(backend.unread(sessionId)[0]?.state.state).toBe("pending");
    expect(await store.getState().scheduleSuccessorTurnIfOwing(sessionId)).toBe(false);
    expect(backend.unread(sessionId)[0]?.state.state).toBe("pending");

    finishStream(0, "Assistant A");
    await sendA;
    await waitFor(() => pendingStreams.length === 2, "successor request B");
    const requestB = pendingStreams[1];

    expect(requestB.requestId).not.toBe(requestA.requestId);
    expect(requestB.hostMessageId).not.toBe(requestA.hostMessageId);
    expect(payloadText(requestB.messages)).toContain("User A");
    expect(payloadText(requestB.messages)).toContain("Assistant A");
    expect(payloadText(requestB.messages)).toContain("User B");

    finishStream(1, "Assistant B");
    await waitFor(() => !store.getState().isStreaming, "request B retirement");
    expect(store.getState().messages.map((message) => message.id)).toEqual([
      "user-a",
      requestA.hostMessageId,
      "user-b",
      requestB.hostMessageId,
    ]);
    expect(backend.unread(sessionId)).toHaveLength(0);
  });

  test("B + D: B and C queued during A become separate turns and neither can enter A", async () => {
    const sessionId = "session-a-b-c";
    const store = makeStore(sessionId);
    const sendA = store.getState().sendMessage("User A", { userMessageId: "user-a" });
    await waitFor(() => pendingStreams.length === 1, "request A");

    await store.getState().queueInput("User B", { userMessageId: "user-b" });
    await store.getState().queueInput("User C", { userMessageId: "user-c" });
    expect(backend.unread(sessionId).map((item) => item.state.state)).toEqual(["pending", "pending"]);
    expect(payloadText(pendingStreams[0].messages)).not.toContain("User B");
    expect(payloadText(pendingStreams[0].messages)).not.toContain("User C");

    finishStream(0, "Assistant A");
    await sendA;
    await waitFor(() => pendingStreams.length === 2, "request B");
    const requestB = pendingStreams[1];
    expect(payloadText(requestB.messages)).toContain("User B");
    expect(payloadText(requestB.messages)).not.toContain("User C");

    finishStream(1, "Assistant B");
    await waitFor(() => pendingStreams.length === 3, "request C");
    const requestC = pendingStreams[2];
    expect(requestC.requestId).not.toBe(requestB.requestId);
    expect(payloadText(requestC.messages)).toContain("Assistant B");
    expect(payloadText(requestC.messages)).toContain("User C");

    finishStream(2, "Assistant C");
    await waitFor(() => !store.getState().isStreaming, "request C retirement");
    // Transcript order is SEND order: parked bubbles keep the position where
    // the person typed them and are never reordered or duplicated; assistant
    // answers append at the true chronology tail in consumption order (B then
    // C). Model-visible payload order is a separate, consumption-chronology
    // construction asserted above via each request's payload.
    expect(store.getState().messages.map((message) => message.id)).toEqual([
      "user-a",
      pendingStreams[0].hostMessageId,
      "user-b",
      "user-c",
      pendingStreams[1].hostMessageId,
      pendingStreams[2].hostMessageId,
    ]);
  });

  test("C: Interrupt promotes B, waits for cancelled A to fully retire, then starts B once", async () => {
    const sessionId = "session-interrupt";
    const store = makeStore(sessionId);
    const sendA = store.getState().sendMessage("User A", { userMessageId: "user-a" });
    await waitFor(() => pendingStreams.length === 1, "request A");
    const requestA = pendingStreams[0];
    const itemB = await store.getState().queueInput("Interrupting B", { userMessageId: "user-b" });
    expect(itemB).toBeTruthy();

    const interrupt = store.getState().interruptQueuedInput(itemB!);
    await waitFor(() => backend.interrupts.length === 1, "backend interrupt promotion");
    expect(backend.unread(sessionId)[0]?.priority).toBe("now");
    expect(pendingStreams).toHaveLength(1);
    expect(useSessionRuntimeStore.getState().bySession[sessionId]?.foregroundRequestId).toBe(requestA.requestId);

    finishStream(0, "", "abort");
    await sendA;
    expect(await interrupt).toBe(true);
    await waitFor(() => pendingStreams.length === 2, "interrupt successor B");
    await new Promise((resolve) => setTimeout(resolve, 20));
    expect(pendingStreams).toHaveLength(2);
    expect(pendingStreams[1].requestId).not.toBe(requestA.requestId);

    finishStream(1, "Assistant B");
    await waitFor(() => !store.getState().isStreaming, "interrupt successor retirement");
  });

  test("worker queued guidance exposes only valid actions and uses the backend-owned interrupt", async () => {
    const sessionId = "paused-worker-queue";
    const store = makeStore(sessionId);
    backend.workerSessions.add(sessionId);
    const item = (id: string, overrides: Partial<FakeInboxItem> = {}): FakeInboxItem => ({
      itemId: id, messageId: id, kind: "agent", content: id, priority: "normal", createdAtMs: 1,
      state: { state: "pending" }, ...overrides,
    });
    backend.inbox.set(sessionId, [item("guidance"), item("report", { reportIds: ["report-1"] }),
      item("workflow", { kind: "workflow" }), item("claimed", { state: { state: "queued_to_request", requestId: "old" } }),
      item("staged", { priority: "agent_interrupt", pausedResume: { correction: false } })]);
    await store.getState().refreshUnreadInput();
    expect(store.getState().interruptibleInputByMessageId).toEqual({ guidance: "guidance" });
    expect(store.getState().pendingInputByMessageId).toEqual({ guidance: "guidance" });
    backend.interruptError = { code: "SUB_AGENT_FAILED", message: "Worker recovery is still in progress." };
    expect(await store.getState().interruptQueuedInput("guidance")).toBe(false);
    expect(store.getState().lastError).toContain("Worker recovery is still in progress.");
    backend.interruptError = null;
    expect(await store.getState().interruptQueuedInput("guidance")).toBe(true);
    expect(store.getState().interruptibleInputByMessageId).toEqual({});
    expect(backend.interrupts).toEqual([{ sessionId, itemId: "guidance" }]);
    expect(pendingStreams).toHaveLength(0);
    expect(backend.commands.filter((command) => command === "session_execution_resume")).toHaveLength(0);
  });

  test("I: normal queued and Interrupt successors both send the real image part without raw base64 persistence", async () => {
    const sessionId = "session-images";
    const store = makeStore(sessionId);
    const sendA = store.getState().sendMessage("User A", { userMessageId: "user-a" });
    await waitFor(() => pendingStreams.length === 1, "request A");

    store.setState({ smartPasteAttachments: [imageAttachment()] });
    const imageItem = await store.getState().queueInput("Inspect queued image", { userMessageId: "user-image" });
    expect(imageItem).toBeTruthy();
    expect(JSON.stringify(backend.sessions.get(sessionId))).not.toContain("imageBase64");

    finishStream(0, "Assistant A");
    await sendA;
    await waitFor(() => pendingStreams.length === 2, "normal image successor");
    expect(payloadHasImage(pendingStreams[1].messages)).toBe(true);
    expect(payloadText(pendingStreams[1].messages)).not.toContain("cannot see");
    finishStream(1, "Image answer");
    await waitFor(() => !store.getState().isStreaming, "normal image successor retirement");

    const sendC = store.getState().sendMessage("User C", { userMessageId: "user-c" });
    await waitFor(() => pendingStreams.length === 3, "request C");
    store.setState({ smartPasteAttachments: [imageAttachment()] });
    const interruptImage = await store.getState().queueInput("Interrupt with image", { userMessageId: "user-image-2" });
    const interrupt = store.getState().interruptQueuedInput(interruptImage!);
    await waitFor(() => backend.interrupts.length === 1, "image interrupt promotion");
    expect(pendingStreams).toHaveLength(3);
    finishStream(2, "", "abort");
    await sendC;
    await interrupt;
    await waitFor(() => pendingStreams.length === 4, "interrupt image successor");
    expect(payloadHasImage(pendingStreams[3].messages)).toBe(true);
    finishStream(3, "Interrupt image answer");
    await waitFor(() => !store.getState().isStreaming, "interrupt image successor retirement");
  });

  test("I restart: hydration reconstructs a queued image and redrives it through the same successor sendMessage path", async () => {
    const sessionId = "session-image-restart";
    const assetId = "asset-restart";
    backend.assets.set(assetId, {
      assetId,
      sessionId,
      sha256: "b".repeat(64),
      byteLength: 4,
      mimeType: "image/png",
      width: 1,
      height: 1,
      imageBase64: "AAAA",
    });
    const queued: ChatTimelineMessage = {
      id: "user-restart-image",
      role: "user",
      content: "Restart image",
      status: "ready",
      createdAt: 1,
      attachments: [{
        ...imageAttachment(),
        imageBase64: undefined,
        imageAssetStatus: "ready",
        imageAsset: {
          schemaVersion: 1,
          assetId,
          sessionId,
          sha256: "b".repeat(64),
          byteLength: 4,
          mimeType: "image/png",
          width: 1,
          height: 1,
          source: "painting",
        },
      }],
    };
    const session = backend.ensureSession(sessionId, [queued]);
    session.revision = 1;
    backend.inbox.get(sessionId)!.push({
      itemId: "inbox-restart-image",
      kind: "human",
      priority: "normal",
      content: "Restart image",
      messageId: queued.id,
      createdAtMs: 1,
      state: { state: "pending" },
    });

    const store = createChatHistoryStore();
    await store.getState().loadSessionById(sessionId);
    await waitFor(() => pendingStreams.length === 1, "restart successor request");
    expect(payloadHasImage(pendingStreams[0].messages)).toBe(true);
    expect(payloadText(pendingStreams[0].messages)).not.toContain("cannot see");
    finishStream(0, "Restart image answer");
    await waitFor(() => !store.getState().isStreaming, "restart successor retirement");
  });

  test("I failure: asset persistence failure is sanitized and never writes raw imageBase64 to the session", async () => {
    const sessionId = "session-image-save-failure";
    const store = makeStore(sessionId);
    backend.failAssetSave = true;
    store.setState({ smartPasteAttachments: [imageAttachment()] });

    const itemId = await store.getState().queueInput("Image that cannot be persisted", {
      userMessageId: "user-image-failed",
    });
    expect(itemId).toBeTruthy();
    const queued = store.getState().messages.find((message) => message.id === "user-image-failed");
    expect(queued?.attachments?.[0]?.imageAssetStatus).toBe("unavailable");
    expect(queued?.attachments?.[0]?.imageBase64).toBeUndefined();
    expect(JSON.stringify(backend.sessions.get(sessionId))).not.toContain("imageBase64");
  });

  test("H: a Workflow completion arriving after the foreground payload boundary is re-driven on terminal retirement", async () => {
    const sessionId = "session-background-terminal-race";
    const store = makeStore(sessionId);
    const sendA = store.getState().sendMessage("User A", { userMessageId: "user-a" });
    await waitFor(() => pendingStreams.length === 1, "request A");

    // A has already built its model payload and is waiting at the fake provider.
    // A background completion arriving now cannot possibly have been included
    // in that payload. Persist the same durable Workflow obligation the backend
    // completion path creates while A still owns foreground.
    backend.inbox.get(sessionId)!.push({
      itemId: "workflow-after-final-check",
      kind: "workflow",
      priority: "normal",
      content: "Background command completed",
      messageId: null,
      createdAtMs: 99,
      state: { state: "pending" },
    });
    expect(useSessionRuntimeStore.getState().bySession[sessionId]?.foregroundRequestId)
      .toBe(pendingStreams[0].requestId);
    expect(backend.unread(sessionId)).toHaveLength(1);

    const redrivesBefore = backend.commands.filter(
      (command) => command === "session_redrive_pending_delivery",
    ).length;
    finishStream(0, "Assistant A");
    await sendA;
    await waitFor(
      () => backend.commands.filter(
        (command) => command === "session_redrive_pending_delivery",
      ).length > redrivesBefore,
      "terminal delivery redrive",
    );

    // The renderer does not steal Workflow as a Human successor. It remains
    // durable for the backend workflow-specific wake invoked by that redrive.
    expect(pendingStreams).toHaveLength(1);
    const unread = backend.unread(sessionId);
    expect(unread).toHaveLength(1);
    expect(unread[0].kind).toBe("workflow");
    expect(unread[0].state.state).toBe("pending");
  });

  // -------------------------------------------------------------------------
  // Successor scheduler must never become a retry engine.
  //
  // Each gate/failure test proves the same pair of invariants: exactly ONE
  // attempt is made (no B2/B3/B4 request churn across new request IDs), and
  // the durable item stays pending for a legitimate later retry.
  // -------------------------------------------------------------------------

  function attempts(): number {
    // Each successor attempt that passes the pre-send gates claims its exact
    // item exactly once, so claim calls are the faithful churn metric.
    // (`inference_get_status` is not: saveCurrentSession performs some too.)
    return backend.commands.filter(
      (command) => command === "session_claim_human_input_for_request",
    ).length;
  }

  test("Gate: no-model exits leave the item pending with no self-reschedule churn", async () => {
    const sessionId = "session-no-model";
    const store = makeStore(sessionId);
    backend.noModel = true;
    const itemB = await store.getState().queueInput("User B", { userMessageId: "user-b" });
    expect(itemB).toBeTruthy();

    expect(await store.getState().scheduleSuccessorTurnIfOwing(sessionId)).toBe(false);
    // The noModel gate exits before any claim and before any provider request.
    expect(pendingStreams).toHaveLength(0);
    expect(attempts()).toBe(0);
    expect(backend.unread(sessionId)[0]?.state.state).toBe("pending");

    // Settle: a churn loop would keep minting attempts (and noModel notice
    // bubbles) after the first exit. The terminal-run guard and the false
    // outcome stop it. Each noModel attempt adds exactly one status read
    // (send) and one save (its notice); neither may grow while paused.
    const statusAttempts = () =>
      backend.commands.filter((command) => command === "inference_get_status").length;
    await new Promise((resolve) => setTimeout(resolve, 50));
    const notices = store.getState().messages.filter((message) => message.noModel);
    expect(notices).toHaveLength(1);
    expect(statusAttempts()).toBe(2);

    // A legitimate later trigger — the model is loaded again — retries the
    // exact obligation once and consumes it.
    backend.noModel = false;
    const scheduled = store.getState().scheduleSuccessorTurnIfOwing(sessionId);
    await waitFor(() => pendingStreams.length === 1, "recovered successor request");
    expect(payloadText(pendingStreams[0].messages)).toContain("User B");
    finishStream(0, "Assistant B");
    expect(await scheduled).toBe(true);
    await waitFor(() => !store.getState().isStreaming, "recovered successor retirement");
    expect(backend.unread(sessionId)).toHaveLength(0);
  });

  test("Gate: provider failure releases the lease, stays pending, and does not respawn a paid request", async () => {
    const sessionId = "session-provider-failure";
    const store = makeStore(sessionId);
    const itemB = await store.getState().queueInput("User B", { userMessageId: "user-b" });
    expect(itemB).toBeTruthy();

    const originalStartStream = useInferenceStreamStore.getState().startStream;
    useInferenceStreamStore.setState({
      startStream: (() => Promise.reject(new Error("provider 500"))) as typeof originalStartStream,
    });
    try {
      expect(await store.getState().scheduleSuccessorTurnIfOwing(sessionId)).toBe(false);
      expect(pendingStreams).toHaveLength(0);
      // The failed attempt released its claim; the item is pending again.
      expect(backend.unread(sessionId)[0]?.state.state).toBe("pending");
      expect(backend.commands).toContain("session_release_input_lease_for_request");

      // Settle: a paid-request churn loop would immediately mint a NEW
      // request id for the same item. It must not.
      await new Promise((resolve) => setTimeout(resolve, 50));
      expect(attempts()).toBe(1);
    } finally {
      useInferenceStreamStore.setState({ startStream: originalStartStream });
    }

    // A later bounded attempt succeeds and consumes exactly once.
    const scheduled = store.getState().scheduleSuccessorTurnIfOwing(sessionId);
    await waitFor(() => pendingStreams.length === 1, "retried successor request");
    finishStream(0, "Assistant B");
    expect(await scheduled).toBe(true);
    await waitFor(() => !store.getState().isStreaming, "retried successor retirement");
    expect(backend.unread(sessionId)).toHaveLength(0);
  });

  test("Gate: vision warning pauses a queued image successor once; Send Anyway resumes the exact obligation", async () => {
    const sessionId = "session-vision-gate";
    const store = makeStore(sessionId);
    backend.supportsVision = false;
    store.setState({ smartPasteAttachments: [imageAttachment()] });
    const itemB = await store.getState().queueInput("Inspect this", { userMessageId: "user-b" });
    expect(itemB).toBeTruthy();

    expect(await store.getState().scheduleSuccessorTurnIfOwing(sessionId)).toBe(false);
    expect(pendingStreams).toHaveLength(0);
    expect(store.getState().visionWarning).not.toBeNull();
    expect(backend.unread(sessionId)[0]?.state.state).toBe("pending");

    // Paused, not looping. While paused there are no saves, so status calls
    // count send attempts directly (the claim happens only after the gate).
    const statusAttempts = () =>
      backend.commands.filter((command) => command === "inference_get_status").length;
    await new Promise((resolve) => setTimeout(resolve, 50));
    expect(statusAttempts()).toBe(1);

    // The user's explicit resolution — the gate exists to make the model
    // problem a decision — resumes the SAME successor turn.
    backend.supportsVision = true;
    const paused = store.getState().visionWarning!;
    store.setState({ visionWarning: null });
    const resumed = store.getState().sendMessage(paused.content, {
      ...paused.options,
      acceptVisionWarning: true,
    });
    await waitFor(() => pendingStreams.length === 1, "resumed successor request");
    expect(payloadHasImage(pendingStreams[0].messages)).toBe(true);
    finishStream(0, "Assistant B");
    expect((await resumed).kind).toBe("streamed");
    await waitFor(() => !store.getState().isStreaming, "resumed successor retirement");
    expect(backend.unread(sessionId)).toHaveLength(0);
  });

  test("Gate: model-change gate pauses a successor once; accepting resumes the exact obligation", async () => {
    const sessionId = "session-model-change";
    const store = makeStore(sessionId);
    store.setState({
      sessionModel: { modelId: "test-local", route: "local", contextMax: 8192 },
    });
    backend.statusModelId = "other-model";
    const itemB = await store.getState().queueInput("User B", { userMessageId: "user-b" });
    expect(itemB).toBeTruthy();

    expect(await store.getState().scheduleSuccessorTurnIfOwing(sessionId)).toBe(false);
    expect(pendingStreams).toHaveLength(0);
    expect(store.getState().pendingModelChange).not.toBeNull();
    expect(store.getState().pendingModelChange?.willCompact).toBe(false);
    expect(backend.unread(sessionId)[0]?.state.state).toBe("pending");

    // Paused, not looping. While paused there are no saves, so status calls
    // count send attempts directly (the claim happens only after the gate).
    const statusAttempts = () =>
      backend.commands.filter((command) => command === "inference_get_status").length;
    await new Promise((resolve) => setTimeout(resolve, 50));
    expect(statusAttempts()).toBe(1);

    const paused = store.getState().pendingModelChange!;
    store.setState({ pendingModelChange: null, acknowledgedModelId: "other-model" });
    const resumed = store.getState().sendMessage(paused.content, {
      ...paused.options,
      acceptModelChange: true,
    });
    await waitFor(() => pendingStreams.length === 1, "accepted successor request");
    expect(payloadText(pendingStreams[0].messages)).toContain("User B");
    finishStream(0, "Assistant B");
    expect((await resumed).kind).toBe("streamed");
    await waitFor(() => !store.getState().isStreaming, "accepted successor retirement");
    expect(backend.unread(sessionId)).toHaveLength(0);
  });

  // -------------------------------------------------------------------------
  // Unread Human input is never model-visible history by accident.
  // -------------------------------------------------------------------------

  test("Unread isolation: a manual send while B is parked excludes B; B's successor carries the later consumed turns with B last", async () => {
    const sessionId = "session-unread-isolation";
    const store = makeStore(sessionId);
    const sendA = store.getState().sendMessage("User A", { userMessageId: "user-a" });
    await waitFor(() => pendingStreams.length === 1, "request A");
    finishStream(0, "Assistant A");
    await sendA;

    await store.getState().queueInput("User B", { userMessageId: "user-b" });
    // A manual send while B is still parked must not absorb B's text.
    const sendD = store.getState().sendMessage("User D", { userMessageId: "user-d" });
    await waitFor(() => pendingStreams.length === 2, "request D");
    expect(payloadText(pendingStreams[1].messages)).toContain("User D");
    expect(payloadText(pendingStreams[1].messages)).not.toContain("User B");
    finishStream(1, "Assistant D");
    await sendD;
    await waitFor(() => !store.getState().isStreaming, "request D retirement");

    // B's successor request reflects consumption chronology: A, D and D's
    // answer are consumed history, and B is the NEWEST Human-authority
    // message even though its bubble sits earlier in the transcript.
    const scheduled = store.getState().scheduleSuccessorTurnIfOwing(sessionId);
    await waitFor(() => pendingStreams.length === 3, "request B");
    const payload = pendingStreams[2].messages;
    const text = payloadText(payload);
    expect(text).toContain("User B");
    expect(text).toContain("User D");
    expect(text).toContain("Assistant D");
    const bIndex = payload.findIndex((message) =>
      typeof message.content === "string" && message.content.includes("User B"));
    const dAssistantIndex = payload.findIndex((message) =>
      typeof message.content === "string" && message.content.includes("Assistant D"));
    expect(bIndex).toBeGreaterThan(dAssistantIndex);
    // And B is the last user message in the request.
    const lastUser = [...payload].reverse().find((message) => message.role === "user");
    expect(typeof lastUser?.content === "string" && lastUser.content.includes("User B")).toBe(true);

    finishStream(2, "Assistant B");
    expect(await scheduled).toBe(true);
    await waitFor(() => !store.getState().isStreaming, "request B retirement");
    expect(backend.unread(sessionId)).toHaveLength(0);
  });

  test("Unread isolation: a Now-promoted C excludes still-unread B from its model request", async () => {
    const sessionId = "session-now-isolation";
    const store = makeStore(sessionId);
    const sendA = store.getState().sendMessage("User A", { userMessageId: "user-a" });
    await waitFor(() => pendingStreams.length === 1, "request A");
    finishStream(0, "Assistant A");
    await sendA;

    await store.getState().queueInput("User B", { userMessageId: "user-b" });
    await store.getState().queueInput("User C", { userMessageId: "user-c" });
    // Promote C without the interrupt flow's retirement machinery: the exact
    // durable escalation the backend command performs.
    const itemC = backend.inbox.get(sessionId)!.find((item) => item.messageId === "user-c")!;
    itemC.priority = "now";

    const scheduledC = store.getState().scheduleSuccessorTurnIfOwing(sessionId);
    await waitFor(() => pendingStreams.length === 2, "request C");
    const text = payloadText(pendingStreams[1].messages);
    expect(text).toContain("User C");
    expect(text).not.toContain("User B");
    finishStream(1, "Assistant C");
    expect(await scheduledC).toBe(true);
    await waitFor(() => !store.getState().isStreaming, "request C retirement");

    // B remains pending and is consumed next, on its own turn.
    expect(backend.unread(sessionId)).toHaveLength(1);
    const scheduledB = store.getState().scheduleSuccessorTurnIfOwing(sessionId);
    await waitFor(() => pendingStreams.length === 3, "request B");
    const payloadB = pendingStreams[2].messages;
    expect(payloadText(payloadB)).toContain("User B");
    expect(payloadText(payloadB)).toContain("Assistant C");
    finishStream(2, "Assistant B");
    expect(await scheduledB).toBe(true);
    await waitFor(() => !store.getState().isStreaming, "request B retirement");
    expect(backend.unread(sessionId)).toHaveLength(0);
  });

  test("Order authority: successors follow durable insertion order, never wall-clock timestamps", async () => {
    const sessionId = "session-insertion-order";
    const store = makeStore(sessionId);
    await store.getState().queueInput("First typed", { userMessageId: "user-b1" });
    await store.getState().queueInput("Second typed", { userMessageId: "user-b2" });
    // Invert the clock stamps: the FIRST-inserted item now carries the LATER
    // wall-clock time. Order authority must ignore this.
    const items = backend.inbox.get(sessionId)!;
    items[0].createdAtMs = 9_000;
    items[1].createdAtMs = 1_000;

    const scheduledFirst = store.getState().scheduleSuccessorTurnIfOwing(sessionId);
    await waitFor(() => pendingStreams.length === 1, "first successor");
    expect(payloadText(pendingStreams[0].messages)).toContain("First typed");
    expect(payloadText(pendingStreams[0].messages)).not.toContain("Second typed");
    finishStream(0, "Assistant 1");
    expect(await scheduledFirst).toBe(true);
    await waitFor(() => !store.getState().isStreaming, "first successor retirement");

    const scheduledSecond = store.getState().scheduleSuccessorTurnIfOwing(sessionId);
    await waitFor(() => pendingStreams.length === 2, "second successor");
    expect(payloadText(pendingStreams[1].messages)).toContain("Second typed");
    finishStream(1, "Assistant 2");
    expect(await scheduledSecond).toBe(true);
    await waitFor(() => !store.getState().isStreaming, "second successor retirement");
    expect(backend.unread(sessionId)).toHaveLength(0);
  });

  test("Missing renderer bubble: reconcile plus one bounded retry delivers the exact obligation once", async () => {
    const sessionId = "session-missing-bubble";
    const store = makeStore(sessionId);
    await store.getState().queueInput("User B", { userMessageId: "user-b" });
    // Simulate renderer state that lost the bubble the durable inbox points
    // at (e.g. a backend append this store never saw).
    store.setState({
      messages: store.getState().messages.filter((message) => message.id !== "user-b"),
    });

    const scheduled = store.getState().scheduleSuccessorTurnIfOwing(sessionId);
    // Exactly ONE successor request, carrying the reconciled bubble's text.
    await waitFor(() => pendingStreams.length === 1, "reconciled successor request");
    expect(payloadText(pendingStreams[0].messages)).toContain("User B");
    await new Promise((resolve) => setTimeout(resolve, 30));
    expect(pendingStreams).toHaveLength(1);
    finishStream(0, "Assistant B");
    expect(await scheduled).toBe(true);
    await waitFor(() => !store.getState().isStreaming, "reconciled successor retirement");
    expect(backend.unread(sessionId)).toHaveLength(0);
  });

  test("Missing renderer bubble that reconcile cannot restore stays pending without looping", async () => {
    const sessionId = "session-unrecoverable-bubble";
    const store = makeStore(sessionId);
    const itemB = await store.getState().queueInput("User B", { userMessageId: "user-b" });
    expect(itemB).toBeTruthy();
    // The bubble is missing from renderer state AND from the durable session
    // the fake backend would reconcile from.
    const session = backend.sessions.get(sessionId)!;
    session.messages = session.messages.filter((message) => message.id !== "user-b");
    store.setState({
      messages: store.getState().messages.filter((message) => message.id !== "user-b"),
    });

    expect(await store.getState().scheduleSuccessorTurnIfOwing(sessionId)).toBe(false);
    expect(pendingStreams).toHaveLength(0);
    // The durable obligation is intact — parked input is never dropped
    // because its rendering went missing.
    expect(backend.unread(sessionId)[0]?.state.state).toBe("pending");
    expect(store.getState().unreadInputByMessageId["user-b"]).toBe(itemB);

    // No scheduler loop: the settle window mints no further attempts.
    await new Promise((resolve) => setTimeout(resolve, 50));
    expect(attempts()).toBeLessThanOrEqual(2);

    // When the bubble becomes available again, the obligation is delivered.
    session.messages.push({
      id: "user-b",
      role: "user",
      content: "User B",
      status: "ready",
      createdAt: Date.now(),
    });
    const scheduled = store.getState().scheduleSuccessorTurnIfOwing(sessionId);
    await waitFor(() => pendingStreams.length === 1, "late-recovered successor");
    finishStream(0, "Assistant B");
    expect(await scheduled).toBe(true);
    await waitFor(() => !store.getState().isStreaming, "late-recovered successor retirement");
    expect(backend.unread(sessionId)).toHaveLength(0);
  });

  test("Course-correction priming: every chat request's system prompt prepares the model for mid-flight Human steers", async () => {
    const sessionId = "session-priming";
    const store = makeStore(sessionId);
    const send = store.getState().sendMessage("User A", { userMessageId: "user-a" });
    await waitFor(() => pendingStreams.length === 1, "request A");
    const systemMessage = pendingStreams[0].messages.find((message) => message.role === "system");
    expect(typeof systemMessage?.content).toBe("string");
    expect(systemMessage?.content).toContain(COURSE_CORRECTION_SYSTEM_BLOCK);
    expect(systemMessage?.content).toContain("course corrections");
    expect(COURSE_CORRECTION_SYSTEM_BLOCK).toContain("stop or pause tool use");
    expect(COURSE_CORRECTION_SYSTEM_BLOCK).toContain("zero-tool reply is a complete turn");
    expect(COURSE_CORRECTION_SYSTEM_BLOCK).toContain("Continuing the task and continuing tool calls are different decisions");
    expect(COURSE_CORRECTION_SYSTEM_BLOCK).not.toContain("Stopping is only for when the task is genuinely complete");
    finishStream(0, "Assistant A");
    await send;
  });

  test("explicit steer uses the same durable Human queue instead of a request-owned injection lane", async () => {
    const sessionId = "session-explicit-steer-queue";
    const store = makeStore(sessionId);
    const send = store.getState().sendMessage("User A", { userMessageId: "user-a" });
    await waitFor(() => pendingStreams.length === 1, "request A");
    const request = pendingStreams[0];

    expect(await store.getState().steerActive("Human B")).toBe(true);
    const unread = backend.unread(sessionId);
    expect(unread).toHaveLength(1);
    expect(unread[0].content).toBe("Human B");
    expect(unread[0].state.state).toBe("pending");
    expect(backend.commands).toContain("session_queue_human_input");
    expect(backend.commands).not.toContain("inference_steer");
    expect(store.getState().messages.map((message) => message.role)).toEqual([
      "user",
      "assistant",
      "user",
    ]);

    // Simulate the backend's PostToolBatch lease/consume boundary so this test
    // retires the same request without launching a successor.
    const item = backend.inbox.get(sessionId)?.find((candidate) => candidate.itemId === unread[0].itemId);
    if (item) {
      item.state = {
        state: "queued_to_request",
        requestId: request.requestId,
        alreadyInContext: true,
      };
    }
    finishStream(0, "Assistant A");
    await send;
    expect(backend.unread(sessionId)).toHaveLength(0);
  });

  test("PostToolBatch render rollover preserves A1 → Human B → A2 under one request and routes later tokens to A2", async () => {
    const sessionId = "session-render-roll";
    const store = makeStore(sessionId);
    const send = store.getState().sendMessage("User A", { userMessageId: "user-a" });
    await waitFor(() => pendingStreams.length === 1, "request A");
    const request = pendingStreams[0];
    const a1 = request.hostMessageId!;

    emitStreamToken(0, "Before steer.");
    const itemId = await store.getState().queueInput("Human B", { userMessageId: "user-b" });
    const item = backend.inbox.get(sessionId)?.find((candidate) => candidate.itemId === itemId);
    expect(item).toBeTruthy();
    if (item) item.state = { state: "queued_to_request", requestId: request.requestId, alreadyInContext: true };

    dispatchAssistantRenderSegmentRoll({
      requestId: request.requestId,
      sessionId,
      hostMessageId: a1,
      segmentId: "assistant-a2",
      steerMessageIds: ["user-b"],
    });
    emitStreamToken(0, "After steer.");
    emitStreamToken(0, "Reasoning after steer.", "reasoning");

    const liveA2 = useStreamingMessageStore.getState().getStreamSnapshot("assistant-a2");
    expect(liveA2?.content).toBe("After steer.");
    expect(liveA2?.reasoningContent).toBe("Reasoning after steer.");
    expect(useStreamingMessageStore.getState().getStreamSnapshot(a1)).toBeNull();
    expect(store.getState().messages.map((message) => message.id)).toEqual([
      "user-a",
      a1,
      "user-b",
      "assistant-a2",
    ]);
    expect(store.getState().messages.find((message) => message.id === a1)?.content).toBe("Before steer.");
    expect(store.getState().messages.find((message) => message.id === "assistant-a2")?.requestId)
      .toBe(request.requestId);

    finishStream(0, "Before steer.After steer.");
    const result = await send;
    expect(result.kind).toBe("streamed");
    expect(result.requestId).toBe(request.requestId);
    expect(result.assistantMessageId).toBe("assistant-a2");
    expect(store.getState().messages.find((message) => message.id === "assistant-a2")?.content)
      .toBe("After steer.");
    expect(backend.ensureSession(sessionId).messages.map((message) => message.id)).toEqual([
      "user-a",
      a1,
      "user-b",
      "assistant-a2",
    ]);
    expect(backend.unread(sessionId)).toHaveLength(0);
  });

  test("multiple render rolls retract only the failed empty tail segment and fall back to the nearest prior segment", async () => {
    const sessionId = "session-render-multi";
    const store = makeStore(sessionId);
    const send = store.getState().sendMessage("User A", { userMessageId: "user-a" });
    await waitFor(() => pendingStreams.length === 1, "request A");
    const request = pendingStreams[0];
    const a1 = request.hostMessageId!;

    emitStreamToken(0, "A1.");
    const itemB = await store.getState().queueInput("Human B", { userMessageId: "user-b" });
    const b = backend.inbox.get(sessionId)?.find((candidate) => candidate.itemId === itemB);
    if (b) b.state = { state: "queued_to_request", requestId: request.requestId, alreadyInContext: true };
    dispatchAssistantRenderSegmentRoll({
      requestId: request.requestId,
      sessionId,
      hostMessageId: a1,
      segmentId: "assistant-a2",
      steerMessageIds: ["user-b"],
    });
    emitStreamToken(0, "A2.");

    const itemC = await store.getState().queueInput("Human C", { userMessageId: "user-c" });
    const c = backend.inbox.get(sessionId)?.find((candidate) => candidate.itemId === itemC);
    if (c) c.state = { state: "queued_to_request", requestId: request.requestId, alreadyInContext: true };
    dispatchAssistantRenderSegmentRoll({
      requestId: request.requestId,
      sessionId,
      hostMessageId: "assistant-a2",
      segmentId: "assistant-a3",
      steerMessageIds: ["user-c"],
    });

    expect(store.getState().messages.map((message) => message.id)).toEqual([
      "user-a",
      a1,
      "user-b",
      "assistant-a2",
      "user-c",
      "assistant-a3",
    ]);

    failStream(0);
    const result = await send;
    expect(result.kind).toBe("error");
    expect(result.assistantMessageId).toBe("assistant-a2");
    expect(store.getState().messages.map((message) => message.id)).toEqual([
      "user-a",
      a1,
      "user-b",
      "assistant-a2",
      "user-c",
    ]);
    expect(store.getState().messages.find((message) => message.id === "assistant-a2")?.content)
      .toContain("A2.");
    expect(store.getState().messages.some((message) => message.id === "assistant-a3")).toBe(false);
  });
});


describe("tagged bridge turns through the real chat pipeline", () => {
  test("completed desktop replies publish only final assistant content to the owning session", async () => {
    const store = makeStore("tagged-session");
    const sending = store.getState().sendMessage("Continue this conversation");
    await waitFor(() => pendingStreams.length === 1, "model request");
    finishStream(0, "The final answer");
    await sending;
    expect(backend.publishedReplies).toHaveLength(1);
    expect(backend.publishedReplies[0]).toMatchObject({ sessionId: "tagged-session", text: "The final answer" });
    expect(backend.publishedReplies[0].messageId).toBe(pendingStreams[0].hostMessageId);
  });

  test("retagging while remote input waits prevents it from running in the previous session", async () => {
    const store = makeStore("previous-session");
    backend.bridgeSessionId = "previous-session";
    const desktopTurn = store.getState().sendMessage("Desktop work");
    await waitFor(() => pendingStreams.length === 1, "desktop turn");
    const remoteTurn = store.getState().sendMessage("Remote follow-up", { bridgeIngressReceipt: "old-receipt" });
    const remoteOutcome = remoteTurn.then(() => "unexpected success", (error: Error) => error.message);
    backend.bridgeSessionId = "new-session";
    finishStream(0, "Desktop answer");
    await desktopTurn;
    expect(await remoteOutcome).toContain("bridge tag moved");
    expect(pendingStreams).toHaveLength(1);
    expect(store.getState().messages.some(message => message.content === "Remote follow-up")).toBe(false);
  });

  test("remote input keeps plain transcript text and preserves its source in model history", async () => {
    const store = makeStore("connected-session");
    backend.bridgeSessionId = "connected-session";
    setSystemTime(new Date(2026, 10, 11, 12));
    try {
      const sending = store.getState().sendMessage("Continue", { bridgeIngressReceipt: "verified-receipt", bridgeSource: "Discord · Jay", bridgeSenderId: "123456789" });
      await waitFor(() => pendingStreams.length === 1, "bridge model request");
      finishStream(0, "Bridge answer");
      expect((await sending).kind).toBe("streamed");
      expect(pendingStreams[0].interactionMode).toBe("caveman");
      const user = pendingStreams[0].messages.find((message) => message.role === "user");
      expect(user?.content).toBe("Message source: Discord · Jay\n\nContinue");
      const stored = backend.sessions.get("connected-session")?.messages.find((message) => message.role === "user");
      expect(stored).toMatchObject({ content: "Continue", bridgeSource: "Discord · Jay", bridgeSenderId: "123456789" });
      expect(toModelHistory([restoreSessionMessage(stored!)])[0]).toEqual(user);
      const system = pendingStreams[0].messages.find((message) => message.role === "system");
      expect(String(system?.content).includes("Wednesday, November 11, 2026")).toBe(true);
      expect(backend.publishedReplies[0]).toMatchObject({ sessionId: "connected-session", text: "Bridge answer", ingressReceipt: "verified-receipt" });

      const editing = store.getState().editUserMessage(stored!.id, "Updated question");
      await waitFor(() => pendingStreams.length === 2, "edited bridge request");
      finishStream(1, "Updated answer");
      expect((await editing).kind).toBe("streamed");
      expect(pendingStreams[1].messages.find((message) => message.role === "user")?.content)
        .toBe("Message source: Discord · Jay\n\nUpdated question");
    } finally {
      setSystemTime();
    }
  });
});
