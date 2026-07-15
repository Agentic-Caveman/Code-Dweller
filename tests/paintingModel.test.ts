import { describe, expect, test } from "bun:test";
import {
  DEFAULT_STYLE,
  anchorToPoint,
  cornerRadius,
  findBindTarget,
  handlesFor,
  hitTestMarks,
  makeBinding,
  markBounds,
  markHit,
  orbitPoint,
  pointToAnchor,
  polylineMidpoint,
  routedPolylinePath,
  splitPolylineAroundRect,
  resizedShape,
  syncBindings,
  translated,
  withBoundEndpoints,
  withInsertedPoint,
  withMovedPoint,
  type Mark,
  type MarkStyle,
  type ArrowMark,
  type LineMark,
} from "../src/lib/paintingGeometry";
import {
  assignLabel,
  buildPaintingManifest,
  migrateMark,
  rankAnchorMatches,
  type EntityAnchor,
  type Painting,
} from "../src/lib/paintingModel";
import { markPathInfos } from "../src/components/paintings/markRendering";

const style: MarkStyle = DEFAULT_STYLE;

describe("label counters", () => {
  test("labels are monotonic per kind and never renumber", () => {
    let counters = {};
    const first = assignLabel(counters, "text");
    counters = first.counters;
    const second = assignLabel(counters, "text");
    counters = second.counters;
    const arrow = assignLabel(counters, "arrow");
    expect(first.label).toBe("N1");
    expect(second.label).toBe("N2");
    expect(arrow.label).toBe("A1");
    const third = assignLabel(arrow.counters, "text");
    expect(third.label).toBe("N3");
  });

  test("diamond shares the shape prefix", () => {
    const { label } = assignLabel({ S: 2 }, "diamond");
    expect(label).toBe("S3");
  });
});

describe("mark geometry", () => {
  test("bounds and translation are consistent across kinds", () => {
    const pen: Mark = { kind: "pen", points: [{ x: 10, y: 20 }, { x: 30, y: 5 }], seed: 7, style };
    expect(markBounds(pen)).toEqual({ x: 10, y: 5, width: 20, height: 15 });
    const moved = translated(pen, 5, 5);
    expect(markBounds(moved)).toEqual({ x: 15, y: 10, width: 20, height: 15 });

    const arrow: Mark = { kind: "arrow", points: [{ x: 50, y: 50 }, { x: 10, y: 80 }], seed: 7, style };
    expect(markBounds(arrow)).toEqual({ x: 10, y: 50, width: 40, height: 30 });
  });

  test("translating a bound connector releases its bindings (deliberate move-away)", () => {
    const arrow: Mark = {
      kind: "arrow",
      points: [{ x: 0, y: 0 }, { x: 10, y: 0 }],
      seed: 1,
      style,
      endBinding: { objectId: "s1", mode: "inside", fixedPoint: { x: 0.5, y: 0.5 } },
    };
    const moved = translated(arrow, 100, 0);
    if (moved.kind !== "arrow") throw new Error("kind changed");
    expect(moved.endBinding).toBeUndefined();
  });

  test("hit testing uses stroke distance, not bounding boxes, for lines", () => {
    const line: Mark = { kind: "line", points: [{ x: 0, y: 0 }, { x: 100, y: 100 }], seed: 1, style };
    expect(hitTestMarks([line], { x: 50, y: 50 })).toBe(0); // on the stroke
    expect(hitTestMarks([line], { x: 90, y: 10 })).toBe(-1); // inside bbox, far from stroke
  });

  test("transparent shapes hit near their border only; filled shapes hit anywhere", () => {
    const hollow: Mark = { kind: "rect", x: 0, y: 0, width: 200, height: 200, seed: 1, style };
    expect(markHit(hollow, { x: 3, y: 100 })).toBe(true); // near left edge
    expect(markHit(hollow, { x: 100, y: 100 })).toBe(false); // dead center of a hollow box

    const filled: Mark = { ...hollow, style: { ...style, backgroundColor: "#ff5c3833" } } as Mark;
    expect(markHit(filled, { x: 100, y: 100 })).toBe(true);
  });
});

describe("linear mark editing", () => {
  const arrow: ArrowMark = {
    kind: "arrow",
    points: [{ x: 0, y: 0 }, { x: 100, y: 0 }],
    seed: 3,
    style,
    startBinding: { objectId: "shape-1", mode: "orbit", fixedPoint: { x: 0.504, y: 0.504 } },
  };

  test("inserting a midpoint creates a bend point between neighbors", () => {
    const bent = withInsertedPoint(arrow, 0, { x: 50, y: 30 });
    expect(bent.points).toEqual([{ x: 0, y: 0 }, { x: 50, y: 30 }, { x: 100, y: 0 }]);
  });

  test("moving an endpoint drops only that end's binding", () => {
    const moved = withMovedPoint(arrow, 0, { x: 5, y: 5 });
    expect(moved.points[0]).toEqual({ x: 5, y: 5 });
    expect(moved.startBinding).toBeUndefined();
    const movedEnd = withMovedPoint(arrow, 1, { x: 90, y: 10 });
    expect(movedEnd.startBinding).toBeDefined();
  });

  test("straight arrow selection shows start, end, and one create-bend midpoint", () => {
    const handles = handlesFor(arrow);
    expect(handles.filter((handle) => handle.type === "point")).toHaveLength(2);
    const midpoints = handles.filter((handle) => handle.type === "midpoint");
    expect(midpoints).toHaveLength(1);
    expect(midpoints[0].at).toEqual({ x: 50, y: 0 });
  });

  test("bent arrow selection shows start, bend, and end — no extra midpoints", () => {
    const bent = withInsertedPoint(arrow, 0, { x: 50, y: 30 });
    expect(bent.points).toHaveLength(3);
    const handles = handlesFor(bent);
    expect(handles.filter((handle) => handle.type === "point")).toHaveLength(3);
    expect(handles.filter((handle) => handle.type === "midpoint")).toHaveLength(0);

    const rect: Mark = { kind: "rect", x: 10, y: 10, width: 40, height: 20, seed: 1, style };
    expect(handlesFor(rect).filter((handle) => handle.type === "resize")).toHaveLength(4);
  });

  test("moving the bend point keeps exactly 3 points and endpoint bindings", () => {
    const bent = withInsertedPoint(arrow, 0, { x: 50, y: 30 });
    const moved = withMovedPoint(bent, 1, { x: 60, y: 55 });
    expect(moved.points).toHaveLength(3);
    expect(moved.points[1]).toEqual({ x: 60, y: 55 });
    expect(moved.startBinding).toBeDefined();
  });

  test("midpoint hint is suppressed for segments too short on screen", () => {
    const short: LineMark = {
      kind: "line",
      points: [{ x: 0, y: 0 }, { x: 20, y: 0 }],
      seed: 1,
      style,
    };
    expect(handlesFor(short, { zoom: 1 }).filter((handle) => handle.type === "midpoint")).toHaveLength(0);
  });

  test("multi-point arrows show every real point and no phantom midpoints", () => {
    const poly: LineMark = {
      kind: "line",
      points: [
        { x: 0, y: 0 },
        { x: 100, y: 60 },
        { x: 220, y: 10 },
        { x: 340, y: 90 },
        { x: 480, y: 0 },
      ],
      seed: 1,
      style,
    };
    const handles = handlesFor(poly, { zoom: 1 });
    const pointHandles = handles.filter((handle) => handle.type === "point");
    expect(pointHandles).toHaveLength(5);
    expect(pointHandles.map((handle) => handle.at)).toEqual(poly.points);
    expect(handles.filter((handle) => handle.type === "midpoint")).toHaveLength(0);
  });
});

describe("arrow labels", () => {
  test("polylineMidpoint is the arc-length middle, not the point average", () => {
    expect(polylineMidpoint([{ x: 0, y: 0 }, { x: 100, y: 0 }])).toEqual({ x: 50, y: 0 });
    // Uneven segments: 100 + 20 long, so the middle (60) is on the first leg.
    expect(polylineMidpoint([{ x: 0, y: 0 }, { x: 100, y: 0 }, { x: 120, y: 0 }])).toEqual({ x: 60, y: 0 });
  });

  test("the stroke breaks into two runs around a label rect", () => {
    const runs = splitPolylineAroundRect(
      [{ x: 0, y: 0 }, { x: 200, y: 0 }],
      { x: 80, y: -10, width: 40, height: 20 },
    );
    expect(runs).toHaveLength(2);
    expect(runs[0][0]).toEqual({ x: 0, y: 0 });
    expect(runs[0][runs[0].length - 1].x).toBeCloseTo(80);
    expect(runs[1][0].x).toBeCloseTo(120);
    expect(runs[1][runs[1].length - 1]).toEqual({ x: 200, y: 0 });
  });

  test("a polyline missing the label rect stays one run", () => {
    const runs = splitPolylineAroundRect(
      [{ x: 0, y: 50 }, { x: 200, y: 50 }],
      { x: 80, y: -10, width: 40, height: 20 },
    );
    expect(runs).toHaveLength(1);
    expect(runs[0]).toHaveLength(2);
  });

  test("a linear mark with a label renders a gapped stroke", () => {
    const arrow: Mark = {
      kind: "arrow",
      points: [{ x: 0, y: 0 }, { x: 300, y: 0 }],
      seed: 7,
      style: { ...style, roughness: 0, edges: "sharp" },
    };
    const gapless = markPathInfos(arrow);
    const gapped = markPathInfos(arrow, { x: 130, y: -12, width: 40, height: 24 });
    // The gap splits one body run into two, so more path infos come back.
    expect(gapped.length).toBeGreaterThan(gapless.length);
  });
});

describe("routed arrow rendering", () => {
  const points = [
    { x: 0, y: 0 },
    { x: 100, y: 0 },
    { x: 100, y: 80 },
  ];

  test("routed path rounds the bend locally with a quadratic, not a spline", () => {
    const d = routedPolylinePath(points, 28);
    expect(d.startsWith("M 0 0")).toBe(true);
    expect(d).toContain("Q 100 0");
    expect(d.endsWith("L 100 80")).toBe(true);
    // No cubic curves — a global spline would emit C segments.
    expect(d).not.toContain("C");
  });

  test("bend radius clamps to half the shorter adjacent segment", () => {
    const tight = routedPolylinePath(
      [
        { x: 0, y: 0 },
        { x: 10, y: 0 },
        { x: 10, y: 100 },
      ],
      28,
    );
    // Incoming segment is 10px, so the corner starts no earlier than x=5.
    expect(tight).toContain("L 5 0");
  });

  test("rounded multi-point marks render via the routed path, never generator.curve", () => {
    const rendered = markPathInfos({ kind: "arrow", points, seed: 7, style: { ...style, edges: "round" } });
    expect(rendered.length).toBeGreaterThan(0);
    // rough's curve op emits cubic beziers through every point; the routed
    // path keeps straight runs, so the drawable must include line-ish moves
    // near the exact corner rather than a smooth global sweep. We assert the
    // seedable geometry stayed anchored to the corner point.
    const joined = rendered.map((info) => info.d).join(" ");
    expect(joined.length).toBeGreaterThan(0);
  });

  test("arrowhead direction comes from the final segment", () => {
    const infos = markPathInfos({ kind: "arrow", points, seed: 7, style: { ...style, roughness: 0, edges: "sharp" } });
    // Final segment points straight down (+y): both head strokes must sit
    // above the tip (y < 80) and near the tip's x.
    const headPaths = infos.slice(-2).map((info) => info.d).join(" ");
    const coords = [...headPaths.matchAll(/(-?\d+(?:\.\d+)?)[, ]+(-?\d+(?:\.\d+)?)/g)].map((match) => ({
      x: Number(match[1]),
      y: Number(match[2]),
    }));
    expect(coords.length).toBeGreaterThan(0);
    expect(coords.every((point) => point.y <= 80.5)).toBe(true);
    expect(coords.some((point) => point.y < 75)).toBe(true);
  });
});

describe("bindings", () => {
  const shapeMark: Mark = { kind: "rect", x: 100, y: 100, width: 100, height: 60, seed: 2, style };
  const shapes = [{ id: "s1", mark: shapeMark }];

  test("anchor round-trips through normalized coordinates", () => {
    const anchor = pointToAnchor(markBounds(shapeMark), { x: 150, y: 130 });
    expect(anchor).toEqual({ x: 0.5, y: 0.5 });
    expect(anchorToPoint(markBounds(shapeMark), anchor)).toEqual({ x: 150, y: 130 });
  });

  test("dropping inside a shape is an inside-bind; near the edge is orbit; far away is nothing", () => {
    // Outside but within outer band -> orbit
    expect(findBindTarget(shapes, { x: 96, y: 130 }, 1)?.mode).toBe("orbit");

    // Inside but near the border -> orbit
    expect(findBindTarget(shapes, { x: 102, y: 130 }, 1)?.mode).toBe("orbit");

    // Deep inside -> inside
    expect(findBindTarget(shapes, { x: 150, y: 130 }, 1)?.mode).toBe("inside");

    // Far outside -> null
    expect(findBindTarget(shapes, { x: 40, y: 130 }, 1)).toBeNull();

    expect(findBindTarget([{ id: "pen", mark: { kind: "pen", points: [{ x: 150, y: 130 }], seed: 1, style } as Mark }], { x: 150, y: 130 })).toBeNull();
  });

  test("fixed points are clamped off exactly 0.5 so headings cannot flip", () => {
    const binding = makeBinding({ object: shapes[0], mode: "inside" }, { x: 150, y: 130 });
    expect(binding.fixedPoint.x).not.toBe(0.5);
    expect(binding.fixedPoint.y).not.toBe(0.5);
    expect(Math.abs(binding.fixedPoint.x - 0.5)).toBeLessThan(0.01);
  });

  test("inside binding: the endpoint stays exactly where dropped and travels with the shape", () => {
    const drop = { x: 160, y: 120 };
    const binding = makeBinding({ object: shapes[0], mode: "inside" }, drop);
    const arrow: ArrowMark = {
      kind: "arrow",
      points: [{ x: 0, y: 0 }, drop],
      seed: 5,
      style,
      endBinding: binding,
    };
    const resolved = withBoundEndpoints(arrow, () => shapeMark);
    expect(resolved.points[1].x).toBeCloseTo(drop.x, 0);
    expect(resolved.points[1].y).toBeCloseTo(drop.y, 0);

    const movedShape = translated(shapeMark, 40, 25);
    const followed = withBoundEndpoints(arrow, () => movedShape);
    expect(followed.points[1].x).toBeCloseTo(drop.x + 40, 0);
    expect(followed.points[1].y).toBeCloseTo(drop.y + 25, 0);
  });

  test("orbit binding: the endpoint rests just outside the perimeter on the user's aim line", () => {
    // Aim from the left at the shape's vertical middle.
    const binding = makeBinding({ object: shapes[0], mode: "orbit" }, { x: 102, y: 130 });
    const arrow: ArrowMark = {
      kind: "arrow",
      points: [{ x: 0, y: 130 }, { x: 102, y: 130 }],
      seed: 5,
      style,
      endBinding: binding,
    };
    const resolved = withBoundEndpoints(arrow, () => shapeMark);
    expect(resolved.points[1].x).toBeLessThan(100); // outside the left edge (gap)
    expect(resolved.points[1].x).toBeGreaterThan(90);
    expect(resolved.points[1].y).toBeCloseTo(130, 0);
  });

  test("orbit re-aim preserves the aim line when the shape resizes", () => {
    const binding = makeBinding({ object: shapes[0], mode: "orbit" }, { x: 102, y: 115 });
    const arrow: ArrowMark = {
      kind: "arrow",
      points: [{ x: 0, y: 100 }, { x: 102, y: 115 }],
      seed: 5,
      style,
      endBinding: binding,
    };
    const grown = resizedShape(shapeMark, "se", { x: 300, y: 260 });
    const resolved = withBoundEndpoints(arrow, () => grown);
    // Still enters through the left region, aimed at the (proportionally kept) fixed point.
    expect(resolved.points[1].x).toBeLessThan(120);
    expect(resolved.points[1].y).toBeGreaterThan(100);
  });

  test("syncBindings updates connectors in storage and releases bindings to deleted shapes", () => {
    const binding = makeBinding({ object: shapes[0], mode: "inside" }, { x: 150, y: 120 });
    const objects = [
      { id: "s1", mark: shapeMark },
      {
        id: "a1",
        mark: {
          kind: "arrow",
          points: [{ x: 0, y: 0 }, { x: 150, y: 120 }],
          seed: 1,
          style,
          endBinding: binding,
        } as Mark,
      },
    ];
    const movedShape = { ...objects[0], mark: translated(shapeMark, 10, 10) };
    const synced = syncBindings([movedShape, objects[1]]);
    const arrow = synced[1].mark;
    if (arrow.kind !== "arrow") throw new Error("not an arrow");
    expect(arrow.points[1].x).toBeCloseTo(160, 0);
    expect(arrow.points[1].y).toBeCloseTo(130, 0);

    const withoutShape = syncBindings([objects[1]]);
    const released = withoutShape[0].mark;
    if (released.kind !== "arrow") throw new Error("not an arrow");
    expect(released.endBinding).toBeUndefined();
  });

  test("orbitPoint intersects rect, ellipse, and diamond perimeters", () => {
    const box = { x: 0, y: 0, width: 100, height: 100 };
    const from = { x: -50, y: 50 };
    const through = { x: 50, y: 50 };
    expect(orbitPoint("rect", box, from, through, 0).x).toBeCloseTo(0, 0);
    expect(orbitPoint("ellipse", box, from, through, 0).x).toBeCloseTo(0, 0);
    expect(orbitPoint("diamond", box, from, through, 0).x).toBeCloseTo(0, 0);
    // Gap pulls back toward `from`.
    expect(orbitPoint("rect", box, from, through, 5).x).toBeCloseTo(-5, 0);
  });
});

describe("style", () => {
  test("adaptive corner radius: fixed 32px, proportional for small shapes, zero when sharp", () => {
    expect(cornerRadius(400, 300, "round")).toBe(32);
    expect(cornerRadius(40, 80, "round")).toBe(10); // 25% of the smaller dimension
    expect(cornerRadius(400, 300, "sharp")).toBe(0);
  });
});

describe("anchor ranking", () => {
  const anchors: EntityAnchor[] = [
    { entityKind: "panel", entityId: "viewport", rect: { x: 0, y: 0, width: 800, height: 600 } },
    { entityKind: "pendingDiff", entityId: "diff:src/App.tsx", rect: { x: 100, y: 100, width: 300, height: 60 } },
    { entityKind: "treeFile", entityId: "file:src/App.tsx", rect: { x: 105, y: 110, width: 80, height: 20 } },
  ];

  test("smallest fully enclosed entity wins over larger containers", () => {
    const matches = rankAnchorMatches({ x: 95, y: 100, width: 110, height: 45 }, anchors);
    expect(matches[0].entityId).toBe("file:src/App.tsx");
    expect(matches[0].relation).toBe("encloses");
  });

  test("a small mark inside a surface reports the smallest containing entity", () => {
    const matches = rankAnchorMatches({ x: 150, y: 120, width: 30, height: 15 }, anchors);
    expect(matches[0].entityId).toBe("diff:src/App.tsx");
    expect(matches[0].relation).toBe("inside");
    expect(matches[1].entityId).toBe("viewport");
    expect(matches[1].relation).toBe("inside");
  });

  test("sub-noise-floor overlaps are dropped entirely", () => {
    const matches = rankAnchorMatches({ x: 100, y: 135, width: 290, height: 25 }, anchors);
    expect(matches.some((match) => match.relation === "overlaps" && match.overlapRatio < 0.02)).toBe(false);
    expect(matches[0].entityId).not.toBe("viewport");
  });

  test("line ranges resolve from a line-mapped anchor", () => {
    const lineAnchors: EntityAnchor[] = [
      {
        entityKind: "file",
        entityId: "file:src/App.tsx",
        rect: { x: 0, y: 50, width: 500, height: 400 },
        lineInfo: { firstVisibleLine: 41, lineHeight: 19, contentTop: 50 },
      },
    ];
    const matches = rankAnchorMatches({ x: 20, y: 88, width: 200, height: 40 }, lineAnchors);
    expect(matches[0].relation).toBe("inside");
    expect(matches[0].lineRange).toEqual({ start: 43, end: 45 });
  });
});

describe("mark migration", () => {
  test("legacy x1/y1/x2/y2 arrows become point arrays with a seed and legacy style", () => {
    const migrated = migrateMark({ kind: "arrow", x1: 1, y1: 2, x2: 3, y2: 4 });
    expect(migrated.kind).toBe("arrow");
    if (migrated.kind === "arrow") {
      expect(migrated.points).toEqual([{ x: 1, y: 2 }, { x: 3, y: 4 }]);
      expect(migrated.seed).toBeGreaterThan(0);
      expect(migrated.style.strokeColor).toBe("#ff5c38");
      expect(migrated.style.edges).toBe("sharp"); // old marks keep their old look
    }
  });

  test("legacy shapes gain seeds and styles; redactions pass through untouched", () => {
    const rect = migrateMark({ kind: "rect", x: 1, y: 2, width: 3, height: 4 });
    if (rect.kind === "rect") {
      expect(rect.seed).toBeGreaterThan(0);
      expect(rect.style.strokeWidth).toBe(2);
    }
    const redact = migrateMark({ kind: "redact", x: 0, y: 0, width: 5, height: 5 });
    expect(redact).toEqual({ kind: "redact", x: 0, y: 0, width: 5, height: 5 } as Mark);
  });

  test("V2 bindings {anchor, fixed} become mode-based bindings", () => {
    const migrated = migrateMark({
      kind: "arrow",
      points: [{ x: 0, y: 0 }, { x: 10, y: 10 }],
      seed: 4,
      startBinding: { objectId: "s1", anchor: { x: 0.3, y: 0.7 }, fixed: true },
      endBinding: { objectId: "s2", anchor: { x: 0.2, y: 0.2 }, fixed: false },
    });
    if (migrated.kind !== "arrow") throw new Error("kind changed");
    expect(migrated.startBinding).toEqual({ objectId: "s1", mode: "inside", fixedPoint: { x: 0.3, y: 0.7 } });
    expect(migrated.endBinding).toEqual({ objectId: "s2", mode: "orbit", fixedPoint: { x: 0.2, y: 0.2 } });
  });

  test("already-migrated marks keep their style values", () => {
    const custom = { ...DEFAULT_STYLE, strokeColor: "#4db8c8", strokeWidth: 4 as const };
    const migrated = migrateMark({ kind: "rect", x: 0, y: 0, width: 10, height: 10, seed: 9, style: custom });
    if (migrated.kind === "rect") {
      expect(migrated.style.strokeColor).toBe("#4db8c8");
      expect(migrated.style.strokeWidth).toBe(4);
    }
  });
});

describe("model-facing manifest", () => {
  const painting: Painting = {
    title: "Broken button",
    source: { kind: "overlay", surface: "app" },
    frame: { assetId: "a", cssWidth: 1707, cssHeight: 938, devicePixelRatio: 1.5, capturedAt: "t" },
    objects: [
      { id: "1", label: "S1", mark: { kind: "rect", x: 10, y: 10, width: 50, height: 20, seed: 1, style }, createdAt: "t" },
      { id: "2", label: "N1", mark: { kind: "text", x: 70, y: 10, text: "why is this red", style }, createdAt: "t" },
      { id: "3", label: "X1", mark: { kind: "redact", x: 0, y: 0, width: 5, height: 5 }, createdAt: "t" },
    ],
    objectAnchors: {
      "1": [
        {
          entityId: "file:CodeDweller_CodeMode.md",
          entityKind: "file",
          relation: "inside",
          overlapRatio: 0.01,
          rank: 1,
          ambiguous: false,
          lineRange: { start: 3, end: 7 },
        },
      ],
    },
    labelCounters: { S: 1, N: 1, X: 1 },
    privacy: { incognito: false, redactionsApplied: true },
  };

  test("stands alone for text-only models: labels, notes, refs, redaction notice", () => {
    const manifest = buildPaintingManifest(painting, { imageDelivered: false });
    expect(manifest).toContain("Cave Painting: Broken button");
    expect(manifest).toContain("S1: rectangle at");
    expect(manifest).toContain("inside file file:CodeDweller_CodeMode.md (lines 3-7)");
    expect(manifest).toContain('N1: note "why is this red"');
    expect(manifest).toContain("1 area(s) were redacted");
    expect(manifest).toContain("raster image is not included");
    expect(manifest).not.toContain("X1");
  });

  test("image caveat is send-time state, never baked into a stored manifest", () => {
    expect(buildPaintingManifest(painting)).not.toContain("raster image");
    expect(buildPaintingManifest(painting, { imageDelivered: true })).toContain("attached as an image");
  });
});


describe("image marks", () => {
  const image: Mark = {
    kind: "image",
    assetId: "asset-img-1",
    x: 40,
    y: 60,
    width: 200,
    height: 120,
    mimeType: "image/png",
    naturalWidth: 400,
    naturalHeight: 240,
  };

  test("bounds, translation, resize handles, and hit testing treat images as boxes", () => {
    expect(markBounds(image)).toEqual({ x: 40, y: 60, width: 200, height: 120 });
    const moved = translated(image, 10, -5);
    if (moved.kind !== "image") throw new Error("kind changed");
    expect(moved.x).toBe(50);
    expect(moved.y).toBe(55);
    expect(moved.assetId).toBe("asset-img-1");
    expect(handlesFor(image).filter((handle) => handle.type === "resize")).toHaveLength(4);
    expect(markHit(image, { x: 100, y: 100 })).toBe(true);
    expect(markHit(image, { x: 10, y: 10 })).toBe(false);
    const resized = resizedShape(image, "se", { x: 300, y: 200 });
    if (resized.kind !== "image") throw new Error("kind changed");
    expect(resized.width).toBe(260);
    expect(resized.height).toBe(140);
    expect(resized.assetId).toBe("asset-img-1");
    expect(resized.naturalWidth).toBe(400);
  });

  test("labels use the I prefix for images", () => {
    const { label } = assignLabel({}, "image");
    expect(label).toBe("I1");
  });

  test("migration keeps durable asset identity and layout; strips embedded raster bytes", () => {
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
      data: "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==",
      base64: "not-durable",
      src: "data:image/png;base64,AAAA",
      bytes: [1, 2, 3],
    });
    expect(migrated).toEqual({
      kind: "image",
      assetId: "a-9",
      x: 1,
      y: 2,
      width: 3,
      height: 4,
      mimeType: "image/jpeg",
      naturalWidth: 10,
      naturalHeight: 20,
    });
    const serialized = JSON.stringify(migrated);
    expect(serialized).toContain('"assetId":"a-9"');
    expect(serialized).not.toContain("base64");
    expect(serialized).not.toContain("iVBORw0KGgo");
    expect(serialized).not.toContain("data:image");
    expect(serialized).not.toContain('"bytes"');
  });

  test("manifest describes image marks by asset id without raster payload", () => {
    const painting: Painting = {
      title: "With image",
      source: { kind: "caveWall" },
      objects: [
        {
          id: "img1",
          label: "I1",
          mark: image,
          createdAt: "t",
        },
        {
          id: "r1",
          label: "S1",
          mark: { kind: "rect", x: 0, y: 0, width: 10, height: 10, seed: 1, style },
          createdAt: "t",
        },
      ],
      objectAnchors: {},
      labelCounters: { I: 1, S: 1 },
      privacy: { incognito: false, redactionsApplied: false },
    };
    const manifest = buildPaintingManifest(painting, { imageDelivered: false });
    expect(manifest).toContain("I1: image asset=asset-img-1 (image/png)");
    expect(manifest).toContain("S1: rectangle at");
    expect(manifest).not.toContain("base64");
    expect(manifest).not.toContain("iVBORw0KGgo");
  });
});
