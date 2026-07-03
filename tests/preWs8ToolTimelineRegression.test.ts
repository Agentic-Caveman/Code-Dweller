import { describe, expect, test } from "bun:test";
import { STATUS_META } from "../src/components/chat/ToolTimelineBlock";
import {
  applyToolEvent,
  createTimeline,
  normalizeExecutionEvent,
  normalizeToolTimeline,
  type ToolTimeline,
} from "../src/lib/toolTimeline";

describe("pre-WS8 tool timeline regressions", () => {
  test("normalizes legacy execution_failed events to failed with renderer metadata", () => {
    const event = normalizeExecutionEvent({
      type: "toolExecuted",
      toolCallId: "call-1",
      toolName: "run_command",
      status: "execution_failed",
      ok: false,
      hostMessageId: "assistant-1",
      targetView: { summary: "Ran command" },
    });

    expect(event?.kind).toBe("executed");
    const timeline = applyToolEvent(
      createTimeline({ messageId: "assistant-1", source: "chat" }),
      event!,
    );
    const group = timeline.items.find((item) => item.kind === "toolGroup");
    expect(group?.kind).toBe("toolGroup");
    expect(group?.tools[0].status).toBe("failed");
    expect(STATUS_META.failed.label).toBe("execution failed");
    expect(STATUS_META.failed.Icon).toBeTruthy();
  });

  test("normalizes legacy persisted timelines and drops only invalid tool rows", () => {
    const restored = normalizeToolTimeline({
      schemaVersion: 1,
      host: { messageId: "assistant-1", source: "chat" },
      items: [
        { kind: "progress", id: "p1", content: "Started." },
        {
          kind: "toolGroup",
          id: "g1",
          title: "Tools",
          tools: [
            {
              toolCallId: "call-1",
              toolName: "run_command",
              status: "execution_failed",
              target: { summary: "Ran command" },
              correlation: { toolCallId: "call-1" },
            },
            {
              toolCallId: "call-2",
              toolName: "run_command",
              status: "not_a_real_status",
              target: { summary: "Ran command" },
              correlation: { toolCallId: "call-2" },
            },
          ],
        },
      ],
    }) as ToolTimeline;

    expect(restored.items).toHaveLength(2);
    const group = restored.items[1];
    expect(group.kind).toBe("toolGroup");
    if (group.kind === "toolGroup") {
      expect(group.tools).toHaveLength(1);
      expect(group.tools[0].status).toBe("failed");
    }
  });
});
