import { afterEach, describe, expect, it, vi } from "vitest";

const { captureAppFrame } = vi.hoisted(() => ({ captureAppFrame: vi.fn() }));
vi.mock("../../ipc/paintings", () => ({ captureAppFrame }));
import { captureSurfaceFrame, surfaceCropPixels } from "./surfaceCapture";

afterEach(() => {
  captureAppFrame.mockReset();
  vi.unstubAllGlobals();
});

describe("surfaceCropPixels", () => {
  it("excludes the viewer header and footer while keeping the full image section", () => {
    expect(surfaceCropPixels(
      { physicalWidth: 3200, physicalHeight: 1800 },
      { left: 0, top: 50, width: 1600, height: 770 },
      { width: 1600, height: 900 },
    )).toEqual({ x: 0, y: 100, width: 3200, height: 1540, pixelRatio: 2 });
  });

  it("clips a partially offscreen editor and respects WebView scaling", () => {
    expect(surfaceCropPixels(
      { physicalWidth: 2400, physicalHeight: 1200 },
      { left: 45, top: 48, width: 1600, height: 760 },
      { width: 1600, height: 800 },
    )).toEqual({ x: 67, y: 72, width: 2333, height: 1128, pixelRatio: 1.5 });
  });

  it("rejects missing and zero-sized targets instead of sending the whole window", () => {
    expect(() => surfaceCropPixels(
      { physicalWidth: 1920, physicalHeight: 1080 },
      { left: 0, top: 0, width: 0, height: 50 },
      { width: 1920, height: 1080 },
    )).toThrow(/Invalid image surface/);
    expect(() => surfaceCropPixels(
      { physicalWidth: 1920, physicalHeight: 1080 },
      { left: 2000, top: 0, width: 20, height: 50 },
      { width: 1920, height: 1080 },
    )).toThrow(/outside/);
  });
});

describe("captureSurfaceFrame", () => {
  it("returns a real cropped PNG and its physical dimensions to the caller", async () => {
    const drawImage = vi.fn();
    const context = { drawImage };
    const canvas = {
      width: 0, height: 0,
      getContext: () => context,
      toDataURL: () => "data:image/png;base64,cropped-png",
    };
    class MockImage {
      src = "";
      async decode() { return; }
    }
    vi.stubGlobal("Image", MockImage);
    vi.stubGlobal("window", { innerWidth: 1000, innerHeight: 600 });
    vi.stubGlobal("document", { createElement: () => canvas });
    captureAppFrame.mockResolvedValue({
      pngBase64: "full-frame", physicalWidth: 2000, physicalHeight: 1200,
      devicePixelRatio: 2, capturedAt: "today",
    });
    const result = await captureSurfaceFrame({
      getBoundingClientRect: () => ({ left: 60, top: 50, width: 800, height: 500 }),
    } as HTMLElement);
    expect(captureAppFrame).toHaveBeenCalledOnce();
    expect(drawImage).toHaveBeenCalledWith(expect.any(MockImage), 120, 100, 1600, 1000, 0, 0, 1600, 1000);
    expect(result).toEqual({
      pngBase64: "cropped-png", physicalWidth: 1600, physicalHeight: 1000,
      devicePixelRatio: 2, capturedAt: "today",
    });
  });

  it("refuses missing surfaces before capturing any pixels", async () => {
    await expect(captureSurfaceFrame(null)).rejects.toThrow(/unavailable/);
    expect(captureAppFrame).not.toHaveBeenCalled();
  });
});
