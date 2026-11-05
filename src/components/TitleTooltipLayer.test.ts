import { describe, expect, test } from "vitest";
import { positionTitleTooltip } from "./TitleTooltipLayer";

describe("positionTitleTooltip", () => {
  test("places the tooltip above the pointer by default", () => {
    expect(positionTitleTooltip(200, 200, 100, 30, 400, 400)).toEqual({
      left: 150,
      top: 156,
      placement: "top",
    });
  });

  test("falls below only when there is no room above", () => {
    expect(positionTitleTooltip(200, 20, 100, 30, 400, 400)).toEqual({
      left: 150,
      top: 34,
      placement: "bottom",
    });
  });

  test("clamps horizontally inside the viewport", () => {
    expect(positionTitleTooltip(5, 200, 100, 30, 400, 400).left).toBe(8);
    expect(positionTitleTooltip(395, 200, 100, 30, 400, 400).left).toBe(292);
  });
});
