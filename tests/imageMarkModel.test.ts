import { describe, expect, test } from "bun:test";
import {
  createImageMark,
  normalizeImageMarkInput,
  normalizeImageMimeType,
  imageMarkAssetError,
  ImageMarkError,
  migrateMark,
  buildPaintingManifest,
  type Painting,
} from "../src/lib/paintingModel";
import { DEFAULT_STYLE } from "../src/lib/paintingGeometry";

const VALID_ASSET = "a1b2c3d4-e5f6-7890-abcd-ef1234567890";

describe("image-mark create / normalize contract", () => {
  test("createImageMark produces durable schema without raster bytes", () => {
    const mark = createImageMark({
      assetId: VALID_ASSET,
      x: 10,
      y: 20,
      width: 100,
      height: 80,
      mimeType: "image/png",
      naturalWidth: 200,
      naturalHeight: 160,
    });
    expect(mark).toEqual({
      kind: "image",
      assetId: VALID_ASSET,
      x: 10,
      y: 20,
      width: 100,
      height: 80,
      mimeType: "image/png",
      naturalWidth: 200,
      naturalHeight: 160,
    });
    expect(JSON.stringify(mark)).not.toContain("base64");
  });

  test("createImageMark rejects missing assetId with actionable code", () => {
    try {
      createImageMark({ assetId: "", width: 10, height: 10 });
      throw new Error("expected throw");
    } catch (error) {
      expect(error).toBeInstanceOf(ImageMarkError);
      expect((error as ImageMarkError).code).toBe("IMAGE_MARK_MISSING_ASSET_ID");
      expect((error as Error).message).toContain("painting_save_asset");
    }
  });

  test("createImageMark rejects path-like asset ids", () => {
    try {
      createImageMark({ assetId: "../escape", width: 10, height: 10 });
      throw new Error("expected throw");
    } catch (error) {
      expect((error as ImageMarkError).code).toBe("IMAGE_MARK_INVALID_ASSET_ID");
    }
  });

  test("createImageMark rejects zero / non-positive dimensions", () => {
    try {
      createImageMark({ assetId: VALID_ASSET, width: 0, height: 40 });
      throw new Error("expected throw");
    } catch (error) {
      expect((error as ImageMarkError).code).toBe("IMAGE_MARK_INVALID_DIMENSION");
      expect((error as Error).message).toContain("width");
    }
  });

  test("createImageMark rejects unsupported mime types", () => {
    try {
      createImageMark({
        assetId: VALID_ASSET,
        width: 10,
        height: 10,
        mimeType: "image/tiff",
      });
      throw new Error("expected throw");
    } catch (error) {
      expect((error as ImageMarkError).code).toBe("IMAGE_MARK_UNSUPPORTED_MIME");
      expect((error as Error).message).toContain("image/png");
    }
  });

  test("normalizeImageMimeType maps jpg aliases", () => {
    expect(normalizeImageMimeType("image/jpg")).toBe("image/jpeg");
    expect(normalizeImageMimeType("JPEG")).toBe("image/jpeg");
    expect(normalizeImageMimeType(undefined)).toBe("image/png");
  });

  test("strict normalize rejects embedded raster fields", () => {
    try {
      normalizeImageMarkInput(
        {
          kind: "image",
          assetId: VALID_ASSET,
          width: 10,
          height: 10,
          base64: "AAAA",
        },
        { strict: true },
      );
      throw new Error("expected throw");
    } catch (error) {
      expect((error as ImageMarkError).code).toBe("IMAGE_MARK_EMBEDDED_RASTER");
      expect((error as Error).message).toContain("painting_save_asset");
    }
  });

  test("strict normalize accepts valid payload", () => {
    const mark = normalizeImageMarkInput(
      {
        kind: "image",
        assetId: VALID_ASSET,
        x: 1,
        y: 2,
        width: 30,
        height: 40,
        mimeType: "image/webp",
        naturalWidth: 60,
        naturalHeight: 80,
      },
      { strict: true },
    );
    expect(mark.mimeType).toBe("image/webp");
    expect(mark.assetId).toBe(VALID_ASSET);
  });

  test("lenient migrateMark strips embedded bytes and does not throw", () => {
    const migrated = migrateMark({
      kind: "image",
      assetId: "a-9",
      x: 1,
      y: 2,
      width: 3,
      height: 4,
      mimeType: "image/jpeg",
      naturalWidth: 10,
      naturalHeight: 20,
      data: "iVBORw0KGgo=",
      base64: "not-durable",
      src: "data:image/png;base64,AAAA",
    });
    expect(migrated.kind).toBe("image");
    if (migrated.kind !== "image") throw new Error("kind");
    expect(migrated.assetId).toBe("a-9");
    expect(JSON.stringify(migrated)).not.toContain("iVBORw0KGgo");
    expect(JSON.stringify(migrated)).not.toContain("base64");
  });

  test("imageMarkAssetError maps missing-file storage failures", () => {
    const err = imageMarkAssetError(VALID_ASSET, new Error("read asset: The system cannot find the file specified. (os error 2)"));
    expect(err.code).toBe("IMAGE_MARK_ASSET_UNREADABLE");
    expect(err.message).toContain("Re-import");
  });

  test("imageMarkAssetError maps invalid id failures", () => {
    const err = imageMarkAssetError("../x", "invalid painting/asset id: \"../x\"");
    expect(err.code).toBe("IMAGE_MARK_INVALID_ASSET_ID");
  });

  test("imageMarkAssetError maps empty/malformed payload", () => {
    const err = imageMarkAssetError(VALID_ASSET, "invalid png payload: Invalid byte");
    expect(err.code).toBe("IMAGE_MARK_ASSET_MALFORMED");
  });

  test("successful path: create mark + manifest describes asset without raster", () => {
    const mark = createImageMark({
      assetId: VALID_ASSET,
      x: 0,
      y: 0,
      width: 50,
      height: 40,
      mimeType: "image/png",
    });
    const painting: Painting = {
      title: "Import",
      source: { kind: "import" },
      objects: [{ id: "1", label: "I1", mark, createdAt: "t" }],
      objectAnchors: {},
      labelCounters: { I: 1 },
      privacy: { incognito: false, redactionsApplied: false },
    };
    const manifest = buildPaintingManifest(painting, { imageDelivered: false });
    expect(manifest).toContain(`I1: image asset=${VALID_ASSET} (image/png)`);
    expect(manifest).not.toContain("base64");
  });
});
