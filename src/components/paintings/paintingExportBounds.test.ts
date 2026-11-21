import { afterEach, describe, expect, it, vi } from "vitest";
import { framelessPaintingExportBounds } from "./paintingExportBounds";
import { bakeToPng } from "./markRendering";

afterEach(() => vi.unstubAllGlobals());

describe("framelessPaintingExportBounds", () => {
  it("retains the original blank canvas when all marks are within it", () => {
    expect(framelessPaintingExportBounds(1920, 1080, [
      { kind: "redact", x: 650, y: 310, width: 100, height: 100 },
    ])).toEqual({ x: 0, y: 0, width: 1920, height: 1080 });
  });

  it("preserves the full rectangle drawn past the right edge at 75% editor zoom", () => {
    // The editor camera is deliberately irrelevant: stored mark geometry is
    // already in canvas coordinates. 650 + 1400 must not clip at 1920.
    const bounds = framelessPaintingExportBounds(1920, 1080, [
      { kind: "redact", x: 650, y: 310, width: 1400, height: 580 },
    ]);
    expect(bounds).toEqual({ x: 0, y: 0, width: 2082, height: 1080 });
    expect(bounds.x + bounds.width).toBeGreaterThan(650 + 1400);
  });

  it("includes left/top negative coordinates and allocates an export origin", () => {
    expect(framelessPaintingExportBounds(1920, 1080, [
      { kind: "redact", x: -125, y: -80, width: 90, height: 70 },
    ])).toEqual({ x: -157, y: -112, width: 2077, height: 1192 });
  });

  it("includes multiline annotations and independent marks", () => {
    const bounds = framelessPaintingExportBounds(1920, 1080, [
      { kind: "redact", x: 2000, y: 1200, width: 40, height: 30 },
      { kind: "redact", x: -20, y: 12, width: 5, height: 5 },
    ]);
    expect(bounds).toEqual({ x: -52, y: 0, width: 2124, height: 1262 });
  });

  it("bakes the full right-edge mark into an expanded raster", async () => {
    const mark = { kind: "redact" as const, x: 650, y: 310, width: 1400, height: 580 };
    const bounds = framelessPaintingExportBounds(1920, 1080, [mark]);
    const fillRect = vi.fn();
    const scale = vi.fn();
    const translate = vi.fn();
    const canvas = {
      width: 0, height: 0,
      getContext: () => ({ fillRect, scale, translate }),
      toDataURL: () => "data:image/png;base64,captured",
    };
    vi.stubGlobal("document", { createElement: () => canvas });

    const result = await bakeToPng({
      frameBase64: null,
      physicalWidth: bounds.width,
      physicalHeight: bounds.height,
      devicePixelRatio: 1,
      marks: [mark],
      originX: bounds.x,
      originY: bounds.y,
    });
    expect(result).toBe("captured");
    expect([canvas.width, canvas.height]).toEqual([2082, 1080]);
    expect(scale).toHaveBeenCalledWith(1, 1);
    expect(fillRect).toHaveBeenCalledWith(650, 310, 1400, 580);
    expect(mark.x + mark.width).toBeLessThan(canvas.width);
  });

  it("moves negative-coordinate marks inside the exported raster", async () => {
    const mark = { kind: "redact" as const, x: -125, y: -80, width: 90, height: 70 };
    const bounds = framelessPaintingExportBounds(1920, 1080, [mark]);
    const translate = vi.fn();
    const canvas = {
      width: 0, height: 0,
      getContext: () => ({ fillRect: vi.fn(), scale: vi.fn(), translate }),
      toDataURL: () => "data:image/png;base64,captured",
    };
    vi.stubGlobal("document", { createElement: () => canvas });
    await bakeToPng({
      frameBase64: null,
      physicalWidth: bounds.width,
      physicalHeight: bounds.height,
      devicePixelRatio: 1,
      marks: [mark],
      originX: bounds.x,
      originY: bounds.y,
    });
    expect(translate).toHaveBeenCalledWith(157, 112);
    expect(mark.x - bounds.x).toBeGreaterThan(0);
    expect(mark.y - bounds.y).toBeGreaterThan(0);
  });
});
