import { describe, expect, test } from "vitest";
import type { ModelSwitchProvenance } from "../ipc/executionStream";
import { modelSwitchInsertionIndex } from "./modelSwitchTimeline";

const message = (role: string, createdAt: number, requestId?: string) =>
  ({ kind: "message" as const, message: { role, createdAt, requestId } });
const switchAt = (timestamp: string, requestId?: string): ModelSwitchProvenance => ({
  type: "modelSwitched", sessionId: "sess-example", timestamp, requestId,
  fromModelId: "gpt-6-luna", toModelId: "swift-27b",
});

describe("durable chat model switch placement", () => {
  test("inserts before the assistant turn that owns the switch, even when created earlier", () => {
    const user = message("user", Date.parse("2026-11-11T04:52:28.856-05:00"));
    const assistant = message("assistant", Date.parse("2026-11-11T04:52:29.204-05:00"), "chat-turn");
    const record = switchAt("2026-11-11T04:52:29.209-05:00", "chat-turn");
    const entries = [user, assistant];
    expect(modelSwitchInsertionIndex(entries, record)).toBe(1);
    const result: Array<(typeof entries)[number] | { kind: "modelSwitch"; record: ModelSwitchProvenance }> = [...entries];
    result.splice(modelSwitchInsertionIndex(result, record), 0, { kind: "modelSwitch", record });
    expect(result.map((entry) => entry.kind)).toEqual(["message", "modelSwitch", "message"]);
  });

  test("preserves multiple switches in their original order inside one turn", () => {
    const entries: Array<
      ReturnType<typeof message> | { kind: "modelSwitch"; record: ModelSwitchProvenance }
    > = [
      message("user", 1000),
      message("assistant", 1010, "turn-1"),
      message("user", 2000),
      message("assistant", 2010, "turn-2"),
    ];
    const first = switchAt("2026-11-11T04:52:29.209-05:00", "turn-1");
    const second = switchAt("2026-11-11T04:52:30.209-05:00", "turn-1");
    const another = switchAt("2026-11-11T04:52:31.209-05:00", "turn-2");
    for (const record of [first, second, another]) {
      entries.splice(modelSwitchInsertionIndex(entries, record), 0, { kind: "modelSwitch", record });
    }
    expect(entries.map((entry) => entry.kind === "modelSwitch" ? entry.record : entry.message.requestId)).toEqual([
      undefined, first, second, "turn-1", undefined, another, "turn-2",
    ]);
  });

  test("unassociated events retain timestamp-based placement between turns", () => {
    const entries = [
      message("user", 1000), message("assistant", 1200, "a"),
      message("user", 2000), message("assistant", 2100, "b"),
    ];
    const record = switchAt("1970-01-01T00:00:01.500Z");
    expect(modelSwitchInsertionIndex(entries, record)).toBe(2);
    expect(modelSwitchInsertionIndex(entries, switchAt("invalid"))).toBe(4);
  });
});
