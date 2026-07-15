import { describe, expect, test } from "bun:test";
import {
  DEFAULT_STYLE,
  markBounds,
  translated,
  type Mark,
  type MarkStyle,
} from "../src/lib/paintingGeometry";
import type { PaintingObject } from "../src/lib/paintingModel";
import {
  idsInMarquee,
  rectsIntersect,
  unionBounds,
} from "../src/components/paintings/usePaintingCanvas";

const style: MarkStyle = DEFAULT_STYLE;

function obj(id: string, mark: Mark): PaintingObject {
  return { id, label: id, mark, createdAt: "t" };
}

describe("multi-selection geometry helpers", () => {
  test("rectsIntersect is inclusive on edges", () => {
    expect(rectsIntersect({ x: 0, y: 0, width: 10, height: 10 }, { x: 10, y: 0, width: 5, height: 5 })).toBe(true);
    expect(rectsIntersect({ x: 0, y: 0, width: 10, height: 10 }, { x: 11, y: 0, width: 5, height: 5 })).toBe(false);
  });

  test("idsInMarquee uses real markBounds for every mark kind including images", () => {
    const objects = [
      obj("r", { kind: "rect", x: 0, y: 0, width: 20, height: 20, seed: 1, style }),
      obj("e", { kind: "ellipse", x: 100, y: 100, width: 30, height: 30, seed: 1, style }),
      obj("t", { kind: "text", x: 5, y: 5, text: "hi", style }),
      obj("p", { kind: "pen", points: [{ x: 200, y: 200 }, { x: 210, y: 210 }], seed: 1, style }),
      obj("a", { kind: "arrow", points: [{ x: 0, y: 50 }, { x: 40, y: 50 }], seed: 1, style }),
      obj("x", { kind: "redact", x: 300, y: 300, width: 40, height: 20 }),
      obj("i", {
        kind: "image",
        assetId: "asset-1",
        x: 8,
        y: 8,
        width: 16,
        height: 16,
        mimeType: "image/png",
        naturalWidth: 16,
        naturalHeight: 16,
      }),
      obj("d", { kind: "diamond", x: 400, y: 0, width: 20, height: 20, seed: 1, style }),
      obj("l", { kind: "line", points: [{ x: 0, y: 0 }, { x: 5, y: 5 }], seed: 1, style }),
    ];

    const marquee = { x: 0, y: 0, width: 50, height: 50 };
    const ids = idsInMarquee(objects, marquee);
    expect(ids).toContain("r");
    expect(ids).toContain("t");
    expect(ids).toContain("a");
    expect(ids).toContain("i");
    expect(ids).toContain("l");
    expect(ids).not.toContain("e");
    expect(ids).not.toContain("p");
    expect(ids).not.toContain("x");
    expect(ids).not.toContain("d");

    // Each selected id's bounds must actually intersect.
    for (const id of ids) {
      const mark = objects.find((o) => o.id === id)!.mark;
      expect(rectsIntersect(markBounds(mark), marquee)).toBe(true);
    }
  });

  test("unionBounds spans multi-selection without requiring group handles", () => {
    const marks: Mark[] = [
      { kind: "rect", x: 10, y: 20, width: 10, height: 10, seed: 1, style },
      {
        kind: "image",
        assetId: "a",
        x: 100,
        y: 50,
        width: 40,
        height: 20,
        mimeType: "image/png",
        naturalWidth: 40,
        naturalHeight: 20,
      },
    ];
    const box = unionBounds(marks);
    expect(box).toEqual({ x: 10, y: 20, width: 130, height: 50 });
    expect(unionBounds([])).toBeNull();
  });

  test("group move via translated preserves image asset fields", () => {
    const image: Mark = {
      kind: "image",
      assetId: "asset-x",
      x: 0,
      y: 0,
      width: 10,
      height: 10,
      mimeType: "image/png",
      naturalWidth: 10,
      naturalHeight: 10,
    };
    const moved = translated(image, 5, -3);
    expect(moved).toMatchObject({ kind: "image", assetId: "asset-x", x: 5, y: -3, width: 10, height: 10 });
  });

  test("style patch eligibility excludes redaction and image", () => {
    const redact: Mark = { kind: "redact", x: 0, y: 0, width: 10, height: 10 };
    const image: Mark = {
      kind: "image",
      assetId: "a",
      x: 0,
      y: 0,
      width: 10,
      height: 10,
      mimeType: "image/png",
      naturalWidth: 10,
      naturalHeight: 10,
    };
    const rect: Mark = { kind: "rect", x: 0, y: 0, width: 10, height: 10, seed: 1, style };
    const selected = [
      obj("x", redact),
      obj("i", image),
      obj("r", rect),
    ];
    const ids = new Set(["x", "i", "r"]);
    const stylable = selected.filter(
      (o) => ids.has(o.id) && o.mark.kind !== "redact" && o.mark.kind !== "image",
    );
    expect(stylable.map((o) => o.id)).toEqual(["r"]);
  });
});
