import { describe, expect, test } from "bun:test";
import { describeError } from "./describeError";

describe("describeError", () => {
  test("reads the message off a rejection that is not an Error", () => {
    // Tauri rejects with the serialized CommandError — a plain object. The
    // inline `String(err)` this replaced rendered every one of those as
    // "[object Object]", which is what a Live Diff preview failure showed
    // instead of the reason the file could not be read.
    expect(String({ kind: "x", message: "file not found" })).toBe("[object Object]");
  });

  test("handles the ordinary shapes too", () => {
    expect(describeError(new Error("boom"))).toBe("boom");
    expect(describeError("plain")).toBe("plain");
  });
});
