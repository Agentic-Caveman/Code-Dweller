import { describe, expect, test } from "bun:test";
import { createChatHistoryStore, registerChatHistoryStore } from "./chatHistoryStore";
import { ingestExecutionEvent } from "./toolTimelineStore";
import { normalizeToolTimeline } from "../lib/toolTimeline";

describe("runtime interventions appear in the owned assistant timeline", () => {
  test("nudge and stop events persist with their message and exact cause", () => {
    const sessionId = "runtime-nudge-session";
    const requestId = "runtime-nudge-request";
    const assistantId = "runtime-nudge-assistant";
    const store = createChatHistoryStore();
    registerChatHistoryStore(store, sessionId);
    store.setState({
      sessionId,
      messages: [{ id: assistantId, role: "assistant", content: "", status: "ready", createdAt: Date.now() } as never],
      liveRuns: { [sessionId]: { sessionId, requestId, assistantMessageId: assistantId } },
    });

    const nudge = {
      type: "toolRetrievalRedundancyNudge", eventId: "nudge-1", sessionId, requestId,
      message: "These results seem redundant", toolNames: ["read_file_range"], streakLength: 3,
      reason: "overlapping_retrieval",
      triggers: [{ toolCallId: "read-3", toolName: "read_file_range", ranges: [{ path: "src/main.rs", startLine: 120, endLine: 137 }] }],
    };
    ingestExecutionEvent(nudge);
    ingestExecutionEvent(nudge); // duplicated event must not create another row
    ingestExecutionEvent({ type: "toolLoopIntervention", eventId: "reason-1", sessionId, requestId,
      kind: "reasoning_or_output_loop", detector: "thinking_repeat",
      message: "The previous reasoning repeated; change approach." });
    ingestExecutionEvent({ type: "toolLoopIntervention", eventId: "stop-1", sessionId, requestId,
      interventionKind: "terminal_tool_loop", reason: "tool_loop_no_progress",
      message: "Code Dweller stopped this turn after four no-progress rounds." });

    const entries = store.getState().messages.find((message) => message.id === assistantId)?.toolTimeline?.items ?? [];
    expect(entries).toHaveLength(3);
    expect(entries[0]).toMatchObject({ kind: "runtimeIntervention", category: "nudge", message: "These results seem redundant" });
    expect(entries[0]).toMatchObject({ reason: nudge.reason, triggers: nudge.triggers });
    expect(entries[1]).toMatchObject({ kind: "runtimeIntervention", category: "reasoning", reason: "thinking_repeat" });
    expect(entries[2]).toMatchObject({ kind: "runtimeIntervention", category: "stop", reason: "tool_loop_no_progress" });
    const restored = normalizeToolTimeline(JSON.parse(JSON.stringify(store.getState().messages[0].toolTimeline)))?.items;
    expect(restored).toHaveLength(3);
    expect(restored?.[0]).toMatchObject({ triggers: nudge.triggers });
  });
});

describe("captured browser evidence", () => {
  test("adds one durable image asset reference to its owning assistant turn", () => {
    const sessionId = "capture-session";
    const requestId = "capture-request";
    const assistantId = "capture-assistant";
    const store = createChatHistoryStore();
    registerChatHistoryStore(store, sessionId);
    store.setState({
      sessionId,
      messages: [{ id: assistantId, role: "assistant", content: "", status: "ready", createdAt: Date.now() } as never],
      liveRuns: { [sessionId]: { sessionId, requestId, assistantMessageId: assistantId } },
    });
    const screenshot = {
      type: "browserScreenshotCaptured", sessionId, requestId,
      assetId: "image-1", sha256: "abcd1234", width: 800, height: 600,
      url: "https://example.com/page", timestamp: "2026-10-25T16:00:00-04:00",
      toolName: "browser_screenshot",
    };
    ingestExecutionEvent(screenshot);
    ingestExecutionEvent(screenshot);
    const items = store.getState().messages.find((message) => message.id === assistantId)?.toolTimeline?.items ?? [];
    expect(items).toHaveLength(1);
    expect(items[0]).toMatchObject({
      kind: "browserCapture", sessionId, assetId: "image-1", sha256: "abcd1234",
      width: 800, height: 600, url: "https://example.com/page",
    });
    // Serialized chat contains an asset ID and integrity hash, never base64.
    const serialized = JSON.stringify(store.getState().messages[0].toolTimeline);
    expect(serialized).not.toContain("pngBase64");
    const restored = normalizeToolTimeline(JSON.parse(serialized));
    expect(restored?.items[0]).toMatchObject({ kind: "browserCapture", assetId: "image-1" });
  });
});
