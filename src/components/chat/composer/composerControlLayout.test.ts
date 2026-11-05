import { describe, expect, test } from "bun:test";
import { modeForWidth } from "./composerControlLayout";

describe("composer control layout", () => {
  test("uses the approved center-stage breakpoints", () => {
    expect(modeForWidth(720)).toBe("full");
    expect(modeForWidth(560)).toBe("compact");
    expect(modeForWidth(420)).toBe("tight");
  });
});
