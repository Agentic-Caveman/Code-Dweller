import { afterEach, beforeAll, describe, expect, test, vi } from "vitest";
import { createElement } from "react";
import TestRenderer, { act } from "react-test-renderer";

/**
 * The context meter, opened AFTER the request it is supposed to be measuring.
 *
 * LIVE INCIDENT (frontier session, OpenRouter API key): the headline read
 *
 *     8,523 / 1,310,720
 *
 * and stayed there while the prepared request the model was actually facing
 * grew ~60,695 -> ~82,046 and the visible composition grew ~42,791 -> ~64,145.
 *
 * 8,523 was the RETAINED figure, seeded from the pre-transport message
 * estimate. `TokenCounter` mounts lazily — it exists only once the context
 * popover is opened — so it had missed every boundary event the turn already
 * published, and the token payloads that follow omit the working request by
 * design. The merge can preserve a boundary it holds; it cannot invent one it
 * never received, so the projection fell back to the stale retained figure and
 * froze there.
 *
 * These drive the REAL path: the real `inference_get_status` command over a
 * mocked Tauri `invoke`, the real component effect, the real session store and
 * the real projection. Nothing is fed straight to the projection.
 */

const harness = vi.hoisted(() => ({
  /** `inference_get_status` replies, keyed by the session asked about. */
  statusBySession: new Map<string, unknown>(),
  /** Live `tokenCount` subscribers, so a test can emit a real boundary event. */
  tokenCountListeners: new Set<(payload: unknown) => void>(),
}));

vi.mock("@tauri-apps/api/core", () => ({
  invoke: async (command: string, args?: Record<string, unknown>) => {
    if (command !== "inference_get_status") return undefined;
    const sessionId = (args?.sessionId as string | null | undefined) ?? "";
    return harness.statusBySession.get(sessionId) ?? null;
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

import type { InferenceStatus, TokenCountPayload } from "../../ipc/inference";
import { ChatHistoryStoreProvider } from "../../stores/chatHistoryContext";
import {
  createChatHistoryStore,
  resetChatHistoryRegistryForTests,
} from "../../stores/chatHistoryStore";
import { useSessionRuntimeStore } from "../../stores/sessionRuntimeStore";
import { resetSessionContextStoreForTests } from "../../stores/sessionContextStore";
import { TokenCounter } from "./TokenCounter";

const SESSION = "sess-openrouter";
const REQUEST = "req-openrouter";
const CONTEXT_MAX = 1_310_720;
/** The stale retained figure the meter was frozen on. */
const RETAINED = 8_523;

beforeAll(() => {
  Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true });
});

/** What the backend answers a session that has a request in flight. */
function frontierStatus(overrides: Partial<InferenceStatus> = {}): InferenceStatus {
  return {
    modelId: "moonshotai/kimi-k3",
    loaded: true,
    route: "frontier",
    sessionId: SESSION,
    providerId: "openrouter",
    contextUsed: RETAINED,
    contextMax: CONTEXT_MAX,
    cumulativeInferredTokens: 41_000,
    frontierCostUsd: 0.4212,
    contextScope: "agent",
    ...overrides,
  };
}

function tokenCountEvent(overrides: Partial<TokenCountPayload> = {}): TokenCountPayload {
  return {
    current: 41_000,
    max: CONTEXT_MAX,
    context_size: RETAINED,
    frontier_cost_usd: 0.4212,
    requestId: REQUEST,
    sessionId: SESSION,
    contextScope: "agent",
    ...overrides,
  };
}

let renderers: TestRenderer.ReactTestRenderer[] = [];

/**
 * Mount the counter the way the popover does: after the turn is already
 * running. `act` flushes the mount effect, which is where the status read and
 * the event subscription live.
 */
async function mountCounter(sessionId: string | null) {
  const store = createChatHistoryStore();
  store.setState({
    sessionId,
    tokenCount: 41_000,
    contextSize: RETAINED,
    sessionModel: { modelId: "moonshotai/kimi-k3", route: "frontier", contextMax: CONTEXT_MAX },
  });
  let renderer!: TestRenderer.ReactTestRenderer;
  await act(async () => {
    renderer = TestRenderer.create(
      createElement(
        ChatHistoryStoreProvider,
        { store },
        createElement(TokenCounter, { surface: "popover" }),
      ),
    );
  });
  renderers.push(renderer);
  return { renderer, store };
}

/** The counter's own root, by the attribute it marks itself with. */
function counterProps(renderer: TestRenderer.ReactTestRenderer): Record<string, unknown> {
  const root = renderer.root.findAll(
    (node) => typeof node.type === "string" && node.props["data-token-counter"] != null,
    { deep: false },
  );
  expect(root.length).toBe(1);
  return root[0].props as Record<string, unknown>;
}

async function emitTokenCount(payload: TokenCountPayload) {
  await act(async () => {
    for (const listener of harness.tokenCountListeners) listener(payload);
  });
}

afterEach(() => {
  act(() => {
    for (const renderer of renderers) renderer.unmount();
  });
  renderers = [];
  // Context state now outlives the mount, which is the point of the fix:
  // without this reset one test's session would seed the next one's.
  resetSessionContextStoreForTests();
  resetChatHistoryRegistryForTests();
  harness.statusBySession.clear();
  harness.tokenCountListeners.clear();
  useSessionRuntimeStore.setState({ displayedSessionId: null, bySession: {} });
});

describe("a context meter mounted mid-turn reads the request that is already in flight", () => {
  test("the live boundary wins over the stale retained figure, without rewriting it", async () => {
    // The turn is already running and the backend has measured its prepared
    // request. Nothing has told this counter — it does not exist yet.
    useSessionRuntimeStore.getState().applyEvent({
      sessionId: SESSION,
      requestId: REQUEST,
      status: "streaming",
    });
    harness.statusBySession.set(
      SESSION,
      frontierStatus({
        liveRequest: { active: true, tokens: 82_046, peakTokens: 82_046 },
      }),
    );

    const { renderer, store } = await mountCounter(SESSION);
    const props = counterProps(renderer);

    // The headline the incident should have shown, on the first paint, with no
    // further token-count event required.
    expect(props["data-context-size"]).toBe(82_046);
    expect(props["data-max"]).toBe(CONTEXT_MAX);
    expect(props["data-context-size"]).not.toBe(RETAINED);

    // A REPLAY, not a rewrite: the retained figure the session carries is
    // untouched, so the live boundary wins by being reported rather than by
    // silently redefining what survives the turn.
    expect(store.getState().contextSize).toBe(RETAINED);
  });

  test("without the replayed boundary the same mount freezes on 8,523 — the bug", async () => {
    // Identical in every respect except that status carries no working
    // request. This is the payload the mount used to receive.
    useSessionRuntimeStore.getState().applyEvent({
      sessionId: SESSION,
      requestId: REQUEST,
      status: "streaming",
    });
    harness.statusBySession.set(SESSION, frontierStatus());

    const { renderer } = await mountCounter(SESSION);
    expect(counterProps(renderer)["data-context-size"]).toBe(RETAINED);
  });

  test("status never reports the end of a turn it is not part of", async () => {
    // No request in flight: the reply carries no working request at all, and
    // the meter settles on the retained figure. An explicitly inactive block
    // is the turn's own terminal signal and status has no business sending it.
    harness.statusBySession.set(SESSION, frontierStatus());

    const { renderer } = await mountCounter(SESSION);
    const props = counterProps(renderer);
    expect(props["data-context-size"]).toBe(RETAINED);
    expect(props["data-context-percent"]).toBe(1);
  });

  test("the incident's own sequence: late mount, then the request keeps growing", async () => {
    // Prepared request A is in flight when the popover opens.
    useSessionRuntimeStore.getState().applyEvent({
      sessionId: SESSION,
      requestId: REQUEST,
      status: "streaming",
    });
    harness.statusBySession.set(
      SESSION,
      frontierStatus({
        liveRequest: { active: true, tokens: 60_695, peakTokens: 60_695 },
        contextComposition: {
          systemPromptTokens: 9_400,
          toolsTokens: 8_504,
          messagesTokens: 42_791,
          source: "preparedRequest",
        },
      }),
    );

    const { renderer } = await mountCounter(SESSION);
    expect(counterProps(renderer)["data-context-size"]).toBe(60_695);

    // Prepared request B: a real boundary event, carrying the working request.
    await emitTokenCount(
      tokenCountEvent({
        live_request: { active: true, tokens: 82_046, peakTokens: 82_046 },
        contextComposition: {
          systemPromptTokens: 9_400,
          toolsTokens: 8_504,
          messagesTokens: 64_145,
          source: "preparedRequest",
        },
      }),
    );
    expect(counterProps(renderer)["data-context-size"]).toBe(82_046);

    // A hot-path payload: composition moves on, the working request is omitted
    // because re-measuring it per token is the churn the boundary model exists
    // to avoid. The headline must hold the boundary rather than collapse back.
    await emitTokenCount(
      tokenCountEvent({
        contextComposition: {
          systemPromptTokens: 9_400,
          toolsTokens: 8_504,
          messagesTokens: 66_100,
          source: "preparedRequest",
        },
      }),
    );
    const props = counterProps(renderer);
    expect(props["data-context-size"]).toBe(82_046);
    expect(props["data-context-size"]).not.toBe(RETAINED);
  });

  test("87K of a 100K prompt served from cache is still ~100K of occupancy", async () => {
    // Cache buckets are accounting: they say what the provider re-processed,
    // not what the model can see. The whole prompt is in the window either way.
    useSessionRuntimeStore.getState().applyEvent({
      sessionId: "sess-cache",
      requestId: "req-cache",
      status: "streaming",
    });
    harness.statusBySession.set(
      "sess-cache",
      frontierStatus({
        sessionId: "sess-cache",
        contextUsed: 0,
        contextMax: 200_000,
        liveRequest: { active: true, tokens: 100_000, peakTokens: 100_000 },
        sessionUsage: {
          inputTokens: 100_000,
          outputTokens: 1_200,
          uncachedInputTokens: 13_000,
          cacheReadTokens: 87_000,
          cacheWriteTokens: 0,
          cacheHitPercent: 87,
        },
      }),
    );

    const { renderer } = await mountCounter("sess-cache");
    const props = counterProps(renderer);
    expect(props["data-context-size"]).toBe(100_000);
    expect(props["data-context-size"]).not.toBe(13_000);
    expect(props["data-context-percent"]).toBe(50);
  });
});
