// ---------------------------------------------------------------------------
// Worker (sub-agent) tool events → chat ToolTimeline correlation regression.
//
// Delegated runs carry agentId and a backend-owned hostMessageId (stamped
// from the task record at plan intake) but no chat requestId. These tests pin
// the accepted Tauri divergence: worker tool calls render on the host chat
// message's ToolTimeline (not Electron-style lanes), and uncorrelated events
// are dropped — never attached to a random message.
// ---------------------------------------------------------------------------

import { afterEach, beforeEach, describe, expect, test } from "bun:test";
import type { ExecutionEvent } from "../src/ipc/executionStream";
import {
  chatHistoryStoreForSessionId,
  resetChatHistoryRegistryForTests,
  type ChatTimelineMessage,
} from "../src/stores/chatHistoryStore";
import { ingestExecutionEvent, resetToolTimelineAssemblerState } from "../src/stores/toolTimelineStore";
import { findToolCall } from "../src/lib/toolTimeline";

const HOST_ID = "assistant-host-1";
const WORKER_SESSION_ID = "worker-host-session";
let chatStore: ReturnType<typeof chatHistoryStoreForSessionId>;

function hostMessage(): ChatTimelineMessage {
  return {
    id: HOST_ID,
    role: "assistant",
    content: "Created an agentic plan with 2 tasks across 1 phase.",
    status: "ready",
    createdAt: 0,
  };
}

function workerStarted(
  toolCallId: string,
  hostMessageId?: string,
  sessionId = WORKER_SESSION_ID,
): ExecutionEvent {
  return {
    type: "toolCallStarted",
    toolCallId,
    toolName: "write_file",
    status: "running",
    agentId: "CODING",
    hostMessageId,
    sessionId,
    targetView: { path: "the_cave/report.html", summary: "Write report.html", activityTitle: "Writing the report" },
    timestamp: "2026-06-10T10:00:00Z",
  };
}

function workerExecuted(
  toolCallId: string,
  hostMessageId?: string,
  sessionId = WORKER_SESSION_ID,
): ExecutionEvent {
  return {
    type: "toolExecuted",
    toolCallId,
    toolName: "write_file",
    ok: true,
    status: "success",
    agentId: "CODING",
    hostMessageId,
    sessionId,
    targetView: { summary: "Wrote report.html" },
    timestamp: "2026-06-10T10:00:02Z",
  };
}

beforeEach(() => {
  resetChatHistoryRegistryForTests();
  resetToolTimelineAssemblerState();
  chatStore = chatHistoryStoreForSessionId(WORKER_SESSION_ID);
  chatStore.setState({
    sessionId: WORKER_SESSION_ID,
    messages: [hostMessage()],
    activeRequestId: null,
    interactionMode: "agentic",
  });
});

afterEach(() => resetChatHistoryRegistryForTests());

describe("worker tool events in chat ToolTimeline", () => {
  test("worker tool call with hostMessageId attaches to the correct chat message", () => {
    ingestExecutionEvent(workerStarted("worker-call-1", HOST_ID));
    ingestExecutionEvent(workerExecuted("worker-call-1", HOST_ID));

    const message = chatStore.getState().messages.find((entry) => entry.id === HOST_ID);
    expect(message?.toolTimeline).toBeDefined();
    const row = findToolCall(message!.toolTimeline!, "worker-call-1");
    expect(row).toBeDefined();
    expect(row!.status).toBe("success");
    expect(row!.correlation.hostMessageId).toBe(HOST_ID);
    expect(row!.target.activityTitle).toBe("Writing the report");
  });

  test("a later event lacking hostMessageId recovers its host via toolCallId", () => {
    ingestExecutionEvent(workerStarted("worker-call-2", HOST_ID));
    // Resolution events may carry only the toolCallId.
    ingestExecutionEvent(workerExecuted("worker-call-2", undefined));

    const message = chatStore.getState().messages.find((entry) => entry.id === HOST_ID);
    const row = findToolCall(message!.toolTimeline!, "worker-call-2");
    expect(row?.status).toBe("success");
  });

  test("an uncorrelated worker event is dropped, never attached to another message", () => {
    ingestExecutionEvent(workerStarted("orphan-call", undefined));

    const message = chatStore.getState().messages.find((entry) => entry.id === HOST_ID);
    expect(message?.toolTimeline).toBeUndefined();
  });

  test("events continue updating the owning session while another session is visible", () => {
    const hiddenHost = hostMessage();
    hiddenHost.id = "assistant-hidden-a";
    const owner = chatHistoryStoreForSessionId("session-a");
    owner.setState({
      sessionId: "session-a",
      messages: [hiddenHost],
    });
    const visible = chatHistoryStoreForSessionId("session-b");
    visible.setState({
      sessionId: "session-b",
      messages: [{ ...hostMessage(), id: "assistant-visible-b" }],
    });

    ingestExecutionEvent(workerStarted("hidden-call", hiddenHost.id, "session-a"));
    ingestExecutionEvent({
      ...workerExecuted("hidden-call", hiddenHost.id, "session-a"),
      sessionId: "session-a",
    });

    expect(visible.getState().messages[0].id).toBe("assistant-visible-b");
    const preserved = owner.getState().messages[0];
    expect(preserved?.toolTimeline).toBeDefined();
    expect(findToolCall(preserved!.toolTimeline!, "hidden-call")?.status).toBe("success");
  });

  test("a simultaneous ordinary surface receives tool rows in its own store", () => {
    const right = chatHistoryStoreForSessionId("dual-session-b");
    right.setState({
      sessionId: "dual-session-b",
      messages: [{ ...hostMessage(), id: "assistant-right" }],
      interactionMode: "caveman",
    });

    ingestExecutionEvent({
      ...workerStarted("dual-call", "assistant-right"),
      sessionId: "dual-session-b",
    });
    ingestExecutionEvent({
      ...workerExecuted("dual-call", "assistant-right"),
      sessionId: "dual-session-b",
    });

    expect(chatStore.getState().messages[0]?.toolTimeline).toBeUndefined();
    expect(findToolCall(right.getState().messages[0]!.toolTimeline!, "dual-call")?.status).toBe("success");
  });
});
