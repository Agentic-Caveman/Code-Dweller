import { describe, expect, test } from "bun:test";
import {
  createLiveRequestPressureCoordinator,
  shouldAutoCompactFromLiveRequest,
  tokenCountPayloadBelongsToRun,
  tokenCountPayloadBelongsToSession,
} from "../src/stores/liveRequestPressure";
import { modelVisibleContextTokens, resolveContextProjection } from "../src/components/chat/contextOccupancy";
import type { ExecutionEvent } from "../src/ipc/events";
import type { TokenCountPayload } from "../src/ipc/inference";

/**
 * Context pressure and local capacity, from the consumer's side.
 *
 * The shared failure mode across both is a figure arriving from one owner and
 * being applied to another: another session's tokens moving this counter,
 * another request's boundary compacting this turn, background work moving a
 * foreground meter. Every case below feeds a mismatched owner in and asserts
 * nothing moved.
 */

function payload(overrides: Partial<TokenCountPayload> = {}): TokenCountPayload {
  return {
    current: 0,
    max: 200_000,
    context_size: 40_000,
    frontier_cost_usd: 0,
    requestId: "request-a",
    sessionId: "session-a",
    inputLimit: 164_000,
    triggerThreshold: 123_000,
    forcedThreshold: 139_400,
    liveRequestTokens: null,
    frontier_token_usage: null,
    frontier_cost: null,
    live_request: null,
    ...overrides,
  };
}

function boundary(overrides: Record<string, unknown> = {}): ExecutionEvent {
  return {
    type: "contextPressureBoundary",
    sessionId: "session-a",
    requestId: "request-a",
    pressureCycleId: "request-a:pressure-1",
    retainedTokens: 40_000,
    projectedTokens: 130_000,
    nextRequestTokens: 130_000,
    projectedSessionTokens: 130_000,
    temporaryToolTokens: 0,
    effectiveMax: 200_000,
    triggerThreshold: 123_000,
    hardLimit: 164_000,
    continuityMode: "fullTranscript",
    suggestedAction: "Use /compact or start a new session.",
    ...overrides,
  } as ExecutionEvent;
}

describe("token figures only reach their own owner", () => {
  test("a payload from another session or request is not this run's", () => {
    const foreground = new Set(["request-a"]);
    expect(tokenCountPayloadBelongsToRun(payload(), "session-a", foreground)).toBe(true);
    expect(tokenCountPayloadBelongsToRun(payload({ sessionId: "session-b" }), "session-a", foreground)).toBe(false);
    expect(tokenCountPayloadBelongsToRun(payload({ requestId: "request-z" }), "session-a", foreground)).toBe(false);
  });

  test("a session-level figure needs the session and a request this run owns", () => {
    const foreground = new Set(["request-a"]);
    expect(tokenCountPayloadBelongsToSession(payload(), "session-a", foreground)).toBe(true);
    expect(tokenCountPayloadBelongsToSession(payload({ sessionId: "session-b" }), "session-a", foreground)).toBe(false);
    // An unattributed figure is still this session's — it is a session-level
    // total rather than one request's.
    expect(tokenCountPayloadBelongsToSession(payload({ requestId: null }), "session-a", foreground)).toBe(true);
    // A live figure from a request this run does not own is another turn's.
    expect(
      tokenCountPayloadBelongsToSession(
        payload({ requestId: "request-z", live_request: { active: true } as never }),
        "session-a",
        foreground,
      ),
    ).toBe(false);
  });
});

describe("the auto-compact threshold is the backend's, never rederived", () => {
  test("a missing trigger means unavailable authority, not a local default", () => {
    // The old bug was a frontend 75%-of-contextMax rule that disagreed with the
    // backend's adaptive one. No trigger must mean no decision.
    expect(
      shouldAutoCompactFromLiveRequest({ tokens: 190_000, peakTokens: 190_000, triggerThreshold: null } as never),
    ).toBe(false);
    expect(
      shouldAutoCompactFromLiveRequest({ tokens: 10, peakTokens: 130_000, triggerThreshold: 123_000 } as never),
    ).toBe(true);
    expect(
      shouldAutoCompactFromLiveRequest({ tokens: 10, peakTokens: 100_000, triggerThreshold: 123_000 } as never),
    ).toBe(false);
  });
});

describe("the working request feeds the one occupancy meter", () => {
  // The old second row ("NEXT REQUEST 65% · kept/reclaimed …") is gone: the
  // meter itself now shows the model-visible working context — the larger of
  // the retained context and the in-flight request — so there is exactly one
  // number for "how much of the capacity available here is occupied right
  // now", and it moves as the turn works.
  const live = (tokens: number, continuityMode = "fullTranscript"): TokenCountPayload =>
    payload({
      context_size: 40_000,
      live_request: {
        active: true,
        tokens,
        peakTokens: tokens,
        continuityMode,
      },
    });

  test("an active working request raises the meter above the retained figure", () => {
    expect(modelVisibleContextTokens(live(130_000))).toBe(130_000);
    const view = resolveContextProjection(live(130_000));
    expect(view?.kind).toBe("frontier");
    expect(view?.used).toBe(130_000);
    expect(view?.percent).toBe(65);
  });

  test("a checkpoint that collapses the workspace drops the meter back to retained", () => {
    const checkpointed = payload({
      context_size: 40_000,
      live_request: {
        active: true,
        tokens: 24_000,
        peakTokens: 160_000,
        checkpointFrom: 160_000,
        checkpointTo: 24_000,
      },
    });
    // max(retained, current working request): the collapse is a restoration,
    // not an occupancy drop below what the model actually sees.
    expect(modelVisibleContextTokens(checkpointed)).toBe(40_000);
  });

  test("an idle turn reads the retained figure — no phantom second row", () => {
    const idle = payload({
      context_size: 40_000,
      live_request: { active: false, tokens: 0, peakTokens: 130_000 },
    });
    expect(modelVisibleContextTokens(idle)).toBe(40_000);
    const view = resolveContextProjection(idle);
    expect(view?.used).toBe(40_000);
    expect(view?.percent).toBe(20);
  });
});

describe("the safe-boundary coordinator answers only for its own run", () => {
  async function runBoundary(
    event: ExecutionEvent,
    options: { ownerSessionId: string; foreground: string[]; autoCompact: boolean },
  ) {
    const resolved: Array<Record<string, unknown>> = [];
    let emit: ((event: ExecutionEvent) => void) | undefined;
    const coordinator = createLiveRequestPressureCoordinator({
      ownerSessionId: options.ownerSessionId,
      foregroundRequestIds: new Set(options.foreground),
      listenTokenCount: async () => () => undefined,
      listenPressureBoundaries: async (handler) => {
        emit = handler;
        return () => undefined;
      },
      resolvePressureBoundary: async (input) => {
        resolved.push(input as unknown as Record<string, unknown>);
        return true;
      },
      autoCompactEnabled: () => options.autoCompact,
      onPressureBoundary: async () => ({ decision: "compact", continuationPayload: "replacement" }),
    });
    await coordinator.start();
    emit?.(event);
    await new Promise((resolve) => setTimeout(resolve, 0));
    coordinator.dispose();
    return resolved;
  }

  test("a boundary for another session is ignored entirely", async () => {
    const resolved = await runBoundary(boundary({ sessionId: "session-b" }), {
      ownerSessionId: "session-a",
      foreground: ["request-a"],
      autoCompact: true,
    });
    expect(resolved).toHaveLength(0);
  });

  test("a boundary for a request this run does not own is ignored", async () => {
    const resolved = await runBoundary(boundary({ requestId: "request-z" }), {
      ownerSessionId: "session-a",
      foreground: ["request-a"],
      autoCompact: true,
    });
    expect(resolved).toHaveLength(0);
  });

  test("its own boundary is answered exactly once, correlated by cycle", async () => {
    const resolved = await runBoundary(boundary(), {
      ownerSessionId: "session-a",
      foreground: ["request-a"],
      autoCompact: true,
    });
    expect(resolved).toHaveLength(1);
    expect(resolved[0]).toMatchObject({
      sessionId: "session-a",
      requestId: "request-a",
      pressureCycleId: "request-a:pressure-1",
    });
  });

  test("a full-transcript boundary compacts rather than killing the turn", async () => {
    // The regression this pins: continuity mode is forced to fullTranscript on
    // every frontier route, and refusing to compact in that mode turned the
    // boundary into a hard stop — so no frontier session ever compacted.
    const resolved = await runBoundary(boundary({ continuityMode: "fullTranscript" }), {
      ownerSessionId: "session-a",
      foreground: ["request-a"],
      autoCompact: true,
    });
    expect(resolved).toHaveLength(1);
    expect(resolved[0]).toMatchObject({ decision: "compact" });
  });

  test("with auto-compact off the turn stops rather than silently continuing", async () => {
    const resolved = await runBoundary(boundary(), {
      ownerSessionId: "session-a",
      foreground: ["request-a"],
      autoCompact: false,
    });
    expect(resolved).toHaveLength(1);
    expect(resolved[0]).toMatchObject({ decision: "stop" });
  });

  test("disposal answers a boundary left in flight instead of stranding the request", async () => {
    const resolved: Array<Record<string, unknown>> = [];
    let emit: ((event: ExecutionEvent) => void) | undefined;
    const coordinator = createLiveRequestPressureCoordinator({
      ownerSessionId: "session-a",
      foregroundRequestIds: new Set(["request-a"]),
      listenTokenCount: async () => () => undefined,
      listenPressureBoundaries: async (handler) => {
        emit = handler;
        return () => undefined;
      },
      resolvePressureBoundary: async (input) => {
        resolved.push(input as unknown as Record<string, unknown>);
        return true;
      },
      autoCompactEnabled: () => true,
      // Never settles: the request is parked at the boundary when the run ends.
      onPressureBoundary: () => new Promise(() => undefined),
    });
    await coordinator.start();
    emit?.(boundary());
    await new Promise((resolve) => setTimeout(resolve, 0));
    coordinator.dispose();
    await new Promise((resolve) => setTimeout(resolve, 0));

    expect(resolved).toHaveLength(1);
    expect(resolved[0]).toMatchObject({ decision: "stop", pressureCycleId: "request-a:pressure-1" });
  });
});
