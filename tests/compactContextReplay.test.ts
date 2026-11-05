import { describe, expect, test } from "bun:test";
import {
  buildPayloadMessages,
  compactTimelineBoundaryMessageCount,
  type ChatTimelineMessage,
} from "../src/stores/chatHistoryStore";

function message(id: string, role: "user" | "assistant", content: string): ChatTimelineMessage {
  return {
    id,
    role,
    content,
    status: "ready",
    createdAt: Date.now(),
  } as ChatTimelineMessage;
}

describe("compacted context replay", () => {
  const transcript = [
    message("u-old", "user", "old user context"),
    message("a-old", "assistant", "old assistant context"),
    message("u-tail", "user", "retained user tail"),
    message("a-tail", "assistant", "retained assistant tail"),
    message("u-new", "user", "new request"),
  ];

  test("maps the compactor raw-tail id back to the timeline boundary", () => {
    expect(compactTimelineBoundaryMessageCount(transcript, "u-tail")).toBe(2);
    expect(compactTimelineBoundaryMessageCount(transcript, "a-old:native:4")).toBe(1);
    expect(compactTimelineBoundaryMessageCount(transcript, "missing")).toBeNull();
  });

  test("later turns do not resurrect transcript before the compacted raw tail", () => {
    const payload = buildPayloadMessages("system", transcript, false, {
      compactBoundaryMessageCount: 2,
    });
    const serialized = JSON.stringify(payload);
    expect(serialized).toContain("system");
    expect(serialized).toContain("retained user tail");
    expect(serialized).toContain("retained assistant tail");
    expect(serialized).toContain("new request");
    expect(serialized).not.toContain("old user context");
    expect(serialized).not.toContain("old assistant context");
  });
});
