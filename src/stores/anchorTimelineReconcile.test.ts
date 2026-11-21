import { describe, expect, test, vi } from "vitest";

const durable = vi.hoisted(() => ({
  session: null as null | Record<string, unknown>,
  anchors: [] as Record<string, unknown>[],
  anchorReads: 0,
}));

vi.mock("@tauri-apps/api/core", () => ({
  invoke: async (command: string) => {
    if (command === "load_session") return durable.session;
    if (command === "segment_anchors_for_session") {
      durable.anchorReads += 1;
      return durable.anchors;
    }
    return [];
  },
}));

import { createChatHistoryStore } from "./chatHistoryStore";

describe("reconcileSession durable anchor recovery", () => {
  test("a mounted worker restores anchored timeline evidence after a restart and repeated reconcile", async () => {
    const start = Date.UTC(2026, 10, 13, 3, 40);
    const run = "run-multi-segment";
    const sessionId = "sess-recover-anchors";
    const messages = [
      { id: `run-turn:${run}`, role: "assistant", content: "", status: "stopped", createdAt: start },
      { id: "assistant-render-two", role: "assistant", requestId: run,
        content: "", status: "stopped", createdAt: start + 120_000 },
    ];
    durable.session = {
      sessionId, revision: 1, updatedAt: "2026-11-13T04:05:00Z",
      messages, interactionMode: "code", workspaceRoot: null,
    };
    durable.anchors = [
      { anchorId: "anchor-before", sessionId, requestId: run, runId: run, route: "subscription",
        createdAt: new Date(start + 60_000).toISOString(), segmentIndex: 1,
        toolCallCount: 1, evidenceRefCount: 1, contextPressureAtCreation: 81,
        triggerReason: "frontier_tool_call_compaction", validationStatus: "valid" },
      { anchorId: "anchor-after", sessionId, requestId: run, runId: run, route: "subscription",
        createdAt: new Date(start + 180_000).toISOString(), segmentIndex: 2,
        toolCallCount: 2, evidenceRefCount: 2, contextPressureAtCreation: 81,
        triggerReason: "frontier_tool_call_compaction", validationStatus: "valid" },
    ];
    durable.anchorReads = 0;
    const store = createChatHistoryStore();
    store.setState({ sessionId, sessionRevision: 0, messages: messages as never });
    await store.getState().reconcileSession(sessionId);
    await store.getState().reconcileSession(sessionId);
    const actual = store.getState().messages.map((message) => message.toolTimeline?.items
      .filter((item) => item.kind === "anchor")
      .map((item) => item.kind === "anchor" && item.anchor.anchorId) ?? []);
    expect(actual).toEqual([["anchor-before"], ["anchor-after"]]);
    expect(durable.anchorReads).toBe(2);
  });
});
