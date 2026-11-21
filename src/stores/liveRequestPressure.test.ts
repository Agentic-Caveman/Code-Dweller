import { describe, expect, test } from "bun:test";
import type { TokenCountPayload } from "../ipc/inference";
import {
  createLiveRequestPressureCoordinator,
  createLiveRequestPressureTracker,
  mergeTokenCountPayload,
  tokenCountPayloadBelongsToRun,
} from "./liveRequestPressure";

const liveBoundary = (
  sessionId: string,
  requestId: string,
  tokens: number,
  triggerThreshold?: number,
): TokenCountPayload => ({
  current: 0,
  max: 200_000,
  context_size: 20_000,
  frontier_cost_usd: 0,
  sessionId,
  requestId,
  triggerThreshold,
  live_request: {
    active: true,
    tokens,
    peakTokens: tokens,
    checkpointFrom: null,
    checkpointTo: null,
  },
});

describe("live request pressure tracking", () => {
  test("a frontier boundary clears stale local unified-pool metadata from the same session", () => {
    const previous: TokenCountPayload = {
      ...liveBoundary("lisa-110", "old-local-request", 89_000),
      max: 262_144,
      kvMode: "unified",
      contextScope: "unified_pool",
      activeUnifiedContextUsage: 89_000,
      totalUnifiedContextCapacity: 262_144,
      unifiedConsumers: [],
    };
    const next: TokenCountPayload = {
      ...liveBoundary("lisa-110", "gpt-6.2-sol-request", 98_096),
      max: 872_000,
      context_size: 98_096,
      contextScope: "agent",
      kvMode: null,
      activeUnifiedContextUsage: null,
      totalUnifiedContextCapacity: null,
      unifiedConsumers: null,
    };
    const merged = mergeTokenCountPayload(previous, next);
    expect(merged.contextScope).toBe("agent");
    expect(merged.max).toBe(872_000);
    expect(merged.context_size).toBe(98_096);
    expect(merged.kvMode).toBeNull();
    expect(merged.activeUnifiedContextUsage).toBeNull();
    expect(merged.totalUnifiedContextCapacity).toBeNull();
    expect(merged.unifiedConsumers).toBeNull();
  });
  test("retains the measured live peak through omitted and inactive payloads", () => {
    const tracker = createLiveRequestPressureTracker();

    tracker.observe({
      current: 0,
      max: 200_000,
      context_size: 3_577,
      frontier_cost_usd: 0,
      live_request: {
        active: true,
        tokens: 70_793,
        peakTokens: 70_793,
        checkpointFrom: null,
        checkpointTo: null,
      },
    });
    tracker.observe({
      current: 1,
      max: 200_000,
      context_size: 3_578,
      frontier_cost_usd: 0,
    });
    tracker.observe({
      current: 2,
      max: 200_000,
      context_size: 3_579,
      frontier_cost_usd: 0,
      live_request: {
        active: false,
        tokens: 0,
        peakTokens: 0,
        checkpointFrom: null,
        checkpointTo: null,
      },
    });

    expect(tracker.snapshot()).toEqual({ peakTokens: 70_793, maxTokens: 200_000, liveRequestTokens: 70_793 });
  });

  test("keeps checkpoint peak even when current working request drops", () => {
    const tracker = createLiveRequestPressureTracker();
    tracker.observe({
      current: 0,
      max: 200_000,
      context_size: 20_000,
      frontier_cost_usd: 0,
      live_request: {
        active: true,
        tokens: 24_000,
        peakTokens: 160_000,
        checkpointFrom: 160_000,
        checkpointTo: 24_000,
      },
    });

    expect(tracker.snapshot()).toEqual({ peakTokens: 160_000, maxTokens: 200_000, liveRequestTokens: 24_000 });
  });

  test("fresh trackers do not inherit pressure from prior runs", () => {
    const first = createLiveRequestPressureTracker();
    first.observe({
      current: 0,
      max: 200_000,
      context_size: 0,
      frontier_cost_usd: 0,
      live_request: {
        active: true,
        tokens: 160_000,
        peakTokens: 160_000,
        checkpointFrom: null,
        checkpointTo: null,
      },
    });

    expect(createLiveRequestPressureTracker().snapshot()).toEqual({ peakTokens: 0, maxTokens: 0 });
  });

  test("ignores an interleaved token boundary from another session", () => {
    const tracker = createLiveRequestPressureTracker();
    const sessionA = {
      current: 0,
      max: 200_000,
      context_size: 0,
      frontier_cost_usd: 0,
      sessionId: "session-a",
      requestId: "request-a",
      live_request: {
        active: true,
        tokens: 180_000,
        peakTokens: 180_000,
        checkpointFrom: null,
        checkpointTo: null,
      },
    };
    const sessionB = {
      ...sessionA,
      sessionId: "session-b",
      requestId: "request-b",
      live_request: {
        ...sessionA.live_request,
        tokens: 24_000,
        peakTokens: 24_000,
      },
    };

    const foregroundRequestIds = new Set(["request-b"]);
    expect(tokenCountPayloadBelongsToRun(sessionA, "session-b", foregroundRequestIds)).toBe(false);
    expect(tokenCountPayloadBelongsToRun(sessionB, "session-b", foregroundRequestIds)).toBe(true);
    if (tokenCountPayloadBelongsToRun(sessionA, "session-b", foregroundRequestIds)) {
      tracker.observe(sessionA);
    }
    if (tokenCountPayloadBelongsToRun(sessionB, "session-b", foregroundRequestIds)) {
      tracker.observe(sessionB);
    }

    expect(tracker.snapshot()).toEqual({ peakTokens: 24_000, maxTokens: 200_000, liveRequestTokens: 24_000 });
  });

  test("ignores an unrelated request in the same session", () => {
    const tracker = createLiveRequestPressureTracker();
    const foregroundRequestIds = new Set(["request-foreground"]);
    const foreground = {
      current: 0,
      max: 200_000,
      context_size: 0,
      frontier_cost_usd: 0,
      sessionId: "session-a",
      requestId: "request-foreground",
      live_request: {
        active: true,
        tokens: 70_793,
        peakTokens: 70_793,
        checkpointFrom: null,
        checkpointTo: null,
      },
    };
    const background = {
      ...foreground,
      requestId: "request-background",
      live_request: {
        ...foreground.live_request,
        tokens: 180_000,
        peakTokens: 180_000,
      },
    };

    expect(tokenCountPayloadBelongsToRun(foreground, "session-a", foregroundRequestIds)).toBe(true);
    expect(tokenCountPayloadBelongsToRun(background, "session-a", foregroundRequestIds)).toBe(false);
    if (tokenCountPayloadBelongsToRun(foreground, "session-a", foregroundRequestIds)) {
      tracker.observe(foreground);
    }
    if (tokenCountPayloadBelongsToRun(background, "session-a", foregroundRequestIds)) {
      tracker.observe(background);
    }

    expect(tracker.snapshot()).toEqual({ peakTokens: 70_793, maxTokens: 200_000, liveRequestTokens: 70_793 });
  });

  test("retains omitted adaptive pressure fields across token boundaries", () => {
    const previous = {
      ...liveBoundary("session-a", "request-a", 120_000),
      inputLimit: 180_000,
      triggerThreshold: 135_000,
      forcedThreshold: 153_000,
      liveRequestTokens: 120_000,
    };
    const merged = mergeTokenCountPayload(previous, {
      ...previous,
      context_size: 22_000,
      inputLimit: undefined,
      triggerThreshold: undefined,
      forcedThreshold: undefined,
      liveRequestTokens: undefined,
      live_request: undefined,
    });
    expect(merged.inputLimit).toBe(180_000);
    expect(merged.triggerThreshold).toBe(135_000);
    expect(merged.forcedThreshold).toBe(153_000);
    expect(merged.liveRequestTokens).toBe(120_000);
  });

  test("a frontend meter handles the exact 765473-token worker pressure without owning compaction", async () => {
    let publish: ((payload: TokenCountPayload) => void) | null = null;
    let disposed = 0;
    const coordinator = createLiveRequestPressureCoordinator({
      ownerSessionId: "worker-session",
      foregroundRequestIds: new Set(["worker-request"]),
      listenTokenCount: async (handler) => {
        publish = handler;
        return () => { disposed += 1; };
      },
    });
    await coordinator.start();
    publish?.(liveBoundary("worker-session", "worker-request", 765_473, 741_200));
    expect(coordinator.snapshot()).toMatchObject({
      peakTokens: 765_473,
      liveRequestTokens: 765_473,
      triggerThreshold: 741_200,
    });
    coordinator.dispose();
    expect(disposed).toBe(1);
  });
});
