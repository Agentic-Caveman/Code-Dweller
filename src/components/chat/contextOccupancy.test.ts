import { describe, expect, test } from "bun:test";
import type { ConsumerOccupancy, TokenCountPayload } from "../../ipc/inference";
import { createSessionTokenCountStore } from "../../stores/liveRequestPressure";
import {
  compositionRows,
  consumerLabel,
  formatCompactTokens,
  formatSessionUsage,
  modelVisibleContextTokens,
  resolveContextProjection,
  scopeLabel,
} from "./contextOccupancy";

function payload(overrides: Partial<TokenCountPayload>): TokenCountPayload {
  return {
    current: 0,
    max: 272_000,
    context_size: 0,
    frontier_cost_usd: 0,
    ...overrides,
  };
}

describe("route A — frontier/subscription: every agent owns its own window", () => {
  test("CAVEMAN and a worker surface grow independently", () => {
    const store = createSessionTokenCountStore();
    // CAVEMAN at 147K of its own 272K window.
    store.observe(
      payload({ sessionId: "caveman", context_size: 147_000, requestId: "r1" }),
      new Map([["caveman", new Set(["r1"])]]),
    );
    // CODING 1 (a worker) at 38K of ITS OWN 272K window — its consumption is
    // invisible on the caveman surface and vice versa.
    store.observe(
      payload({ sessionId: "coding-1", context_size: 38_000, requestId: "r2" }),
      new Map([["coding-1", new Set(["r2"])]]),
    );

    const caveman = resolveContextProjection(store.get("caveman")?.data ?? payload({}));
    const coding = resolveContextProjection(store.get("coding-1")?.data ?? payload({}));
    expect(caveman?.kind).toBe("frontier");
    expect(coding?.kind).toBe("frontier");
    expect(caveman?.used).toBe(147_000);
    expect(coding?.used).toBe(38_000);
    expect(caveman?.used).not.toBe(coding?.used);
  });

  test("a worker consuming tokens never increases the main agent's occupancy", () => {
    const store = createSessionTokenCountStore();
    store.observe(
      payload({ sessionId: "caveman", context_size: 147_000, requestId: "r1" }),
      new Map([["caveman", new Set(["r1"])]]),
    );
    const before = resolveContextProjection(store.get("caveman")?.data ?? payload({}));

    // The worker burns 40K. No payload for the caveman session changes.
    store.observe(
      payload({ sessionId: "worker-1", context_size: 40_000, requestId: "r2" }),
      new Map([["worker-1", new Set(["r2"])]]),
    );
    const after = resolveContextProjection(store.get("caveman")?.data ?? payload({}));
    expect(after?.used).toBe(before?.used);
  });

  test("the working request raises the surface's own live occupancy and falls back when idle", () => {
    const live = payload({
      sessionId: "caveman",
      context_size: 147_000,
      live_request: { active: true, tokens: 183_000, peakTokens: 183_000 },
    });
    expect(modelVisibleContextTokens(live)).toBe(183_000);

    const idle = payload({
      sessionId: "caveman",
      context_size: 147_000,
      live_request: { active: false, tokens: 0, peakTokens: 183_000 },
    });
    expect(modelVisibleContextTokens(idle)).toBe(147_000);
  });
});

describe("route B — local unified: one shared pool, identical on every surface", () => {
  const consumers: ConsumerOccupancy[] = [
    { key: "caveman", temporary: false, tokens: 73_000 },
    { key: "coding-1", temporary: true, tokens: 41_000 },
    { key: "generalist-1", temporary: true, tokens: 33_000 },
  ];

  function unifiedSurface(sessionId: string): TokenCountPayload {
    return payload({
      sessionId,
      max: 272_000,
      context_size: 1_000, // session-local figure — NOT the pool numerator
      kvMode: "unified",
      contextScope: "unified_pool",
      activeUnifiedContextUsage: 147_000,
      totalUnifiedContextCapacity: 272_000,
      unifiedConsumers: consumers,
    });
  }

  test("every attached surface observes the same shared top-level occupancy", () => {
    for (const sessionId of ["caveman", "coding-1", "generalist-1"]) {
      const view = resolveContextProjection(unifiedSurface(sessionId));
      expect(view?.kind).toBe("unified-pool");
      expect(view?.used).toBe(147_000);
      expect(view?.max).toBe(272_000);
      expect(view?.percent).toBe(54);
    }
  });

  test("a worker's own contribution never becomes its meter reading", () => {
    const view = resolveContextProjection(unifiedSurface("coding-1"));
    expect(view?.used).not.toBe(41_000);
    expect(view?.used).toBe(147_000);
  });

  test("per-agent rows explain contribution to the shared pool and sum to it", () => {
    const view = resolveContextProjection(unifiedSurface("caveman"));
    if (view?.kind !== "unified-pool") throw new Error("expected unified-pool view");
    const total = view.consumers.reduce((sum, consumer) => sum + consumer.tokens, 0);
    expect(total).toBe(view.used);
    expect(scopeLabel(view)).toBe("shared pool · 3 active agents");
  });

  test("releasing a worker returns its contribution: the shared numerator falls for everyone", () => {
    const before = resolveContextProjection(unifiedSurface("caveman"));
    expect(before?.used).toBe(147_000);

    // Backend released coding-1 (accepted/stopped): every surface now receives
    // payloads with the smaller shared numerator.
    const released = unifiedSurface("generalist-1");
    released.activeUnifiedContextUsage = 106_000;
    released.unifiedConsumers = [
      { key: "caveman", temporary: false, tokens: 73_000 },
      { key: "generalist-1", temporary: true, tokens: 33_000 },
    ];
    const after = resolveContextProjection(released);
    expect(after?.used).toBe(106_000);
    expect(after?.used).toBeLessThan(before?.used ?? 0);
  });
});

describe("route C — local reserved: each agent owns a fixed slot", () => {
  function reservedSurface(
    sessionId: string,
    tokens: number,
    slotConsumers: ConsumerOccupancy[],
  ): TokenCountPayload {
    return payload({
      sessionId,
      max: 90_112,
      context_size: tokens,
      kvMode: "reserved",
      contextScope: "reserved_slot",
      slotCapacity: 90_112,
      slotConsumers,
    });
  }

  test("the top-level meter is the CURRENT surface's own slot", () => {
    const view = resolveContextProjection(
      reservedSurface("caveman", 73_000, [
        { key: "caveman", temporary: false, tokens: 73_000 },
        { key: "coding-1", temporary: true, tokens: 41_000 },
        { key: "generalist-1", temporary: true, tokens: 33_000 },
      ]),
    );
    expect(view?.kind).toBe("reserved-slot");
    // 73K / 90K on the caveman surface — not the 147K pool total a unified
    // reading would give.
    expect(view?.used).toBe(73_000);
    expect(view?.max).toBe(90_112);
    expect(view?.percent).toBe(81);
  });

  test("slot rows stay independent; releasing a worker changes no other slot", () => {
    const view = resolveContextProjection(
      reservedSurface("caveman", 73_000, [
        { key: "caveman", temporary: false, tokens: 73_000 },
        { key: "coding-1", temporary: true, tokens: 41_000 },
        { key: "generalist-1", temporary: true, tokens: 33_000 },
      ]),
    );
    if (view?.kind !== "reserved-slot") return;
    expect(scopeLabel(view)).toBe("reserved per slot · 3 active agents");

    // generalist-1 released. The remaining slots keep their own contexts.
    const afterRelease = resolveContextProjection(
      reservedSurface("caveman", 73_000, [
        { key: "caveman", temporary: false, tokens: 73_000 },
        { key: "coding-1", temporary: true, tokens: 41_000 },
      ]),
    );
    if (afterRelease?.kind !== "reserved-slot") return;
    const coding = afterRelease.consumers.find((consumer) => consumer.key === "coding-1");
    expect(coding?.tokens).toBe(41_000);
    expect(afterRelease.used).toBe(73_000);
  });
});

describe("session usage (canonical normalized buckets)", () => {
  test("renders the cache-hit / input / output line", () => {
    expect(
      formatSessionUsage({
        inputTokens: 28_100_000,
        outputTokens: 48_600,
        uncachedInputTokens: 843_000,
        cacheReadTokens: 27_257_000,
        cacheWriteTokens: 0,
        cacheHitPercent: 97,
      }),
    ).toBe("Cache hit 97% | Input 28.1M · Output 48.6K");
  });

  test("omits the cache segment entirely when no truthful authority exists", () => {
    expect(
      formatSessionUsage({
        inputTokens: 12_345,
        outputTokens: 678,
        uncachedInputTokens: 12_345,
        cacheReadTokens: 0,
        cacheWriteTokens: 0,
        cacheHitPercent: null,
      }),
    ).toBe("Input 12.3K · Output 678");
  });

  test("returns null when the session has no authoritative usage at all", () => {
    expect(
      formatSessionUsage({
        inputTokens: 0,
        outputTokens: 0,
        uncachedInputTokens: 0,
        cacheReadTokens: 0,
        cacheWriteTokens: 0,
      }),
    ).toBeNull();
  });

  test("compact token formatting stays honest at each magnitude", () => {
    expect(formatCompactTokens(973)).toBe("973");
    expect(formatCompactTokens(48_600)).toBe("48.6K");
    expect(formatCompactTokens(28_100_000)).toBe("28.1M");
  });
});

describe("context composition (Part 3)", () => {
  test("breaks the model-visible context into system prompt, tools and messages", () => {
    const view = resolveContextProjection(
      payload({
        sessionId: "s",
        context_size: 147_000,
        contextComposition: {
          systemPromptTokens: 1_600,
          toolsTokens: 6_800,
          messagesTokens: 139_000,
          source: "preparedRequest",
        },
      }),
    );
    const rows = view?.composition ? compositionRows(view.composition) : [];
    expect(rows).toEqual([
      { label: "System prompt", tokens: 1_600 },
      { label: "Tools", tokens: 6_800 },
      { label: "Messages", tokens: 139_000 },
    ]);
    // Composition is labelled as an estimate from the prepared request.
    expect(view?.composition?.source).toBe("preparedRequest");
  });

  test("frontier view carries composition without inventing scope rows", () => {
    const view = resolveContextProjection(
      payload({
        sessionId: "s",
        context_size: 10_000,
        contextComposition: {
          systemPromptTokens: 1_600,
          toolsTokens: 6_800,
          messagesTokens: 1_600,
          source: "preparedRequest",
        },
      }),
    );
    expect(view?.kind).toBe("frontier");
    expect(scopeLabel(view ?? {
      kind: "frontier",
      used: 0,
      max: 1,
      percent: 0,
      composition: null,
      sessionUsage: null,
    })).toBeNull();
  });
});

describe("consumer labels", () => {
  test("resolves agent-run display names and names the main agent", () => {
    expect(
      consumerLabel({ key: "run-abc", temporary: true, tokens: 41_000 }, "Caveman", new Map([
        ["run-abc", "CODING 1"],
      ])),
    ).toBe("CODING 1");
    expect(
      consumerLabel({ key: "main-session", temporary: false, tokens: 73_000 }, "Caveman", new Map()),
    ).toBe("Caveman");
  });
});
