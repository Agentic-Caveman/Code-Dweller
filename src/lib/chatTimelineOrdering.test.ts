import { describe, expect, test } from "bun:test";
import { positionChatTimelineNotices, visibleChatCommandNotice } from "./chatTimelineOrdering";

type Item = { id: string; status: "notice" | "ready" | "streaming"; createdAt: number };
const row = (id: string, createdAt: number, status: Item["status"] = "ready"): Item =>
  ({ id, createdAt, status });

describe("chat timeline command-notice placement", () => {
  test("stop and resume remain beside their original timestamps after later turns are reconciled", () => {
    const saved = [
      row("running-turn", 100, "streaming"),
      row("later-user", 400),
      row("later-answer", 450),
      // Previously appended at the bottom, even though both happened earlier.
      row("stop", 200, "notice"),
      row("resume", 300, "notice"),
    ];
    expect(positionChatTimelineNotices(saved).map(({ id }) => id)).toEqual([
      "running-turn", "stop", "resume", "later-user", "later-answer",
    ]);
    expect(saved.map(({ id }) => id)).toEqual([
      "running-turn", "later-user", "later-answer", "stop", "resume",
    ]);
  });

  test("leaves ordinary turn order untouched, preserving equal-timestamp notice order", () => {
    const entries = [
      row("first", 100), row("second", 90), row("newest", 300),
      row("stop", 200, "notice"), row("resume", 200, "notice"),
    ];
    expect(positionChatTimelineNotices(entries).map(({ id }) => id)).toEqual([
      "first", "second", "stop", "resume", "newest",
    ]);
  });

  test("invalid notice timestamps are not fabricated and ordinary messages are unaffected", () => {
    expect(positionChatTimelineNotices([
      row("user", 100), row("bad", Number.NaN, "notice"),
    ]).map(({ id }) => id)).toEqual(["user", "bad"]);
    expect(positionChatTimelineNotices([row("old", 200), row("new", 100)]).map(({ id }) => id))
      .toEqual(["old", "new"]);
  });

  test("previously displayed stop notices no longer expose internal session IDs", () => {
    const legacy = "Session sess-1794552309525210500 stopped. Cancelled 1 active request(s). Unread messages remain queued; nothing will restart automatically. Use /resume or send a new message to continue.";
    expect(visibleChatCommandNotice(legacy)).toBe(
      "Session stopped. Cancelled 1 active request(s). Unread messages remain queued; nothing will restart automatically. Use /resume or send a new message to continue.",
    );
    expect(visibleChatCommandNotice("Session sess-123 stopped for another reason.")).toBe(
      "Session sess-123 stopped for another reason.",
    );
  });
});
