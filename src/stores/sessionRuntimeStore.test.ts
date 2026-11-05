import { describe, expect, test } from "bun:test";
import {
  applySessionRuntimeEvent,
  canStartForegroundRequest,
  emptySessionRuntimeState,
  foregroundRequestForSession,
  type SessionRuntimeEvent,
} from "./sessionRuntimeStore";

const event = (
  sessionId: string,
  requestId: string,
  status: SessionRuntimeEvent["status"],
  background = false,
): SessionRuntimeEvent => ({ sessionId, requestId, status, background });

describe("session runtime projection", () => {
  test("keeps simultaneous foreground sessions independent", () => {
    let state = emptySessionRuntimeState();
    state = applySessionRuntimeEvent(state, event("session-a", "request-a", "streaming"));
    state = applySessionRuntimeEvent(state, event("session-b", "request-b", "streaming"));

    expect(state.bySession["session-a"].foregroundRequestId).toBe("request-a");
    expect(state.bySession["session-b"].foregroundRequestId).toBe("request-b");
  });

  test("ignores a terminal event for the wrong request in the same session", () => {
    let state = applySessionRuntimeEvent(
      emptySessionRuntimeState(),
      event("session-a", "request-a", "streaming"),
    );
    state = applySessionRuntimeEvent(state, event("session-a", "stale", "idle"));

    expect(state.bySession["session-a"].status).toBe("streaming");
    expect(state.bySession["session-a"].foregroundRequestId).toBe("request-a");
  });

  test("background work does not alter foreground status", () => {
    let state = applySessionRuntimeEvent(
      emptySessionRuntimeState(),
      event("session-a", "request-a", "streaming"),
    );
    state = applySessionRuntimeEvent(state, event("session-a", "background-a", "streaming", true));

    expect(state.bySession["session-a"].foregroundRequestId).toBe("request-a");
    expect(state.bySession["session-a"].backgroundRuns["background-a"].status).toBe("streaming");
  });

  test("a displayed-session change is a selector and cannot retarget owner state", () => {
    let state = applySessionRuntimeEvent(
      emptySessionRuntimeState(),
      event("session-a", "request-a", "streaming"),
    );
    state = { ...state, displayedSessionId: "session-b" };
    state = applySessionRuntimeEvent(state, event("session-a", "request-a", "finalizing"));

    expect(state.displayedSessionId).toBe("session-b");
    expect(state.bySession["session-a"].status).toBe("finalizing");
  });

  test("inactive clears only the matching foreground request", () => {
    let state = applySessionRuntimeEvent(
      emptySessionRuntimeState(),
      event("session-a", "request-a", "streaming"),
    );
    state = applySessionRuntimeEvent(state, event("session-a", "request-a", "idle"));

    expect(state.bySession["session-a"].foregroundRequestId).toBeNull();
    expect(state.bySession["session-a"].status).toBe("idle");
  });

  test("a running session does not block a different session", () => {
    let state = applySessionRuntimeEvent(
      emptySessionRuntimeState(),
      event("session-a", "request-a", "streaming"),
    );

    expect(foregroundRequestForSession(state, "session-a")).toBe("request-a");
    expect(canStartForegroundRequest(state, "session-a")).toBe(false);
    expect(canStartForegroundRequest(state, "session-b")).toBe(true);
  });
});
