import { describe, expect, test } from "bun:test";
import { describeError } from "../src/lib/describeError";

describe("describeError", () => {
  test("unwraps Error, string, and Tauri { code, message } rejections", () => {
    expect(describeError(new Error("boom"))).toBe("boom");
    expect(describeError("plain string")).toBe("plain string");
    // Tauri CommandError shape — the case that produced "[object Object]".
    expect(describeError({ code: "MODEL_CONTROL_FAILED", message: "no audio captured" })).toBe(
      "no audio captured",
    );
    expect(describeError({ error: "engine not installed" })).toBe("engine not installed");
  });

  test("never returns [object Object] for a messageless object", () => {
    expect(describeError({ foo: 1 })).toBe('{"foo":1}');
    expect(describeError({})).not.toBe("[object Object]");
  });
});
