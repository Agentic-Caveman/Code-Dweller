import { afterEach, beforeAll, describe, expect, test, vi } from "vitest";
import { createElement } from "react";
import TestRenderer, { act } from "react-test-renderer";

/**
 * Context state belongs to the SESSION, and every surface reads the same one.
 *
 * Two defects met here in production and each hid the other:
 *
 *   - the meter's state lived inside `TokenCounter`, which the popover mounts
 *     conditionally, so closing the popover destroyed the session's accounting
 *     and reopening built an empty one;
 *   - `ContextRing` — permanently mounted — kept a second state of the same
 *     thing and REPLACED it wholesale on every event, so a payload that omitted
 *     the working request (every streamed token did) dropped it back to the
 *     retained figure while the popover's merge preserved it.
 *
 * The live session read `21,562 / 272,000 · 8%` in the popover and `1%` on the
 * ring at the same instant, and the numbers below are that session's.
 *
 * These drive the real path: real `inference_get_status` over a mocked Tauri
 * `invoke`, real mount effects, the real shared store, the real projection.
 */

const harness = vi.hoisted(() => ({
  statusBySession: new Map<string, unknown>(),
  sessionsOnDisk: new Map<string, unknown>(),
  tokenCountListeners: new Set<(payload: unknown) => void>(),
  statusReads: 0,
}));

vi.mock("@tauri-apps/api/core", () => ({
  invoke: async (command: string, args?: Record<string, unknown>) => {
    if (command === "load_session") {
      const sessionId = (args?.sessionId as string | null | undefined) ?? "";
      return harness.sessionsOnDisk.get(sessionId) ?? null;
    }
    if (command === "inference_get_status") {
      harness.statusReads += 1;
      const sessionId = (args?.sessionId as string | null | undefined) ?? "";
      return harness.statusBySession.get(sessionId) ?? null;
    }
    // Everything else the load path touches (anchor records, plan lookups)
    // answers with an empty list; this harness is about the context rows.
    return [];
  },
}));

vi.mock("@tauri-apps/api/event", () => ({
  listen: async (event: string, handler: (payload: { payload: unknown }) => void) => {
    if (event !== "tokenCount") return () => undefined;
    const forward = (payload: unknown) => handler({ payload });
    harness.tokenCountListeners.add(forward);
    return () => harness.tokenCountListeners.delete(forward);
  },
  emit: async () => undefined,
}));

import type { InferenceStatus, TokenCountPayload } from "../ipc/inference";
import { ChatHistoryStoreProvider } from "./chatHistoryContext";
import { createChatHistoryStore, resetChatHistoryRegistryForTests } from "./chatHistoryStore";
import { SESSION_SCHEMA_VERSION } from "../lib/sessionMigration";
import { useSessionRuntimeStore } from "./sessionRuntimeStore";
import {
  observeSessionContextPayload,
  resetSessionContextStoreForTests,
  restoreSessionContextDetail,
  seedSessionContextFromStatus,
  useSessionContextStore,
} from "./sessionContextStore";
import { TokenCounter } from "../components/chat/TokenCounter";

const SESSION = "sess-luna";
const REQUEST = "req-luna";
const CONTEXT_MAX = 272_000;
/** The frozen messages-only estimate the ring used to fall back to. */
const RETAINED = 3_399;
/** The prepared body the transport measured. */
const BOUNDARY = 21_562;

beforeAll(() => {
  Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true });
});

function status(overrides: Partial<InferenceStatus> = {}): InferenceStatus {
  return {
    modelId: "gpt-5.6-luna",
    loaded: true,
    route: "subscription",
    sessionId: SESSION,
    providerId: "chatgpt",
    contextUsed: RETAINED,
    contextMax: CONTEXT_MAX,
    cumulativeInferredTokens: 41_000,
    frontierCostUsd: 0,
    contextScope: "agent",
    ...overrides,
  };
}

function tokenCountEvent(overrides: Partial<TokenCountPayload> = {}): TokenCountPayload {
  return {
    current: 41_000,
    max: CONTEXT_MAX,
    context_size: RETAINED,
    frontier_cost_usd: 0,
    requestId: REQUEST,
    sessionId: SESSION,
    contextScope: "agent",
    ...overrides,
  };
}

const COMPOSITION = {
  systemPromptTokens: 2_424,
  toolsTokens: 13_466,
  messagesTokens: 5_629,
  source: "preparedRequest" as const,
};

const USAGE = {
  inputTokens: 100_000,
  outputTokens: 5_300,
  uncachedInputTokens: 13_000,
  cacheReadTokens: 87_000,
  cacheWriteTokens: 0,
  cacheHitPercent: 11,
};

let renderers: TestRenderer.ReactTestRenderer[] = [];

function makeStore() {
  const store = createChatHistoryStore();
  store.setState({
    sessionId: SESSION,
    tokenCount: 41_000,
    contextSize: RETAINED,
    sessionModel: { modelId: "gpt-5.6-luna", route: "subscription", contextMax: CONTEXT_MAX },
  });
  return store;
}

async function mount(
  store: ReturnType<typeof createChatHistoryStore>,
  surface: "composer" | "popover",
) {
  let renderer!: TestRenderer.ReactTestRenderer;
  await act(async () => {
    renderer = TestRenderer.create(
      createElement(
        ChatHistoryStoreProvider,
        { store },
        createElement(TokenCounter, { surface }),
      ),
    );
  });
  renderers.push(renderer);
  return renderer;
}

function props(renderer: TestRenderer.ReactTestRenderer): Record<string, unknown> {
  const roots = renderer.root.findAll(
    (node) => typeof node.type === "string" && node.props["data-token-counter"] != null,
    { deep: false },
  );
  expect(roots.length).toBe(1);
  return roots[0].props as Record<string, unknown>;
}

function attrCount(renderer: TestRenderer.ReactTestRenderer, attribute: string): number {
  return renderer.root.findAll(
    (node) => typeof node.type === "string" && node.props[attribute] != null,
    { deep: false },
  ).length;
}

async function emit(payload: TokenCountPayload) {
  await act(async () => {
    for (const listener of harness.tokenCountListeners) listener(payload);
  });
}

async function unmount(renderer: TestRenderer.ReactTestRenderer) {
  await act(async () => renderer.unmount());
  renderers = renderers.filter((entry) => entry !== renderer);
}

afterEach(() => {
  act(() => {
    for (const renderer of renderers) renderer.unmount();
  });
  renderers = [];
  resetSessionContextStoreForTests();
  resetChatHistoryRegistryForTests();
  harness.statusBySession.clear();
  harness.sessionsOnDisk.clear();
  harness.tokenCountListeners.clear();
  harness.statusReads = 0;
  useSessionRuntimeStore.setState({ displayedSessionId: null, bySession: {} });
});

describe("every surface reads the session's one context state", () => {
  test("reopened local session restores durable usage even before a model is loaded", async () => {
    const localUsage = { ...USAGE, inputTokens: 4_000_000, outputTokens: 21_000,
      cacheReadTokens: 3_800_000, uncachedInputTokens: 200_000, cacheHitPercent: 95 };
    observeSessionContextPayload(tokenCountEvent({ requestId: undefined,
      context_size: 32_768, max: 131_072 }));
    harness.statusBySession.set(SESSION, status({
      modelId: "", loaded: false, route: "local", contextMax: 0,
      contextUsed: 0, sessionUsage: localUsage,
    }));
    await seedSessionContextFromStatus(SESSION);
    const restored = useSessionContextStore.getState().bySession[SESSION]?.data;
    expect(restored?.sessionUsage).toEqual(localUsage);
    expect(restored?.max).toBe(131_072);
    expect(restored?.context_size).toBe(32_768);
  });

  test("a persisted usage snapshot cannot overwrite a newer ledger-backed status", () => {
    const restored = { ...USAGE, inputTokens: 1_000_000, cacheHitPercent: 86 };
    const ledger = { ...USAGE, inputTokens: 352_234_229, cacheReadTokens: 339_665_178,
      uncachedInputTokens: 12_569_051, outputTokens: 2_658_738, cacheHitPercent: 96 };
    expect(observeSessionContextPayload(tokenCountEvent({ requestId: undefined, sessionUsage: ledger }))).toBe(true);
    restoreSessionContextDetail(SESSION, COMPOSITION, restored);
    expect(useSessionContextStore.getState().bySession[SESSION]?.data.sessionUsage).toEqual(ledger);
  });

  test("a late status read cannot replace a newer frontier boundary with another route's 34% reading", async () => {
    let releaseStatus!: (value: InferenceStatus) => void;
    const oldStatus = new Promise<InferenceStatus>((resolve) => { releaseStatus = resolve; });
    harness.statusBySession.set(SESSION, oldStatus);
    const pending = seedSessionContextFromStatus(SESSION);
    const frontier = tokenCountEvent({
      requestId: undefined, max: 872_000, context_size: 98_096,
      contextScope: "agent", activeUnifiedContextUsage: null, totalUnifiedContextCapacity: null,
    });
    expect(observeSessionContextPayload(frontier)).toBe(true);
    releaseStatus(status({
      modelId: "qwen-local", route: "local", contextUsed: 89_000, contextMax: 262_144,
      contextScope: "unified_pool", activeUnifiedContextUsage: 89_000, totalUnifiedContextCapacity: 262_144,
    }));
    await pending;
    const data = useSessionContextStore.getState().bySession[SESSION]?.data;
    expect(data?.context_size).toBe(98_096);
    expect(data?.max).toBe(872_000);
    expect(data?.contextScope).toBe("agent");
    expect(data?.activeUnifiedContextUsage).toBeNull();
  });

  test("Lisa 110 frontier and Lisa 115 local share a listener, never one another's context", async () => {
    const localId = "sess-local-lisa-115";
    harness.statusBySession.set(SESSION, status({
      modelId: "gpt-6.2-sol", contextUsed: 98_096, contextMax: 872_000, contextScope: "agent",
    }));
    harness.statusBySession.set(localId, status({
      sessionId: localId, modelId: "qwen3.8", route: "local",
      contextUsed: 89_000, contextMax: 262_144, contextScope: "unified_pool",
      activeUnifiedContextUsage: 89_000, totalUnifiedContextCapacity: 262_144,
    }));
    const leftStore = makeStore();
    leftStore.setState({ sessionModel: { modelId: "gpt-6.2-sol", route: "subscription", contextMax: 872_000 } });
    const rightStore = createChatHistoryStore();
    rightStore.setState({ sessionId: localId, sessionModel: {
      modelId: "qwen3.8", route: "local", contextMax: 262_144,
    } });
    const left = await mount(leftStore, "popover");
    const right = await mount(rightStore, "popover");
    expect(props(left)["data-context-percent"]).toBe(11);
    expect(props(right)["data-context-percent"]).toBe(34);
    expect(props(left)["data-context-scope"]).toBe("frontier");
    expect(props(right)["data-context-scope"]).toBe("unified-pool");

    // Local-only pressure updates its bound pool without changing the remote
    // session's reading, even while both surfaces are mounted.
    await emit(tokenCountEvent({
      sessionId: localId, requestId: undefined, max: 262_144, context_size: 125_000,
      contextScope: "unified_pool", activeUnifiedContextUsage: 125_000,
      totalUnifiedContextCapacity: 262_144,
    }));
    expect(props(left)["data-context-percent"]).toBe(11);
    expect(props(right)["data-context-percent"]).toBe(48);
  });

  test("A · a streamed-token payload keeps both surfaces on the live figure", async () => {
    useSessionRuntimeStore
      .getState()
      .applyEvent({ sessionId: SESSION, requestId: REQUEST, status: "streaming" });
    harness.statusBySession.set(SESSION, status());

    // The composer's ring and the popover's counter, mounted together.
    const store = makeStore();
    const ring = await mount(store, "composer");
    const popover = await mount(store, "popover");

    // A request boundary publishes the measured body.
    await emit(
      tokenCountEvent({
        live_request: { active: true, tokens: BOUNDARY, peakTokens: BOUNDARY },
        contextComposition: COMPOSITION,
      }),
    );
    expect(props(ring)["data-context-size"]).toBe(BOUNDARY);
    expect(props(popover)["data-context-size"]).toBe(BOUNDARY);

    // Tokens stream. The backend accrues and now publishes the accrual, so
    // occupancy GROWS on both surfaces instead of one of them collapsing to
    // the retained estimate.
    await emit(
      tokenCountEvent({
        live_request: { active: true, tokens: 22_000, peakTokens: 22_000 },
        contextComposition: COMPOSITION,
      }),
    );
    expect(props(ring)["data-context-size"]).toBe(22_000);
    expect(props(popover)["data-context-size"]).toBe(22_000);
    expect(props(ring)["data-context-size"]).not.toBe(RETAINED);

    // The exact production regression: a payload that omits the working
    // request must not send either surface back to the retained figure.
    await emit(tokenCountEvent({ contextComposition: COMPOSITION }));
    expect(props(ring)["data-context-size"]).toBe(22_000);
    expect(props(popover)["data-context-size"]).toBe(22_000);
    expect(props(ring)["data-context-size"]).toBe(props(popover)["data-context-size"]);
  });

  test("B · closing and reopening the popover keeps the session's state", async () => {
    useSessionRuntimeStore
      .getState()
      .applyEvent({ sessionId: SESSION, requestId: REQUEST, status: "streaming" });
    harness.statusBySession.set(SESSION, status());

    const store = makeStore();
    const ring = await mount(store, "composer");
    let popover = await mount(store, "popover");

    await emit(
      tokenCountEvent({
        live_request: { active: true, tokens: 102_536, peakTokens: 102_536 },
        contextComposition: COMPOSITION,
        sessionUsage: USAGE,
      }),
    );
    expect(props(popover)["data-context-size"]).toBe(102_536);
    expect(attrCount(popover, "data-context-composition")).toBe(1);

    // Closed — only the view goes away.
    await unmount(popover);
    // The session keeps updating while nothing is looking at it.
    await emit(
      tokenCountEvent({
        live_request: { active: true, tokens: 133_579, peakTokens: 133_579 },
        contextComposition: COMPOSITION,
        sessionUsage: USAGE,
      }),
    );
    // The ring never stopped tracking it.
    expect(props(ring)["data-context-size"]).toBe(133_579);

    // Reopened during a quiet tool phase: no event will arrive, so everything
    // it shows has to already be there. It used to be a blank new store.
    popover = await mount(store, "popover");
    expect(props(popover)["data-context-size"]).toBe(133_579);
    expect(attrCount(popover, "data-context-composition")).toBe(1);
    expect(attrCount(popover, "data-session-usage")).toBe(1);
  });

  test("C · a late mount on a frontier route shows the breakdown immediately", async () => {
    // Nothing has streamed to this renderer at all: status is the only source.
    harness.statusBySession.set(
      SESSION,
      status({
        liveRequest: { active: true, tokens: 118_516, peakTokens: 118_516 },
        contextComposition: {
          systemPromptTokens: 3_982,
          toolsTokens: 13_466,
          messagesTokens: 101_026,
          source: "preparedRequest",
        },
        sessionUsage: USAGE,
      }),
    );
    useSessionRuntimeStore
      .getState()
      .applyEvent({ sessionId: SESSION, requestId: REQUEST, status: "streaming" });

    const popover = await mount(makeStore(), "popover");
    expect(props(popover)["data-context-size"]).toBe(118_516);

    const rows = popover.root
      .findAll(
        (node) => typeof node.type === "string" && node.props["data-composition-row"] != null,
        { deep: false },
      )
      .map((node) => node.props["data-composition-row"] as string);
    expect(rows).toEqual(["System prompt", "Tools", "Messages"]);
    expect(attrCount(popover, "data-session-usage")).toBe(1);
  });

  test("D · the popover shows exactly one cache/input/output/cost row", async () => {
    harness.statusBySession.set(SESSION, status({ sessionUsage: USAGE }));
    const popover = await mount(makeStore(), "popover");

    // The compact inline renderer used to render here too, printing the same
    // line twice — once bare, once trailing the cost.
    expect(attrCount(popover, "data-session-usage")).toBe(1);
    expect(attrCount(popover, "data-session-usage-inline")).toBe(0);

    const row = popover.root.findAll(
      (node) => typeof node.type === "string" && node.props["data-session-usage"] != null,
      { deep: false },
    )[0];
    // JSX splits the cost into its own children, so flatten before matching.
    const text = (row.props.children as unknown[]).flat(Infinity).join("");
    expect(text).toBe("Cache hit 11% | Input 100K · Output 5.3K | $0.0000");
  });

  test("the compact surface keeps its inline usage line", async () => {
    harness.statusBySession.set(SESSION, status({ sessionUsage: USAGE }));
    const composer = await mount(makeStore(), "composer");
    expect(attrCount(composer, "data-session-usage-inline")).toBe(1);
    expect(attrCount(composer, "data-session-usage")).toBe(0);
  });

  test("reopening a stored session restores the rows that explain its headline", async () => {
    // The disk round-trip is not the whole contract: the saved values have to
    // reach the session's context state, on the action the UI actually calls to
    // open a session. A restore wired to session CREATION instead of session
    // LOADING passes every persistence test and never fires in production.
    harness.sessionsOnDisk.set(SESSION, {
      sessionId: SESSION,
      revision: 7,
      createdAt: "2026-09-03T00:00:00Z",
      updatedAt: "2026-09-03T01:06:07Z",
      messages: [],
      tokenCount: 8_283,
      contextSize: 11_196,
      compactBoundaryMessageCount: 0,
      title: "why do they say money is the root of all",
      interactionMode: "caveman",
      permissionMode: "ask",
      editPolicy: "ledger",
      schemaVersion: SESSION_SCHEMA_VERSION,
      contextComposition: {
        systemPromptTokens: 2_122,
        toolsTokens: 8_946,
        messagesTokens: 19,
        source: "preparedRequest",
      },
      sessionUsage: USAGE,
    });
    // A fresh process: the backend has prepared nothing, so status carries
    // neither breakdown nor usage — exactly the restart case.
    harness.statusBySession.set(SESSION, status({ contextUsed: 11_196 }));

    const store = createChatHistoryStore();
    await act(async () => {
      await store.getState().loadSessionById(SESSION);
    });
    const popover = await mount(store, "popover");

    expect(props(popover)["data-context-size"]).toBe(11_196);
    const rows = popover.root
      .findAll(
        (node) => typeof node.type === "string" && node.props["data-composition-row"] != null,
        { deep: false },
      )
      .map((node) => node.props["data-composition-row"] as string);
    expect(rows).toEqual(["System prompt", "Tools", "Messages"]);
    expect(attrCount(popover, "data-session-usage")).toBe(1);
  });

  test("two surfaces share one token-count subscription", async () => {
    harness.statusBySession.set(SESSION, status());
    const store = makeStore();
    await mount(store, "composer");
    await mount(store, "popover");
    expect(harness.tokenCountListeners.size).toBe(1);
  });
});
