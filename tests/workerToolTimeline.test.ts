// ---------------------------------------------------------------------------
// Worker (sub-agent) tool events → chat ToolTimeline correlation regression.
//
// Worker runs carry taskId/agentId and a backend-owned hostMessageId (stamped
// from the task record at plan intake) but no chat requestId. These tests pin
// the accepted Tauri divergence: worker tool calls render on the host chat
// message's ToolTimeline (not Electron-style lanes), and uncorrelated events
// are dropped — never attached to a random message.
// ---------------------------------------------------------------------------

import { beforeEach, describe, expect, test } from "bun:test";
import type { ExecutionEvent } from "../src/ipc/executionStream";
import { useChatHistoryStore, type ChatTimelineMessage } from "../src/stores/chatHistoryStore";
import { ingestExecutionEvent, resetToolTimelineAssemblerState } from "../src/stores/toolTimelineStore";
import { findToolCall } from "../src/lib/toolTimeline";

const HOST_ID = "assistant-host-1";

function hostMessage(): ChatTimelineMessage {
  return {
    id: HOST_ID,
    role: "assistant",
    content: "Created an agentic plan with 2 tasks across 1 phase.",
    status: "ready",
    createdAt: 0,
  };
}

function workerStarted(toolCallId: string, hostMessageId?: string): ExecutionEvent {
  return {
    type: "toolCallStarted",
    toolCallId,
    toolName: "write_file",
    status: "running",
    taskId: "task-sub-1",
    agentId: "CODING",
    hostMessageId,
    targetView: { path: "the_cave/report.html", summary: "Write report.html" },
    timestamp: "2026-06-10T10:00:00Z",
  };
}

function workerExecuted(toolCallId: string, hostMessageId?: string): ExecutionEvent {
  return {
    type: "toolExecuted",
    toolCallId,
    toolName: "write_file",
    ok: true,
    status: "success",
    taskId: "task-sub-1",
    agentId: "CODING",
    hostMessageId,
    targetView: { summary: "Wrote report.html" },
    timestamp: "2026-06-10T10:00:02Z",
  };
}

beforeEach(() => {
  resetToolTimelineAssemblerState();
  useChatHistoryStore.setState({
    messages: [hostMessage()],
    activeRequestId: null,
    interactionMode: "agentic",
  });
});

describe("worker tool events in chat ToolTimeline", () => {
  test("worker tool call with hostMessageId attaches to the correct chat message", () => {
    ingestExecutionEvent(workerStarted("worker-call-1", HOST_ID));
    ingestExecutionEvent(workerExecuted("worker-call-1", HOST_ID));

    const message = useChatHistoryStore.getState().messages.find((entry) => entry.id === HOST_ID);
    expect(message?.toolTimeline).toBeDefined();
    const row = findToolCall(message!.toolTimeline!, "worker-call-1");
    expect(row).toBeDefined();
    expect(row!.status).toBe("success");
    expect(row!.correlation.hostMessageId).toBe(HOST_ID);
    expect(row!.correlation.taskId).toBe("task-sub-1");
  });

  test("a later event lacking hostMessageId recovers its host via toolCallId", () => {
    ingestExecutionEvent(workerStarted("worker-call-2", HOST_ID));
    // Resolution events may carry only the toolCallId.
    ingestExecutionEvent(workerExecuted("worker-call-2", undefined));

    const message = useChatHistoryStore.getState().messages.find((entry) => entry.id === HOST_ID);
    const row = findToolCall(message!.toolTimeline!, "worker-call-2");
    expect(row?.status).toBe("success");
  });

  test("an uncorrelated worker event is dropped, never attached to another message", () => {
    ingestExecutionEvent(workerStarted("orphan-call", undefined));

    const message = useChatHistoryStore.getState().messages.find((entry) => entry.id === HOST_ID);
    expect(message?.toolTimeline).toBeUndefined();
  });
});
