import { describe, expect, test } from "vitest";
import { fitPanelBoundsToWorkArea, physicalBoundsToLogical } from "./panelBounds";

describe("detached window DPI and restoration bounds", () => {
  test("converts a 200%-scaled window's physical size and position back to logical pixels", () => {
    expect(physicalBoundsToLogical({ x: 1800, y: 240, width: 1800, height: 1400 }, 2))
      .toEqual({ x: 900, y: 120, width: 900, height: 700 });
  });

  test("does not enlarge windows on 100% displays", () => {
    expect(physicalBoundsToLogical({ x: 3840, y: 200, width: 900, height: 700 }, 1))
      .toEqual({ x: 3840, y: 200, width: 900, height: 700 });
  });

  test("contains a previously inflated browser within one monitor's usable area", () => {
    const old = physicalBoundsToLogical({ x: 1800, y: 240, width: 3600, height: 1400 }, 2);
    const fitted = fitPanelBoundsToWorkArea(old, { x: 0, y: 0, width: 1920, height: 1040 }, { width: 360, height: 240 });
    expect(fitted).toEqual({ x: 120, y: 120, width: 1800, height: 700 });
    expect(fitted.x + fitted.width).toBeLessThanOrEqual(1920);
  });

  test("preserves a normally sized browser without moving or resizing it", () => {
    expect(fitPanelBoundsToWorkArea(
      { x: 900, y: 120, width: 900, height: 700 },
      { x: 0, y: 0, width: 1920, height: 1040 },
      { width: 360, height: 240 },
    )).toEqual({ x: 900, y: 120, width: 900, height: 700 });
  });

  test("keeps a restored window on a monitor with a nonzero virtual desktop origin", () => {
    expect(fitPanelBoundsToWorkArea(
      { x: 5050, y: 120, width: 2500, height: 1000 },
      { x: 3840, y: 0, width: 2560, height: 1400 },
      { width: 360, height: 240 },
    )).toEqual({ x: 3900, y: 120, width: 2500, height: 1000 });
  });

  test("cannot restore non-finite or negative window dimensions", () => {
    const fitted = fitPanelBoundsToWorkArea(
      { x: Number.NaN, y: -100, width: Infinity, height: -1 },
      { x: 0, y: 0, width: 1280, height: 720 },
      { width: 360, height: 240 },
    );
    expect(fitted).toEqual({ x: 0, y: 0, width: 360, height: 240 });
  });
});
