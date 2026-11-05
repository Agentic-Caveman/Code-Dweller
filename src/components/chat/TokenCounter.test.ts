import { describe, expect, test } from "bun:test";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import type { TokenCountPayload } from "../../ipc/inference";
import { createChatHistoryStore } from "../../stores/chatHistoryStore";

// One surface store for this file, standing in for the surface the counter
// renders inside. There is no module-scope store to borrow any more.
const surfaceStore = createChatHistoryStore();
import { ChatHistoryStoreProvider } from "../../stores/chatHistoryContext";
import {
  createSessionTokenCountStore,
  mergeTokenCountPayload,
} from "../../stores/liveRequestPressure";
import { resolveContextProjection } from "./contextOccupancy";
import { contextRingMetrics } from "./contextMetrics";
import { TokenCounter, normalizePayload } from "./TokenCounter";

const basePayload = (live_request?: TokenCountPayload["live_request"]): TokenCountPayload => ({
  current: 0,
  max: 200_000,
  context_size: 3_577,
  frontier_cost_usd: 0,
  live_request,
});

describe("TokenCounter context occupancy", () => {
  test("merges active, omitted, then explicitly inactive boundaries", () => {
    const active = mergeTokenCountPayload(
      null,
      basePayload({
        active: true,
        tokens: 70_793,
        peakTokens: 70_793,
        checkpointFrom: null,
        checkpointTo: null,
      }),
    );
    const omitted = mergeTokenCountPayload(active, basePayload());
    const inactive = mergeTokenCountPayload(
      omitted,
      basePayload({
        active: false,
        tokens: 0,
        peakTokens: 0,
        checkpointFrom: null,
        checkpointTo: null,
      }),
    );

    expect(omitted.live_request?.active).toBe(true);
    expect(omitted.live_request?.tokens).toBe(70_793);
    expect(inactive.live_request?.active).toBe(false);
  });

  test("keeps retained figures and warnings isolated by session", () => {
    const store = createSessionTokenCountStore();
    const foreground = new Map([
      ["session-a", new Set(["request-a"])],
      ["session-b", new Set(["request-b"])],
    ]);

    expect(
      store.observe(
        {
          ...basePayload({
            active: true,
            tokens: 40_000,
            peakTokens: 40_000,
            checkpointFrom: null,
            checkpointTo: null,
          }),
          context_size: 180_000,
          sessionId: "session-a",
          requestId: "request-a",
        },
        foreground,
      ),
    ).toBe(true);
    expect(
      store.observe(
        {
          ...basePayload({
            active: true,
            tokens: 40_000,
            peakTokens: 40_000,
            checkpointFrom: null,
            checkpointTo: null,
          }),
          context_size: 20_000,
          sessionId: "session-b",
          requestId: "request-b",
        },
        foreground,
      ),
    ).toBe(true);

    expect(store.get("session-a")?.data?.context_size).toBe(180_000);
    expect(store.get("session-a")?.warningEvents).toEqual([80, 90]);
    expect(store.get("session-b")?.data?.context_size).toBe(20_000);
    expect(store.get("session-b")?.warningEvents).toEqual([]);
  });

  test("keeps uncorrelated payloads in their explicit null session bucket", () => {
    const store = createSessionTokenCountStore();
    expect(
      store.observe(
        {
          ...basePayload(),
          context_size: 120_000,
        },
        new Map([["session-b", new Set(["request-b"])]])
      ),
    ).toBe(true);

    expect(store.get(null)?.data?.context_size).toBe(120_000);
    expect(store.get("session-b")).toBeNull();
  });

  test("rejects active boundaries without the exact foreground session and request", () => {
    const store = createSessionTokenCountStore();
    const foreground = new Map([["session-b", new Set(["request-b"])]]);
    const active = {
      ...basePayload({
        active: true,
        tokens: 170_000,
        peakTokens: 170_000,
        checkpointFrom: null,
        checkpointTo: null,
      }),
      sessionId: "session-b",
      requestId: "request-b",
    };

    expect(store.observe(active, foreground)).toBe(true);
    expect(
      store.observe(
        { ...active, requestId: "background-request" },
        foreground,
      ),
    ).toBe(false);
    expect(
      store.observe(
        { ...active, sessionId: "session-a", requestId: "request-a" },
        foreground,
      ),
    ).toBe(false);
    expect(store.get("session-b")?.data?.live_request?.tokens).toBe(170_000);
  });

  test("retains omitted live fields and removes only on an accepted inactive boundary", () => {
    const store = createSessionTokenCountStore();
    const foreground = new Map([["session-b", new Set(["request-b"])]]);
    const active = {
      ...basePayload({
        active: true,
        tokens: 70_793,
        peakTokens: 70_793,
        checkpointFrom: null,
        checkpointTo: null,
      }),
      sessionId: "session-b",
      requestId: "request-b",
    };

    store.observe(active, foreground);
    store.observe({ ...active, live_request: undefined }, foreground);
    expect(store.get("session-b")?.data?.live_request?.active).toBe(true);

    store.observe(
      {
        ...active,
        live_request: {
          active: false,
          tokens: 0,
          peakTokens: 0,
          checkpointFrom: null,
          checkpointTo: null,
        },
      },
      foreground,
    );
    expect(store.get("session-b")?.data?.live_request?.active).toBe(false);
  });

  test("mounts with retained context for a named session when prior token events are unavailable", () => {
    const previous = surfaceStore.getState();
    surfaceStore.setState({
      sessionId: "session-established",
      tokenCount: 12_345,
      contextSize: 48_000,
      sessionModel: {
        modelId: "model-established",
        route: "local",
        contextMax: 200_000,
      },
      liveRuns: {},
      activeRequestId: null,
      isStreaming: false,
    });

    try {
      const markup = renderToStaticMarkup(
        createElement(
          ChatHistoryStoreProvider,
          { store: surfaceStore },
          createElement(TokenCounter, { surface: "popover" }),
        ),
      );
      expect(markup).toContain('data-context-size="48000"');
      expect(markup).toContain('data-max="200000"');
      expect(markup).toContain("24%");
    } finally {
      surfaceStore.setState(previous);
    }
  });

  test("renders no second working-request row in the normal UX", () => {
    // The retained-vs-working-request split was removed: the meter itself is
    // the model-visible working context, so there is no NEXT REQUEST row.
    const previous = surfaceStore.getState();
    surfaceStore.setState({
      sessionId: "session-established",
      tokenCount: 5_000,
      contextSize: 48_000,
      sessionModel: {
        modelId: "model-established",
        route: "local",
        contextMax: 200_000,
      },
      liveRuns: {},
      activeRequestId: null,
      isStreaming: false,
    });

    try {
      const markup = renderToStaticMarkup(
        createElement(
          ChatHistoryStoreProvider,
          { store: surfaceStore },
          createElement(TokenCounter, { surface: "popover" }),
        ),
      );
      expect(markup).not.toContain("data-working-request-row");
      expect(markup).not.toContain("NEXT REQUEST");
    } finally {
      surfaceStore.setState(previous);
    }
  });

  test("two surfaces on the same Unified instance render the exact same shared pool occupancy", () => {
    // Each surface receives its own session-scoped payload, but the backend
    // stamps the same ledger numerator/capacity onto both, and the projection
    // subscribes every unified surface to that shared numerator.
    const surfaceA: TokenCountPayload = {
      current: 1_000,
      max: 262_144,
      context_size: 15_000,
      frontier_cost_usd: 0,
      sessionId: "caveman-a",
      kvMode: "unified",
      contextScope: "unified_pool",
      activeUnifiedContextUsage: 45_000,
      totalUnifiedContextCapacity: 262_144,
      unifiedConsumers: [
        { key: "caveman-a", temporary: false, tokens: 25_000 },
        { key: "subagent-a1", temporary: true, tokens: 20_000 },
      ],
    };
    const surfaceSub: TokenCountPayload = {
      current: 2_000,
      max: 262_144,
      context_size: 20_000,
      frontier_cost_usd: 0,
      sessionId: "subagent-a1",
      kvMode: "unified",
      contextScope: "unified_pool",
      activeUnifiedContextUsage: 45_000,
      totalUnifiedContextCapacity: 262_144,
      unifiedConsumers: [
        { key: "caveman-a", temporary: false, tokens: 25_000 },
        { key: "subagent-a1", temporary: true, tokens: 20_000 },
      ],
    };

    const viewA = resolveContextProjection(normalizePayload(surfaceA));
    const viewSub = resolveContextProjection(normalizePayload(surfaceSub));
    expect(viewA?.kind).toBe("unified-pool");
    expect(viewSub?.kind).toBe("unified-pool");
    expect(viewA?.used).toBe(45_000);
    expect(viewSub?.used).toBe(45_000);
    expect(viewA?.used).toBe(viewSub?.used);
    expect(viewA?.max).toBe(viewSub?.max);
    // A subagent's own 20K contribution never becomes its meter reading.
    expect(viewSub?.used).not.toBe(20_000);
  });

  test("Frontier and Reserved payloads keep their own session authority", () => {
    // No scope (Frontier/subscription): own usage and own window.
    const frontier = resolveContextProjection(
      normalizePayload({
        current: 5,
        max: 1_000_000,
        context_size: 10_000,
        frontier_cost_usd: 0,
        sessionId: "opus-a",
      }),
    );
    expect(frontier?.kind).toBe("frontier");
    expect(frontier?.used).toBe(10_000);
    expect(frontier?.max).toBe(1_000_000);

    // Reserved mode: per-slot usage against the per-slot capacity — never the
    // unified pool swap.
    const reserved = resolveContextProjection(
      normalizePayload({
        current: 5,
        max: 65_536,
        context_size: 17_000,
        frontier_cost_usd: 0,
        sessionId: "reserved-main",
        kvMode: "reserved",
        contextScope: "reserved_slot",
        slotCapacity: 65_536,
        slotConsumers: [{ key: "reserved-main", temporary: false, tokens: 17_000 }],
      }),
    );
    expect(reserved?.kind).toBe("reserved-slot");
    expect(reserved?.used).toBe(17_000);
    expect(reserved?.max).toBe(65_536);
  });

  test("occupancy rises with the live working request and falls when synthesis retires material", () => {
    // Idle: retained 20K of 100K.
    const idle = resolveContextProjection(
      normalizePayload({
        current: 200_000,
        max: 100_000,
        context_size: 20_000,
        frontier_cost_usd: 0,
        sessionId: "s",
      }),
    );
    expect(idle?.used).toBe(20_000);
    expect(idle?.percent).toBe(20);

    // Mid-turn: the working request has grown to 55K — the meter rises with it
    // even though `current` (cumulative processed) is far larger.
    const live = resolveContextProjection(
      normalizePayload({
        current: 215_000,
        max: 100_000,
        context_size: 20_000,
        frontier_cost_usd: 0,
        sessionId: "s",
        live_request: {
          active: true,
          tokens: 55_000,
          peakTokens: 55_000,
        },
      }),
    );
    expect(live?.used).toBe(55_000);
    expect(live?.percent).toBe(55);

    // Periodic synthesis retires active material: occupancy visibly falls.
    const afterSynthesis = resolveContextProjection(
      normalizePayload({
        current: 400_000,
        max: 100_000,
        context_size: 12_000,
        frontier_cost_usd: 0,
        sessionId: "s",
        live_request: {
          active: false,
          tokens: 0,
          peakTokens: 55_000,
        },
      }),
    );
    expect(afterSynthesis?.used).toBe(12_000);
    expect(afterSynthesis?.percent).toBe(12);
  });

  test("cumulative processed tokens climb while displayed occupancy falls", () => {
    const before = resolveContextProjection(
      normalizePayload({
        current: 1_000_000,
        max: 100_000,
        context_size: 60_000,
        frontier_cost_usd: 0,
        sessionId: "s",
      }),
    );
    const after = resolveContextProjection(
      normalizePayload({
        current: 1_900_000,
        max: 100_000,
        context_size: 30_000,
        frontier_cost_usd: 0,
        sessionId: "s",
      }),
    );
    expect(after?.percent).toBeLessThan(before?.percent ?? 0);
  });

  test("session usage renders input/output and cache hit from the payload authority", () => {
    const view = resolveContextProjection(
      normalizePayload({
        current: 5,
        max: 100_000,
        context_size: 10_000,
        frontier_cost_usd: 0,
        sessionId: "s",
        sessionUsage: {
          inputTokens: 28_100_000,
          outputTokens: 48_600,
          uncachedInputTokens: 843_000,
          cacheReadTokens: 27_257_000,
          cacheWriteTokens: 0,
          cacheHitPercent: 97,
        },
      }),
    );
    expect(view?.sessionUsage?.cacheHitPercent).toBe(97);
  });

  test("Unified numeric value, percentage label, and ring progress all derive from same normalized used/max", () => {
    // 1. Given normalized unified occupancy: 45,315 / 123,904 (~37%)
    const payload1 = normalizePayload({
      current: 5_000,
      max: 123_904,
      context_size: 4_842, // unnormalized session-local count
      frontier_cost_usd: 0,
      sessionId: "session-main",
      kvMode: "unified",
      contextScope: "unified_pool",
      activeUnifiedContextUsage: 45_315,
      totalUnifiedContextCapacity: 123_904,
    });
    expect(payload1.context_size).toBe(45_315);
    expect(payload1.max).toBe(123_904);

    const ring1 = contextRingMetrics(payload1.context_size, payload1.max);
    expect(ring1.percent).toBe(37);
    expect(ring1.label).toBe("37");
    expect(ring1.clampedPercent).toBe(37);
    expect(ring1.color).toBe("var(--status-green)");

    // 2. Live update: 51,850 / 123,904 (~42%)
    const payload2 = normalizePayload({
      current: 8_000,
      max: 123_904,
      context_size: 4_842,
      frontier_cost_usd: 0,
      sessionId: "session-main",
      kvMode: "unified",
      contextScope: "unified_pool",
      activeUnifiedContextUsage: 51_850,
      totalUnifiedContextCapacity: 123_904,
    });
    const ring2 = contextRingMetrics(payload2.context_size, payload2.max);
    expect(ring2.percent).toBe(42);
    expect(ring2.label).toBe("42");
    expect(ring2.clampedPercent).toBe(42);

    // 3. High occupancy transitions: 80% (amber) and 90% (red)
    const ringAmber = contextRingMetrics(100_000, 123_904); // ~81%
    expect(ringAmber.percent).toBe(81);
    expect(ringAmber.color).toBe("var(--status-amber)");

    const ringRed = contextRingMetrics(115_000, 123_904); // ~93%
    expect(ringRed.percent).toBe(93);
    expect(ringRed.color).toBe("var(--status-red)");
  });
});
