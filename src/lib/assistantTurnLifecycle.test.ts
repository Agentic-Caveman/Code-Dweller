import { describe, expect, test } from "bun:test";
import type { ChatTimelineMessage } from "../stores/chatHistoryStore";
import {
  rollAttachedAssistantMessages,
  settleAssistantMessage,
  settleAssistantMessageList,
} from "./assistantTurnLifecycle";

function message(
  id: string,
  role: "user" | "assistant",
  content = "",
  status: ChatTimelineMessage["status"] = "ready",
): ChatTimelineMessage {
  return {
    id,
    role,
    content,
    status,
    createdAt: 1,
  };
}

describe("assistant turn lifecycle", () => {
  test("Main and attached workers use the same terminal settlement primitive", () => {
    const main = settleAssistantMessage(
      message("assistant-main", "assistant", "", "streaming"),
      {
        requestId: "req-main",
        content: "Main answer.",
        reasoningContent: "main reasoning",
        status: "ready",
      },
    );
    expect(main).toMatchObject({
      content: "Main answer.",
      reasoningContent: "main reasoning",
      status: "ready",
      requestId: "req-main",
      answerStarted: true,
    });

    const settled = settleAssistantMessageList(
      [message("assistant-a1", "assistant", "", "streaming")],
      "assistant-a1",
      {
        requestId: "req-1",
        content: "Final worker answer.",
        reasoningContent: "reasoning",
        status: "ready",
      },
    );
    expect(settled[0]).toMatchObject({
      id: "assistant-a1",
      content: "Final worker answer.",
      reasoningContent: "reasoning",
      status: "ready",
      requestId: "req-1",
      answerStarted: true,
    });
  });

  test("a rolled continuation is placed after the durable peer message", () => {
    const rolled = rollAttachedAssistantMessages(
      [
        message("assistant-a1", "assistant", "", "streaming"),
        message("message-agent-1", "user", "Peer correction."),
      ],
      {
        requestId: "req-1",
        sessionId: "worker-1",
        hostMessageId: "assistant-a1",
        segmentId: "assistant-a2",
        steerMessageIds: ["message-agent-1"],
      },
      "Work before the correction.",
      "reasoning before",
    );
    expect(rolled.map((entry) => entry.id)).toEqual([
      "assistant-a1",
      "message-agent-1",
      "assistant-a2",
    ]);
    expect(rolled[0]).toMatchObject({
      content: "Work before the correction.",
      status: "ready",
    });
    expect(rolled[2]).toMatchObject({
      status: "streaming",
      requestId: "req-1",
    });
  });

  test("reapplying the same roll repositions instead of duplicating the segment", () => {
    const roll = {
      requestId: "req-1",
      sessionId: "worker-1",
      hostMessageId: "assistant-a1",
      segmentId: "assistant-a2",
      steerMessageIds: ["message-agent-1"],
    };
    const first = rollAttachedAssistantMessages(
      [message("assistant-a1", "assistant", "", "streaming")],
      roll,
      "before",
      "",
    );
    expect(first.map((entry) => entry.id)).toEqual(["assistant-a1", "assistant-a2"]);

    const withLateAnchor = [...first, message("message-agent-1", "user", "Peer correction.")];
    const second = rollAttachedAssistantMessages(withLateAnchor, roll, "before", "");
    expect(second.map((entry) => entry.id)).toEqual([
      "assistant-a1",
      "message-agent-1",
      "assistant-a2",
    ]);
    expect(second.filter((entry) => entry.id === "assistant-a2")).toHaveLength(1);
  });

  test("delayed placement never resurrects a segment that already settled", () => {
    const roll = {
      requestId: "req-1",
      sessionId: "worker-1",
      hostMessageId: "assistant-a1",
      segmentId: "assistant-a2",
      steerMessageIds: ["message-agent-1"],
    };
    const reapplied = rollAttachedAssistantMessages(
      [
        message("assistant-a1", "assistant", "before", "ready"),
        message("message-agent-1", "user", "Peer correction."),
        {
          ...message("assistant-a2", "assistant", "Final answer.", "ready"),
          requestId: "req-1",
          reasoningContent: "done reasoning",
        },
      ],
      roll,
      "before",
      "",
    );
    expect(reapplied[2]).toMatchObject({
      id: "assistant-a2",
      content: "Final answer.",
      reasoningContent: "done reasoning",
      status: "ready",
    });
  });
});
