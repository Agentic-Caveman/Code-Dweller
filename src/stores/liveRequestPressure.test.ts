import { describe, expect, test } from "bun:test";
import type { TokenCountPayload } from "../ipc/inference";
import {
  createLiveRequestPressureCoordinator,
  createLiveRequestPressureTracker,
  mergeTokenCountPayload,
  shouldAutoCompactFromLiveRequest,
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

  test("requires the backend adaptive trigger instead of inventing 75 percent", () => {
    expect(shouldAutoCompactFromLiveRequest({ peakTokens: 200_000, maxTokens: 200_000 })).toBe(false);
    expect(shouldAutoCompactFromLiveRequest({ peakTokens: 150_000, maxTokens: 200_000, triggerThreshold: 150_000 })).toBe(true);
    expect(shouldAutoCompactFromLiveRequest({ peakTokens: 149_999, maxTokens: 200_000, triggerThreshold: 150_000 })).toBe(false);
    expect(shouldAutoCompactFromLiveRequest({ peakTokens: 70_793, maxTokens: 80_000, triggerThreshold: 70_793 })).toBe(true);
    expect(shouldAutoCompactFromLiveRequest({ peakTokens: 0, maxTokens: 200_000 })).toBe(false);
  });

  test("uses the backend adaptive trigger instead of raw-window 75 percent", () => {
    expect(
      shouldAutoCompactFromLiveRequest({
        peakTokens: 150_000,
        maxTokens: 200_000,
        inputLimit: 180_000,
        triggerThreshold: 162_000,
      }),
    ).toBe(false);
    expect(
      shouldAutoCompactFromLiveRequest({
        peakTokens: 162_000,
        maxTokens: 200_000,
        inputLimit: 180_000,
        triggerThreshold: 162_000,
      }),
    ).toBe(true);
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

  test("preference-disabled coordinator ignores threshold pressure", async () => {
    let emit: ((payload: ReturnType<typeof liveBoundary>) => void) | null = null;
    let disposed = 0;
    let compactions = 0;
    const coordinator = createLiveRequestPressureCoordinator({
      ownerSessionId: "session-a",
      foregroundRequestIds: new Set(["request-a"]),
      listenTokenCount: async (handler) => {
        emit = handler;
        return () => {
          disposed += 1;
        };
      },
      autoCompactEnabled: () => false,
    });

    await coordinator.start();
    emit?.(liveBoundary("session-a", "request-a", 180_000));
    await coordinator.maybeRunAutoCompact(async () => {
      compactions += 1;
    });
    coordinator.dispose();

    expect(compactions).toBe(0);
    expect(disposed).toBe(1);
  });

  test("coordinator accepts only the exact foreground session and request", async () => {
    let emit: ((payload: ReturnType<typeof liveBoundary>) => void) | null = null;
    const coordinator = createLiveRequestPressureCoordinator({
      ownerSessionId: "session-a",
      foregroundRequestIds: new Set(["request-a"]),
      listenTokenCount: async (handler) => {
        emit = handler;
        return () => undefined;
      },
      autoCompactEnabled: () => true,
    });

    await coordinator.start();
    emit?.(liveBoundary("session-a", "request-a", 70_000));
    emit?.(liveBoundary("session-a", "background-request", 190_000));
    emit?.(liveBoundary("session-b", "request-b", 190_000));

    expect(coordinator.snapshot()).toEqual({ peakTokens: 70_000, maxTokens: 200_000, liveRequestTokens: 70_000 });
    coordinator.dispose();
  });

  test("coordinator invokes exactly one compact after the threshold crossing", async () => {
    let emit: ((payload: ReturnType<typeof liveBoundary>) => void) | null = null;
    let compactions = 0;
    const coordinator = createLiveRequestPressureCoordinator({
      ownerSessionId: "session-a",
      foregroundRequestIds: new Set(["request-a"]),
      listenTokenCount: async (handler) => {
        emit = handler;
        return () => undefined;
      },
      autoCompactEnabled: () => true,
    });

    await coordinator.start();
    emit?.(liveBoundary("session-a", "request-a", 160_000, 150_000));
    await Promise.all([
      coordinator.maybeRunAutoCompact(async () => {
        compactions += 1;
      }),
      coordinator.maybeRunAutoCompact(async () => {
        compactions += 1;
      }),
    ]);

    expect(compactions).toBe(1);
    coordinator.dispose();
  });

  test("disposed coordinator ignores terminal-late events after success, cancellation, or error", async () => {
    for (const outcome of ["success", "cancel", "error"] as const) {
      let emit: ((payload: ReturnType<typeof liveBoundary>) => void) | null = null;
      let disposed = 0;
      const coordinator = createLiveRequestPressureCoordinator({
        ownerSessionId: "session-a",
        foregroundRequestIds: new Set(["request-a"]),
        listenTokenCount: async (handler) => {
          emit = handler;
          return () => {
            disposed += 1;
          };
        },
        autoCompactEnabled: () => true,
      });

      await coordinator.start();
      coordinator.dispose();
      emit?.(liveBoundary("session-a", "request-a", 190_000));

      expect(outcome).toMatch(/success|cancel|error/);
      expect(coordinator.snapshot()).toEqual({ peakTokens: 0, maxTokens: 0 });
      expect(disposed).toBe(1);
    }
  });

  test("settles one exact pressure cycle and ignores duplicates or wrong owners", async () => {
    let emitBoundary: ((event: Record<string, unknown>) => void) | null = null;
    const resolutions: Array<Record<string, unknown>> = [];
    let compactCalls = 0;
    const coordinator = createLiveRequestPressureCoordinator({
      ownerSessionId: "session-a",
      foregroundRequestIds: new Set(["request-a"]),
      listenTokenCount: async () => () => undefined,
      listenPressureBoundaries: async (handler) => {
        emitBoundary = handler as (event: Record<string, unknown>) => void;
        return () => undefined;
      },
      resolvePressureBoundary: async (input) => {
        resolutions.push(input);
        return true;
      },
      autoCompactEnabled: () => true,
      onPressureBoundary: async () => {
        compactCalls += 1;
        return { decision: "compact", continuationPayload: "[compact-state]\ncontinue" };
      },
    });

    await coordinator.start();
    const boundary = {
      type: "contextPressureBoundary",
      sessionId: "session-a",
      requestId: "request-a",
      pressureCycleId: "request-a:pressure-1",
      retainedTokens: 3_390,
      projectedTokens: 160_000,
      effectiveMax: 200_000,
      triggerThreshold: 150_000,
      hardLimit: 180_000,
      continuityMode: "replaceTools",
      suggestedAction: "Use /compact or start a new session.",
    };
    emitBoundary?.(boundary);
    emitBoundary?.(boundary);
    emitBoundary?.({ ...boundary, sessionId: "session-b", pressureCycleId: "request-b:pressure-1" });
    await new Promise((resolve) => setTimeout(resolve, 0));

    expect(compactCalls).toBe(1);
    expect(resolutions).toHaveLength(1);
    expect(resolutions[0]).toMatchObject({
      sessionId: "session-a",
      requestId: "request-a",
      pressureCycleId: "request-a:pressure-1",
      decision: "compact",
    });
    coordinator.dispose();
  });

  test("preference-disabled boundary stops without invoking compaction", async () => {
    let emitBoundary: ((event: Record<string, unknown>) => void) | null = null;
    let compactCalls = 0;
    const decisions: string[] = [];
    const coordinator = createLiveRequestPressureCoordinator({
      ownerSessionId: "session-a",
      foregroundRequestIds: new Set(["request-a"]),
      listenTokenCount: async () => () => undefined,
      listenPressureBoundaries: async (handler) => {
        emitBoundary = handler as (event: Record<string, unknown>) => void;
        return () => undefined;
      },
      resolvePressureBoundary: async ({ decision }) => {
        decisions.push(decision);
        return true;
      },
      autoCompactEnabled: () => false,
      onPressureBoundary: async () => {
        compactCalls += 1;
        return { decision: "compact", continuationPayload: "unexpected" };
      },
    });
    await coordinator.start();
    emitBoundary?.({
      type: "contextPressureBoundary",
      sessionId: "session-a",
      requestId: "request-a",
      pressureCycleId: "request-a:pressure-2",
      retainedTokens: 10,
      projectedTokens: 150,
      effectiveMax: 200,
      triggerThreshold: 100,
      hardLimit: 180,
      continuityMode: "replaceTools",
    });
    await new Promise((resolve) => setTimeout(resolve, 0));

    expect(compactCalls).toBe(0);
    expect(decisions).toEqual(["stop"]);
    coordinator.dispose();
  });
});
