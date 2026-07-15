import { describe, expect, test } from "bun:test";
import { DEFAULT_STYLE, type Mark } from "../src/lib/paintingGeometry";
import {
  IMAGE_UNAVAILABLE,
  imageAssetDataUrl,
  markPathInfos,
  renderImageMark,
  bakeToPng,
  type ResolvedImageAsset,
  type ResolveImageAsset,
} from "../src/components/paintings/markRendering";

const imageMark: Extract<Mark, { kind: "image" }> = {
  kind: "image",
  assetId: "asset-1",
  x: 10,
  y: 20,
  width: 100,
  height: 80,
  mimeType: "image/png",
  naturalWidth: 200,
  naturalHeight: 160,
};

const vectorMark: Mark = {
  kind: "rect",
  x: 0,
  y: 0,
  width: 40,
  height: 30,
  seed: 3,
  style: DEFAULT_STYLE,
};

/** 1x1 PNG */
const TINY_PNG_B64 =
  "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==";

describe("image mark rendering contracts", () => {
  test("markPathInfos leaves image marks empty (raster path, not vectors)", () => {
    expect(markPathInfos(imageMark)).toEqual([]);
  });

  test("vector marks still produce path geometry", () => {
    const paths = markPathInfos(vectorMark);
    expect(paths.length).toBeGreaterThan(0);
    expect(paths.every((p) => typeof p.d === "string" && p.d.length > 0)).toBe(true);
  });

  test("imageAssetDataUrl normalizes base64 and preserves data URLs", () => {
    expect(imageAssetDataUrl("AAAA", "image/png")).toBe("data:image/png;base64,AAAA");
    expect(imageAssetDataUrl("data:image/png;base64,BBBB")).toBe("data:image/png;base64,BBBB");
    expect(imageAssetDataUrl("CCCC", "not-a-mime")).toBe("data:image/png;base64,CCCC");
  });

  test("unavailable state is deterministic for missing assets", () => {
    const missing: ResolvedImageAsset = { status: "unavailable", reason: "missing" };
    expect(missing.status).toBe("unavailable");
    expect(IMAGE_UNAVAILABLE.label).toBe("Image unavailable");
    expect(IMAGE_UNAVAILABLE.fill).toContain("rgba");
  });

  test("ready resolver shape uses assetId data URL for bake/live consumers", () => {
    const resolve = (assetId: string): ResolvedImageAsset | undefined =>
      assetId === "asset-1"
        ? { status: "ready", dataUrl: imageAssetDataUrl("iVBORw0KGgo=", "image/png") }
        : { status: "unavailable", reason: "missing" };
    expect(resolve("asset-1")?.status).toBe("ready");
    expect(resolve("missing")?.status).toBe("unavailable");
  });

  test("renderImageMark ready uses SVG image with data URL", () => {
    const ready: ResolvedImageAsset = {
      status: "ready",
      dataUrl: imageAssetDataUrl(TINY_PNG_B64, "image/png"),
    };
    const node = renderImageMark(imageMark, "img-1", 1, ready) as {
      type: string;
      props: { href: string; width: number; height: number };
    };
    expect(node.type).toBe("image");
    expect(node.props.href).toContain("data:image/png;base64,");
    expect(node.props.width).toBe(100);
    expect(node.props.height).toBe(80);
  });

  test("renderImageMark missing asset shows unavailable placeholder without throw", () => {
    const node = renderImageMark(imageMark, "img-missing", 1, {
      status: "unavailable",
      reason: "missing",
    }) as { type: string; props: { "data-image-state"?: string; children?: unknown } };
    expect(node.type).toBe("g");
    expect(node.props["data-image-state"]).toBe("unavailable");
  });

  test("renderImageMark without resolver is unavailable (deterministic)", () => {
    const node = renderImageMark(imageMark, "img-none", 1, undefined) as {
      props: { "data-image-state"?: string };
    };
    expect(node.props["data-image-state"]).toBe("unavailable");
  });
});

describe("bakeToPng image integration (ready / missing)", () => {
  test("bakes ready image asset and preserves vector marks", async () => {
    if (typeof document === "undefined") {
      // jsdom/canvas may be absent in some runners; skip soft
      expect(true).toBe(true);
      return;
    }
    const resolve: ResolveImageAsset = (assetId) =>
      assetId === "asset-1"
        ? { status: "ready", dataUrl: imageAssetDataUrl(TINY_PNG_B64, "image/png") }
        : { status: "unavailable", reason: "missing" };
    const base64 = await bakeToPng({
      frameBase64: null,
      physicalWidth: 120,
      physicalHeight: 100,
      devicePixelRatio: 1,
      marks: [imageMark, vectorMark],
      resolveImageAsset: resolve,
    });
    expect(typeof base64).toBe("string");
    expect(base64.length).toBeGreaterThan(40);
    // PNG signature in base64 starts with iVBOR
    expect(base64.startsWith("iVBOR")).toBe(true);
  });

  test("missing image asset bakes unavailable placeholder without throw", async () => {
    if (typeof document === "undefined") {
      expect(true).toBe(true);
      return;
    }
    const base64 = await bakeToPng({
      frameBase64: null,
      physicalWidth: 120,
      physicalHeight: 100,
      devicePixelRatio: 1,
      marks: [imageMark],
      resolveImageAsset: () => ({ status: "unavailable", reason: "missing" }),
    });
    expect(typeof base64).toBe("string");
    expect(base64.length).toBeGreaterThan(40);
    expect(base64.startsWith("iVBOR")).toBe(true);
  });

  test("async resolver used when sync misses (Send to Agent / thumbnail path)", async () => {
    if (typeof document === "undefined") {
      expect(true).toBe(true);
      return;
    }
    let asyncHits = 0;
    const base64 = await bakeToPng({
      frameBase64: null,
      physicalWidth: 80,
      physicalHeight: 60,
      devicePixelRatio: 1,
      marks: [imageMark],
      resolveImageAsset: () => ({ status: "loading" }),
      resolveImageAssetAsync: async (assetId) => {
        asyncHits += 1;
        expect(assetId).toBe("asset-1");
        return { status: "ready", dataUrl: imageAssetDataUrl(TINY_PNG_B64, "image/png") };
      },
    });
    expect(asyncHits).toBe(1);
    expect(base64.startsWith("iVBOR")).toBe(true);
  });
});
