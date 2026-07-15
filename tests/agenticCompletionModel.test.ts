import { describe, expect, test } from "bun:test";
import { appendAgenticCompletionMessage } from "../src/lib/agenticCompletionModel";
import type { ChatTimelineMessage } from "../src/stores/chatHistoryStore";

const host: ChatTimelineMessage = {
  id: "assistant-plan-1",
  role: "assistant",
  content: "Created an agentic plan.",
  status: "ready",
  createdAt: 1,
};

describe("appendAgenticCompletionMessage", () => {
  test("appends a normal assistant answer to the transcript that owns the plan", () => {
    const result = appendAgenticCompletionMessage([host], {
      taskId: "task-parent-1",
      hostMessageId: host.id,
      content: "  Work finished.  ",
      createId: () => "assistant-final-1",
      now: () => 2,
    });

    expect(result.messageId).toBe("assistant-final-1");
    expect(result.messages.at(-1)).toMatchObject({
      role: "assistant",
      status: "ready",
      content: "Work finished.",
      requestId: "agentic-parent-task-parent-1",
    });
  });

  test("does not duplicate replayed completion events or append them to another session", () => {
    const first = appendAgenticCompletionMessage([host], {
      taskId: "task-parent-1",
      hostMessageId: host.id,
      content: "Work finished.",
      createId: () => "assistant-final-1",
    });
    const duplicate = appendAgenticCompletionMessage(first.messages, {
      taskId: "task-parent-1",
      hostMessageId: host.id,
      content: "Work finished again.",
      createId: () => "assistant-final-2",
    });
    const otherSession = appendAgenticCompletionMessage([], {
      taskId: "task-parent-2",
      hostMessageId: host.id,
      content: "Wrong session.",
      createId: () => "assistant-final-3",
    });

    expect(duplicate.messageId).toBeNull();
    expect(duplicate.messages).toBe(first.messages);
    expect(otherSession).toEqual({ messages: [], messageId: null });
  });
});
