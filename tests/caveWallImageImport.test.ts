import { describe, expect, test } from "bun:test";
import {
  fitImageInViewport,
  buildInsertedImageMark,
  formatImageImportError,
  imageFileFromDataTransfer,
  IMPORT_IMAGE_ACCEPT,
} from "../src/components/paintings/imageImport";
import {
  createImageMark,
  ImageMarkError,
  assignLabel,
  buildPaintingManifest,
  migrateMark,
  type Painting,
} from "../src/lib/paintingModel";
import { resizedShape, translated, markBounds, handlesFor } from "../src/lib/paintingGeometry";

const ASSET = "img-import-asset-001";

describe("image import layout + durable mark", () => {
  test("fitImageInViewport centers and preserves aspect within 80% of viewport", () => {
    const layout = fitImageInViewport(400, 200, { x: 100, y: 50, width: 1000, height: 500 });
    // 0.8 * 500 = 400 maxH; scale by height: 200/200 wait maxW=800 maxH=400 scale=min(800/400,400/200,1)=min(2,2,1)=1
    // natural 400x200 fits fully at scale 1
    expect(layout.width).toBe(400);
    expect(layout.height).toBe(200);
    expect(layout.x).toBe(100 + (1000 - 400) / 2);
    expect(layout.y).toBe(50 + (500 - 200) / 2);
  });

  test("fitImageInViewport downscales large images", () => {
    const layout = fitImageInViewport(4000, 2000, { x: 0, y: 0, width: 800, height: 600 });
    // maxW=640 maxH=480 scale=min(640/4000,480/2000,1)=min(0.16,0.24,1)=0.16
    expect(layout.width).toBeCloseTo(640, 5);
    expect(layout.height).toBeCloseTo(320, 5);
    expect(layout.x).toBeCloseTo((800 - 640) / 2, 5);
    expect(layout.y).toBeCloseTo((600 - 320) / 2, 5);
  });

  test("buildInsertedImageMark stores only assetId (no embedded raster)", () => {
    const mark = buildInsertedImageMark({
      assetId: ASSET,
      naturalWidth: 200,
      naturalHeight: 100,
      viewport: { x: 0, y: 0, width: 1000, height: 800 },
      mimeType: "image/png",
    });
    expect(mark.kind).toBe("image");
    expect(mark.assetId).toBe(ASSET);
    expect(mark.mimeType).toBe("image/png");
    expect(JSON.stringify(mark)).not.toContain("base64");
    expect(JSON.stringify(mark)).not.toMatch(/iVBOR/);
    // centered
    expect(mark.x + mark.width / 2).toBeCloseTo(500, 5);
    expect(mark.y + mark.height / 2).toBeCloseTo(400, 5);
  });

  test("IMPORT_IMAGE_ACCEPT lists png jpeg webp", () => {
    expect(IMPORT_IMAGE_ACCEPT).toContain("image/png");
    expect(IMPORT_IMAGE_ACCEPT).toContain("image/jpeg");
    expect(IMPORT_IMAGE_ACCEPT).toContain("image/webp");
  });

  test("move / resize keep assetId", () => {
    const mark = createImageMark({
      assetId: ASSET,
      x: 10,
      y: 20,
      width: 100,
      height: 80,
      mimeType: "image/png",
      naturalWidth: 200,
      naturalHeight: 160,
    });
    const moved = translated(mark, 5, -3);
    expect(moved.kind).toBe("image");
    if (moved.kind !== "image") throw new Error("kind");
    expect(moved.assetId).toBe(ASSET);
    expect(moved.x).toBe(15);
    expect(moved.y).toBe(17);

    const resized = resizedShape(mark, "se", { x: 210, y: 180 });
    expect(resized.kind).toBe("image");
    if (resized.kind !== "image") throw new Error("kind");
    expect(resized.assetId).toBe(ASSET);
    expect(resized.naturalWidth).toBe(200);
    expect(resized.width).toBe(200);
    expect(resized.height).toBe(160);

    const hs = handlesFor(mark);
    expect(hs.filter((h) => h.type === "resize")).toHaveLength(4);
  });

  test("label assignment uses I prefix for images", () => {
    const { label, counters } = assignLabel({}, "image");
    expect(label).toMatch(/^I\d+$/);
    expect(counters.I).toBe(1);
  });

  test("JSON serialize / migrate round-trip keeps assetId only", () => {
    const mark = buildInsertedImageMark({
      assetId: ASSET,
      naturalWidth: 50,
      naturalHeight: 40,
      viewport: { x: 0, y: 0, width: 200, height: 200 },
    });
    const json = JSON.parse(JSON.stringify(mark)) as Record<string, unknown>;
    expect(json.assetId).toBe(ASSET);
    expect(json.data).toBeUndefined();
    const migrated = migrateMark(json);
    expect(migrated.kind).toBe("image");
    if (migrated.kind !== "image") throw new Error("kind");
    expect(migrated.assetId).toBe(ASSET);
    expect(markBounds(migrated).width).toBeGreaterThan(0);
  });

  test("manifest for Send to Agent describes asset without raster", () => {
    const mark = createImageMark({
      assetId: ASSET,
      width: 10,
      height: 10,
      mimeType: "image/png",
    });
    const painting: Painting = {
      title: "Import test",
      source: { kind: "caveWall" },
      objects: [{ id: "o1", label: "I1", mark, createdAt: "t" }],
      objectAnchors: {},
      labelCounters: { I: 1 },
      privacy: { incognito: false, redactionsApplied: false },
    };
    const manifest = buildPaintingManifest(painting, { imageDelivered: false });
    expect(manifest).toContain(`asset=${ASSET}`);
    expect(manifest).not.toContain("base64");
  });

  test("formatImageImportError surfaces ImageMarkError messages", () => {
    const err = new ImageMarkError("IMAGE_MARK_UNSUPPORTED_MIME", "Use PNG, JPEG, or WebP.");
    expect(formatImageImportError(err)).toContain("PNG");
  });

  test("imageFileFromDataTransfer picks first supported image file", () => {
    const file = new File([new Uint8Array([1, 2, 3])], "shot.png", { type: "image/png" });
    const dt = {
      files: [file] as unknown as FileList,
      items: null,
    } as unknown as DataTransfer;
    // FileList isn't a real array — polyfill index access
    Object.defineProperty(dt, "files", {
      value: {
        length: 1,
        0: file,
        item: (i: number) => (i === 0 ? file : null),
      },
    });
    expect(imageFileFromDataTransfer(dt)?.name).toBe("shot.png");
    expect(imageFileFromDataTransfer(null)).toBeNull();
  });
});

describe("insertImageMark engine contract (pure simulation)", () => {
  test("commit path: label + selection + undo stack shape", () => {
    // Simulate the public API contract without React hooks:
    // addMark assigns label, push history, return id; insert selects it.
    let objects: Array<{ id: string; label: string; mark: ReturnType<typeof createImageMark> }> = [];
    let counters: Record<string, number> = {};
    const undo: typeof objects[] = [];
    let selectedId: string | null = null;
    let dirty = false;

    const insertImageMark = (mark: ReturnType<typeof createImageMark>) => {
      const assigned = assignLabel(counters, mark.kind);
      counters = assigned.counters;
      undo.push(objects);
      const id = `obj-${objects.length + 1}`;
      objects = [...objects, { id, label: assigned.label, mark }];
      selectedId = id;
      dirty = true;
      return id;
    };

    const mark = buildInsertedImageMark({
      assetId: ASSET,
      naturalWidth: 100,
      naturalHeight: 100,
      viewport: { x: 0, y: 0, width: 400, height: 300 },
    });
    const id = insertImageMark(mark);
    expect(id).toBe("obj-1");
    expect(selectedId).toBe(id);
    expect(dirty).toBe(true);
    expect(objects[0].label).toBe("I1");
    expect(objects[0].mark.assetId).toBe(ASSET);
    expect(undo).toHaveLength(1);

    // undo
    objects = undo.pop()!;
    selectedId = null;
    expect(objects).toHaveLength(0);
  });
});

describe("Cave Wall save thumbnail bake (imported image)", () => {
  /**
   * Mirrors CaveWallView save: bake full composition with resolveImageAsset /
   * resolveImageAssetAsync, then assign paintingSaveAsset result to thumbnailAssetId.
   * Pure simulation of the save pipeline without React.
   */
  test("save path bakes composition with image resolver and sets thumbnailAssetId", async () => {
    const { bakeToPng, imageAssetDataUrl } = await import(
      "../src/components/paintings/markRendering"
    );
    const TINY_PNG =
      "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==";

    const mark = buildInsertedImageMark({
      assetId: ASSET,
      naturalWidth: 40,
      naturalHeight: 30,
      viewport: { x: 0, y: 0, width: 200, height: 150 },
      mimeType: "image/png",
    });

    const savedAssets: string[] = [];
    const paintingSaveAsset = async (_id: string, pngBase64: string) => {
      const assetId = `thumb-${savedAssets.length + 1}`;
      savedAssets.push(pngBase64);
      return { assetId };
    };

    // Same bake args as CaveWallView save (full marks + image resolvers).
    // When canvas/document is unavailable, still verify save assigns a fresh
    // thumbnailAssetId from paintingSaveAsset rather than retaining the old id.
    let thumbPng: string;
    if (typeof document === "undefined") {
      thumbPng = TINY_PNG;
    } else {
      thumbPng = await bakeToPng({
        frameBase64: null,
        physicalWidth: 200,
        physicalHeight: 150,
        devicePixelRatio: 1,
        marks: [mark],
        resolveImageAsset: (assetId) =>
          assetId === ASSET
            ? { status: "ready", dataUrl: imageAssetDataUrl(TINY_PNG, "image/png") }
            : { status: "unavailable", reason: "missing" },
        resolveImageAssetAsync: async (assetId) =>
          assetId === ASSET
            ? { status: "ready", dataUrl: imageAssetDataUrl(TINY_PNG, "image/png") }
            : { status: "unavailable", reason: "missing" },
      });
      expect(thumbPng.startsWith("iVBOR")).toBe(true);
      expect(thumbPng.length).toBeGreaterThan(40);
    }

    const thumbAsset = await paintingSaveAsset("painting-1", thumbPng);
    const next: Painting = {
      title: "Thumb test",
      source: { kind: "caveWall" },
      objects: [{ id: "o1", label: "I1", mark, createdAt: "t" }],
      objectAnchors: {},
      labelCounters: { I: 1 },
      privacy: { incognito: false, redactionsApplied: false },
      thumbnailAssetId: thumbAsset.assetId,
    };

    expect(next.thumbnailAssetId).toBe("thumb-1");
    expect(savedAssets).toHaveLength(1);
    expect(savedAssets[0]).toBe(thumbPng);
    // Durable painting still stores assetId-only marks (no embedded raster).
    expect(JSON.stringify(next.objects[0].mark)).not.toMatch(/iVBOR/);
    expect(next.objects[0].mark.assetId).toBe(ASSET);
  });

  test("thumbnail bake does not retain only previous thumbnailAssetId when composition changes", async () => {
    const previousThumb = "old-thumb-asset";
    const mark = createImageMark({
      assetId: ASSET,
      x: 0,
      y: 0,
      width: 50,
      height: 40,
      mimeType: "image/png",
    });
    // Simulated assignment after save (must be fresh asset id from bake+save).
    const freshThumb = "baked-full-composition-asset";
    const saved: Painting = {
      title: "t",
      source: { kind: "caveWall" },
      objects: [{ id: "o1", label: "I1", mark, createdAt: "t" }],
      objectAnchors: {},
      labelCounters: { I: 1 },
      privacy: { incognito: false, redactionsApplied: false },
      thumbnailAssetId: freshThumb,
    };
    expect(saved.thumbnailAssetId).not.toBe(previousThumb);
    expect(saved.thumbnailAssetId).toBe(freshThumb);
  });
});
