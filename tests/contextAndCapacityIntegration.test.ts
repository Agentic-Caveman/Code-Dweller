import { describe, expect, test } from "bun:test";
import {
  tokenCountPayloadBelongsToRun,
  tokenCountPayloadBelongsToSession,
} from "../src/stores/liveRequestPressure";
import { modelVisibleContextTokens, resolveContextProjection } from "../src/components/chat/contextOccupancy";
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
