import { describe, expect, test } from "bun:test";
import {
  calculateModelPickerPosition,
  MODEL_PICKER_MENU_GAP,
  MODEL_PICKER_VIEWPORT_PADDING,
} from "./modelPickerPosition";

describe("calculateModelPickerPosition", () => {
  test("flips above and shifts left for a trigger at the bottom-right edge", () => {
    const position = calculateModelPickerPosition(
      { top: 820, bottom: 850, left: 1680, right: 1790 },
      { width: 380, contentHeight: 360 },
      { width: 1800, height: 900 },
    );

    expect(position.placement).toBe("above");
    expect(position.left).toBe(1410);
    expect(position.top).toBe(452);
    expect(position.left + position.width).toBeLessThanOrEqual(1800 - MODEL_PICKER_VIEWPORT_PADDING);
    expect(position.top + 360).toBeLessThanOrEqual(820 - MODEL_PICKER_MENU_GAP);
  });

  test("opens below a trigger near the top-left edge", () => {
    const position = calculateModelPickerPosition(
      { top: 4, bottom: 28, left: 2, right: 74 },
      { width: 380, contentHeight: 240 },
      { width: 800, height: 700 },
    );

    expect(position.placement).toBe("below");
    expect(position.left).toBe(MODEL_PICKER_VIEWPORT_PADDING);
    expect(position.top).toBe(28 + MODEL_PICKER_MENU_GAP);
    expect(position.top).toBeGreaterThanOrEqual(MODEL_PICKER_VIEWPORT_PADDING);
  });

  test("constrains width and height when the viewport is smaller than the menu", () => {
    const position = calculateModelPickerPosition(
      { top: 100, bottom: 124, left: 290, right: 315 },
      { width: 380, contentHeight: 550 },
      { width: 320, height: 230 },
    );

    expect(position.width).toBe(304);
    expect(position.left).toBe(MODEL_PICKER_VIEWPORT_PADDING);
    expect(position.maxHeight).toBe(90);
    expect(position.placement).toBe("below");
    expect(position.top).toBe(132);
    expect(position.top + position.maxHeight).toBeLessThanOrEqual(230 - MODEL_PICKER_VIEWPORT_PADDING);
  });

  test("recalculates placement and width when the window is resized", () => {
    const anchor = { top: 180, bottom: 210, left: 260, right: 310 };
    const menu = { width: 380, contentHeight: 420 };
    const wide = calculateModelPickerPosition(anchor, menu, { width: 1200, height: 900 });
    const narrow = calculateModelPickerPosition(anchor, menu, { width: 320, height: 240 });

    expect(wide.width).toBe(380);
    expect(wide.placement).toBe("below");
    expect(narrow.width).toBe(304);
    expect(narrow.placement).toBe("above");
    expect(narrow.left).toBe(MODEL_PICKER_VIEWPORT_PADDING);
    expect(narrow.top).toBeGreaterThanOrEqual(MODEL_PICKER_VIEWPORT_PADDING);
    expect(narrow.top + narrow.maxHeight).toBeLessThanOrEqual(240 - MODEL_PICKER_VIEWPORT_PADDING);
  });
});
