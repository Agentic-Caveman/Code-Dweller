import { describe, expect, it } from "vitest";
import { containedFrameRect } from "./containedFrameGeometry";

describe("containedFrameRect", () => {
  it("letterboxes a wide viewer region without stretching it", () => {
    expect(containedFrameRect(1200, 900, 1600, 800)).toEqual({
      left: 0, top: 150, width: 1200, height: 600,
    });
  });

  it("pillarboxes a tall region at the correct position", () => {
    expect(containedFrameRect(1200, 900, 500, 1000)).toEqual({
      left: 375, top: 0, width: 450, height: 900,
    });
  });

  it("keeps full-screen frames edge to edge", () => {
    expect(containedFrameRect(1600, 900, 1600, 900)).toEqual({
      left: 0, top: 0, width: 1600, height: 900,
    });
  });
});
