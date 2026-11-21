import { describe, expect, test } from "bun:test";
import { shouldNotifyAttention } from "./attentionNotificationPolicy";
import type { AttentionRecord } from "../ipc/sessionAttention";

const record = (kind: AttentionRecord["kind"]): AttentionRecord => ({
  attentionId: "attention-a",
  owner: { sessionId: "session-a" },
  kind,
  title: "Action",
  bodyPreview: "Description",
  createdAt: "2026-10-18T00:00:00Z",
});

describe("human-action notification policy", () => {
  test("never pops for normal completion, error, or routine waiting", () => {
    for (const kind of ["workCompleted", "workFailed", "workWaiting"] as const) {
      expect(shouldNotifyAttention(record(kind), false)).toBe(false);
    }
  });
  test("permission and explicit ask_user requests notify only outside open workspaces", () => {
    const permission = record("permissionRequired");
    const question = { ...record("workWaiting"), targetPanel: "ask_user" };
    expect(shouldNotifyAttention(permission, false)).toBe(true);
    expect(shouldNotifyAttention(question, false)).toBe(true);
    expect(shouldNotifyAttention(permission, true)).toBe(false);
    expect(shouldNotifyAttention(question, true)).toBe(false);
    expect(shouldNotifyAttention({ ...permission, readAt: "2026-10-18T00:01:00Z" }, false)).toBe(false);
  });
});
