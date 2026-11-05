import { afterEach, describe, expect, test, beforeEach } from "bun:test";
import {
  submitOrdered,
  resetTimelineSequencer,
  flushTimelineRun,
} from "../src/lib/timelineSequencer";
import {
  applyRawEvent,
  createTimeline,
  findToolCall,
  progressItems,
  type ToolTimelineHost,
} from "../src/lib/toolTimeline";
import type { ExecutionEvent } from "../src/ipc/executionStream";
import {
  chatHistoryStoreForSessionId,
  resetChatHistoryRegistryForTests,
} from "../src/stores/chatHistoryStore";
import { useStreamingMessageStore } from "../src/stores/streamingMessageStore";
import {
  ingestExecutionEvent,
  resetToolTimelineAssemblerState,
} from "../src/stores/toolTimelineStore";

beforeEach(() => {
  resetTimelineSequencer();
  resetToolTimelineAssemblerState();
  useStreamingMessageStore.getState().clearStream();
});

afterEach(() => resetChatHistoryRegistryForTests());

// --- 3. processes by seq, not arrival order --------------------------------

describe("timelineSequencer orders by seq", () => {
  test("out-of-order arrivals run in seq order", () => {
    const order: string[] = [];
    submitOrdered("run", 3, () => order.push("c"));
    submitOrdered("run", 1, () => order.push("a"));
    expect(order).toEqual(["a"]); // seq 3 is still waiting for seq 2.
    submitOrdered("run", 2, () => order.push("b"));
    expect(order).toEqual(["a", "b", "c"]);
  });

  test("contiguous in-order arrivals run immediately", () => {
    const order: number[] = [];
    submitOrdered("run", 1, () => order.push(1));
    submitOrdered("run", 2, () => order.push(2));
    submitOrdered("run", 3, () => order.push(3));
    expect(order).toEqual([1, 2, 3]);
  });

  test("unstamped (undefined seq) runs immediately", () => {
    const order: string[] = [];
    submitOrdered("run", undefined, () => order.push("now"));
    expect(order).toEqual(["now"]);
  });

  test("separate runs are independent", () => {
    const order: string[] = [];
    submitOrdered("A", 2, () => order.push("A2"));
    submitOrdered("B", 1, () => order.push("B1"));
    submitOrdered("A", 1, () => order.push("A1"));
    expect(order).toEqual(["B1", "A1", "A2"]);
  });

  test("flushTimelineRun releases a stuck trailing event past a permanent gap", () => {
    const order: string[] = [];
    submitOrdered("run", 1, () => order.push("1"));
    submitOrdered("run", 3, () => order.push("3")); // seq 2 never arrives
    expect(order).toEqual(["1"]);
    flushTimelineRun("run");
    expect(order).toEqual(["1", "3"]);
  });
});

// --- 4. pre-tool prose cannot arrive after ToolCallStarted and miss flush ---

describe("PROOF 4: pre-tool prose cannot miss the flush under cross-channel reordering", () => {
  test("ToolCallStarted delivered BEFORE its preceding content still flushes the prose", () => {
    const hostId = "assistant-order-1";
    const runId = "order-req-1";
    const prose = "Let me check the directory first.";
    const chatStore = chatHistoryStoreForSessionId(hostId);
    useStreamingMessageStore.getState().startStream(hostId);
    chatStore.setState({
      messages: [{ id: hostId, role: "assistant", content: "", status: "streaming", createdAt: 1 }],
      interactionMode: "caveman",
    });

    const toolEvent: ExecutionEvent = {
      type: "toolCallStarted",
      toolCallId: "order-call-1",
      toolName: "list_directory",
      status: "pending",
      requestId: runId,
      hostMessageId: hostId,
      seq: 2,
      targetView: { path: "E:\\src", summary: "List E:\\src" },
    };

    // Tool event (seq 2) arrives FIRST on its channel.
    submitOrdered(runId, toolEvent.seq as number, () => ingestExecutionEvent(toolEvent));
    // Held by the sequencer — nothing applied yet, so the row does not exist and
    // the prose has not yet been (incorrectly) skipped.
    expect(chatStore.getState().messages[0].toolTimeline).toBeUndefined();

    // The preceding content token (seq 1) arrives second — mirrors appendToken.
    submitOrdered(runId, 1, () => useStreamingMessageStore.getState().appendContent(prose));

    // Now both have run in seq order: content first, THEN the tool flush.
    const timeline = chatStore.getState().messages[0].toolTimeline!;
    expect(timeline.items[0].kind).toBe("progress");
    expect(progressItems(timeline)[0].content).toBe(prose);
    expect(findToolCall(timeline, "order-call-1")!.status).toBe("pending");
  });
});

// --- 5. terminal state cannot be overwritten by stale earlier lifecycle ----

const HOST: ToolTimelineHost = { messageId: "m1", source: "chat", requestId: "r1" };

describe("PROOF 5: stale lower-seq events cannot overwrite a terminal row", () => {
  test("stale authoritative toolExecuted(failed) cannot override seq-newer denied", () => {
    let t = createTimeline(HOST);
    t = applyRawEvent(t, {
      type: "toolCallStarted",
      toolCallId: "sg-1",
      toolName: "read_file",
      status: "pending",
      seq: 1,
      targetView: { summary: "Read" },
    });
    t = applyRawEvent(t, {
      type: "permissionRequested",
      toolCallId: "sg-1",
      actionClass: "action:read-file",
      seq: 2,
      targetView: { summary: "Read" },
    });
    t = applyRawEvent(t, { type: "toolExecutionDenied", toolCallId: "sg-1", seq: 3 });
    expect(findToolCall(t, "sg-1")!.status).toBe("denied");

    // A STALE toolExecuted (authoritative, but seq 2 < 3) arrives late.
    t = applyRawEvent(t, {
      type: "toolExecuted",
      toolCallId: "sg-1",
      toolName: "read_file",
      ok: false,
      status: "failed",
      seq: 2,
      targetView: { summary: "Read" },
    });
    // The seq guard rejected it — terminal denied preserved.
    expect(findToolCall(t, "sg-1")!.status).toBe("denied");
  });

  test("a stale resumed cannot revive a cancelled row", () => {
    let t = createTimeline(HOST);
    t = applyRawEvent(t, {
      type: "toolCallStarted",
      toolCallId: "sg-2",
      toolName: "read_file",
      status: "pending",
      seq: 1,
      targetView: { summary: "Read" },
    });
    t = applyRawEvent(t, { type: "permissionTimedOut", toolCallId: "sg-2", seq: 5 });
    expect(findToolCall(t, "sg-2")!.status).toBe("cancelled");
    // stale resumed (seq 3 < 5)
    t = applyRawEvent(t, { type: "toolExecutionResumed", toolCallId: "sg-2", seq: 3 });
    expect(findToolCall(t, "sg-2")!.status).toBe("cancelled");
  });

  test("in-order higher-seq events still apply normally (guard is not over-broad)", () => {
    let t = createTimeline(HOST);
    t = applyRawEvent(t, {
      type: "toolCallStarted",
      toolCallId: "sg-3",
      toolName: "read_file",
      status: "pending",
      seq: 1,
      targetView: { summary: "Read" },
    });
    t = applyRawEvent(t, { type: "toolExecutionResumed", toolCallId: "sg-3", seq: 2 });
    expect(findToolCall(t, "sg-3")!.status).toBe("running");
    t = applyRawEvent(t, {
      type: "toolExecuted",
      toolCallId: "sg-3",
      toolName: "read_file",
      ok: true,
      status: "success",
      seq: 3,
      targetView: { summary: "Read" },
    });
    expect(findToolCall(t, "sg-3")!.status).toBe("success");
  });
});
