import { describe, expect, test } from "bun:test";
import { backgroundTaskForRoute, routeForAttention } from "./attentionRouting";
import type { AttentionRecord } from "../ipc/sessionAttention";

function record(owner: AttentionRecord["owner"]): AttentionRecord {
  return {
    attentionId: "permission-required:toolperm-1",
    owner,
    kind: "permissionRequired",
    title: "CODING 2 needs approval",
    bodyPreview: "Tool 'search_files' is waiting for approval.",
    targetPanel: "agents",
    createdAt: "2026-08-28T00:00:00Z",
  };
}

describe("attention routing (B2)", () => {
  test("a background completion routes to the owner-scoped task output", () => {
    const route = routeForAttention({
      ...record({
        sessionId: "sess-owner",
        requestId: "request-owner",
        runId: null,
        subagentId: null,
      }),
      attentionId: "background-job:job-42",
      targetPanel: "chat",
    });
    expect(route).toEqual({
      kind: "backgroundTask",
      sessionId: "sess-owner",
      jobId: "job-42",
      requestId: "request-owner",
    });
    expect(backgroundTaskForRoute(route, [
      { sessionId: "other-session", jobId: "job-42", handle: "wrong-handle", requestId: "request-owner" },
      { sessionId: "sess-owner", jobId: "job-42", handle: "cmd-exact", requestId: "request-owner" },
    ])?.handle).toBe("cmd-exact");
  });

  test("a run-owned record routes to the run surface, never to loadSessionById", () => {
    const route = routeForAttention(
      record({
        sessionId: "sess-run-2",
        projectId: null,
        requestId: null,
        runId: "sess-run-2",
        subagentId: "sess-run-2",
        serverId: null,
        parentSessionId: "sess-caveman",
      }),
    );
    expect(route).toEqual({
      kind: "runSurface",
      parentSessionId: "sess-caveman",
      runId: "sess-run-2",
    });
    expect(route.kind === "runSurface" && route.sessionId).toBeUndefined();
  });

  test("a run-owned record routes by subagentId when runId is absent", () => {
    const route = routeForAttention(
      record({
        sessionId: "sess-run-2",
        runId: null,
        subagentId: "sess-run-2",
        parentSessionId: "sess-caveman",
      }),
    );
    expect(route.kind).toBe("runSurface");
  });

  test("a legacy record without parentSessionId falls back to the chat route", () => {
    const route = routeForAttention(
      record({
        sessionId: "sess-run-2",
        runId: "toolperm-1",
        subagentId: null,
      }),
    );
    expect(route).toEqual({ kind: "chat", sessionId: "sess-run-2" });
  });

  test("a non-run record routes to chat", () => {
    const route = routeForAttention(
      record({
        sessionId: "sess-plain",
        runId: null,
        subagentId: null,
        parentSessionId: null,
      }),
    );
    expect(route).toEqual({ kind: "chat", sessionId: "sess-plain" });
  });

  test("a run id without a parent is not enough to claim the run surface", () => {
    const route = routeForAttention(
      record({
        sessionId: "sess-run-2",
        runId: "sess-run-2",
        parentSessionId: "  ",
      }),
    );
    expect(route.kind).toBe("chat");
  });
});
