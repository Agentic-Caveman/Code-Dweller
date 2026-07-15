/**
 * Cave Paintings geometry: the interaction math for Excalidraw-grade marks.
 *
 * Contract (V3): stored geometry is the ONLY geometry. Bindings mutate a
 * connector's points when their inputs change (`syncBindings` at write time);
 * nothing is re-derived at render time, so handles, hit tests, and strokes
 * can never disagree.
 *
 * Marks are multi-point where it matters: lines and arrows carry a `points`
 * array (2..n). All coordinates are frame-space CSS pixels. Every mutable
 * operation here is pure — callers own state.
 */

export type Point = { x: number; y: number };

export interface Rect {
  x: number;
  y: number;
  width: number;
  height: number;
}

// ---------------------------------------------------------------------------
// Style
// ---------------------------------------------------------------------------

export type StrokeWidth = 1 | 2 | 4;
export type StrokeStyle = "solid" | "dashed" | "dotted";
export type FillStyle = "hachure" | "solid";
export type Roughness = 0 | 1 | 2;
export type Edges = "sharp" | "round";
export type FontSize = 16 | 20 | 28 | 36;

export interface MarkStyle {
  strokeColor: string;
  /** "transparent" means no fill. */
  backgroundColor: string;
  fillStyle: FillStyle;
  strokeWidth: StrokeWidth;
  strokeStyle: StrokeStyle;
  roughness: Roughness;
  edges: Edges;
  /** 0..100 */
  opacity: number;
  fontSize: FontSize;
}

export const INK = "#ff5c38";
export const CHALK_WHITE = "#e8ecf1";

export const DEFAULT_STYLE: MarkStyle = {
  strokeColor: CHALK_WHITE,
  backgroundColor: "transparent",
  fillStyle: "hachure",
  strokeWidth: 2,
  strokeStyle: "solid",
  roughness: 1,
  edges: "round",
  opacity: 100,
  fontSize: 20,
};

/** Fill a partial/unknown style with defaults (persistence migration path). */
export function normalizeStyle(raw: unknown, fallback: Partial<MarkStyle> = {}): MarkStyle {
  const source = (raw ?? {}) as Partial<MarkStyle>;
  return { ...DEFAULT_STYLE, ...fallback, ...source };
}

export function lineHeightFor(fontSize: number): number {
  return Math.round(fontSize * 1.35);
}

function charAdvanceFor(fontSize: number): number {
  return fontSize * 0.62;
}

// ---------------------------------------------------------------------------
// Marks
// ---------------------------------------------------------------------------

export interface Binding {
  /** Object id of the bound shape. */
  objectId: string;
  /**
   * "inside": the endpoint rests exactly at `fixedPoint` (shape-local 0..1)
   * and travels with the shape — how you point AT something inside a box.
   * "orbit": the endpoint rests on the shape's perimeter plus a small gap,
   * on the line from the connector's neighboring point through `fixedPoint`,
   * so the user's aim is preserved (never re-centered).
   */
  mode: "inside" | "orbit";
  fixedPoint: Point;
}

export type ShapeKind = "rect" | "ellipse" | "diamond";

export type LinearMarkBase = {
  points: Point[];
  seed: number;
  style: MarkStyle;
  startBinding?: Binding;
  endBinding?: Binding;
};

export type ArrowMark = LinearMarkBase & { kind: "arrow" };
export type LineMark = LinearMarkBase & { kind: "line" };
export type LinearMark = ArrowMark | LineMark;

/**
 * Placed image mark. Raster bytes live in the painting asset store under
 * `assetId` — never embed base64 or other pixel payloads in painting JSON.
 * `mimeType` / natural size are presentation metadata for decoding and UI;
 * layout is `x,y,width,height` in frame CSS pixels.
 */
export type ImageMark = {
  kind: "image";
  assetId: string;
  x: number;
  y: number;
  width: number;
  height: number;
  mimeType: string;
  naturalWidth: number;
  naturalHeight: number;
};

export type Mark =
  | { kind: "pen"; points: Point[]; seed: number; style: MarkStyle }
  | { kind: ShapeKind; x: number; y: number; width: number; height: number; seed: number; style: MarkStyle }
  | { kind: "redact"; x: number; y: number; width: number; height: number }
  | LinearMark
  | { kind: "text"; x: number; y: number; text: string; containerId?: string; style: MarkStyle }
  | ImageMark;

export function isLinear(mark: Mark): mark is LinearMark {
  return mark.kind === "arrow" || mark.kind === "line";
}

export function isShape(mark: Mark): mark is Extract<Mark, { kind: ShapeKind }> {
  return mark.kind === "rect" || mark.kind === "ellipse" || mark.kind === "diamond";
}

/** True when the mark is a placed image (box geometry, no stroke style). */
export function isImage(mark: Mark): mark is ImageMark {
  return mark.kind === "image";
}

export function styleOf(mark: Mark): MarkStyle {
  return mark.kind === "redact" || mark.kind === "image" ? DEFAULT_STYLE : mark.style ?? DEFAULT_STYLE;
}

export function markBounds(mark: Mark): Rect {
  if (mark.kind === "pen" || isLinear(mark)) {
    const xs = mark.points.map((point) => point.x);
    const ys = mark.points.map((point) => point.y);
    const minX = Math.min(...xs);
    const minY = Math.min(...ys);
    return { x: minX, y: minY, width: Math.max(...xs) - minX, height: Math.max(...ys) - minY };
  }
  if (mark.kind === "text") {
    const fontSize = styleOf(mark).fontSize;
    const lines = mark.text.split("\n");
    const widest = Math.max(1, ...lines.map((line) => line.length));
    return {
      x: mark.x,
      y: mark.y,
      width: Math.max(24, widest * charAdvanceFor(fontSize)),
      height: lines.length * lineHeightFor(fontSize),
    };
  }
  return { x: mark.x, y: mark.y, width: mark.width, height: mark.height };
}

export function translated(mark: Mark, dx: number, dy: number): Mark {
  if (mark.kind === "pen" || isLinear(mark)) {
    const moved = { ...mark, points: mark.points.map((point) => ({ x: point.x + dx, y: point.y + dy })) };
    // Dragging a connector's body is a deliberate "take it elsewhere" — the
    // predictable outcome is a free connector, not a snap-back.
    if (isLinear(moved)) return { ...moved, startBinding: undefined, endBinding: undefined };
    return moved;
  }
  return { ...mark, x: mark.x + dx, y: mark.y + dy };
}

// ---------------------------------------------------------------------------
// Shape interior / perimeter math
// ---------------------------------------------------------------------------

function shapeCenter(shape: Rect): Point {
  return { x: shape.x + shape.width / 2, y: shape.y + shape.height / 2 };
}

function inflated(box: Rect, by: number): Rect {
  return { x: box.x - by, y: box.y - by, width: box.width + by * 2, height: box.height + by * 2 };
}

/** Exact interior test per shape kind (inflate/deflate via `box`). */
export function insideShape(kind: ShapeKind, box: Rect, point: Point): boolean {
  const halfW = Math.max(1e-6, box.width / 2);
  const halfH = Math.max(1e-6, box.height / 2);
  const center = shapeCenter(box);
  const dx = point.x - center.x;
  const dy = point.y - center.y;
  if (kind === "ellipse") return (dx * dx) / (halfW * halfW) + (dy * dy) / (halfH * halfH) <= 1;
  if (kind === "diamond") return Math.abs(dx) / halfW + Math.abs(dy) / halfH <= 1;
  return Math.abs(dx) <= halfW && Math.abs(dy) <= halfH;
}

/** Denormalize a shape-local anchor (0..1) to frame coordinates. */
export function anchorToPoint(shape: Rect, anchor: Point): Point {
  return { x: shape.x + anchor.x * shape.width, y: shape.y + anchor.y * shape.height };
}

/** Normalize a frame point into shape-local 0..1 coordinates (clamped). */
export function pointToAnchor(shape: Rect, point: Point): Point {
  return {
    x: shape.width > 0 ? Math.min(1, Math.max(0, (point.x - shape.x) / shape.width)) : 0.5,
    y: shape.height > 0 ? Math.min(1, Math.max(0, (point.y - shape.y) / shape.height)) : 0.5,
  };
}

/** Keep fixed points off exactly 0.5 so aim headings can't flip on noise. */
function clampFixedCoord(value: number): number {
  if (Math.abs(value - 0.5) < 0.004) return value >= 0.5 ? 0.504 : 0.496;
  return value;
}

/**
 * First intersection of the ray `from → through` with the shape perimeter,
 * pulled back by `gap` toward `from`. Falls back to `through` when the ray
 * never crosses the perimeter (e.g. both points inside).
 */
export function orbitPoint(kind: ShapeKind, box: Rect, from: Point, through: Point, gap: number): Point {
  let dx = through.x - from.x;
  let dy = through.y - from.y;
  if (dx === 0 && dy === 0) dx = 1;
  const length = Math.sqrt(dx * dx + dy * dy);
  const center = shapeCenter(box);
  const halfW = Math.max(1e-6, box.width / 2);
  const halfH = Math.max(1e-6, box.height / 2);
  const fx = from.x - center.x;
  const fy = from.y - center.y;

  const candidates: number[] = [];
  if (kind === "ellipse") {
    // ((fx+t·dx)/a)² + ((fy+t·dy)/b)² = 1
    const A = (dx * dx) / (halfW * halfW) + (dy * dy) / (halfH * halfH);
    const B = 2 * ((fx * dx) / (halfW * halfW) + (fy * dy) / (halfH * halfH));
    const C = (fx * fx) / (halfW * halfW) + (fy * fy) / (halfH * halfH) - 1;
    const disc = B * B - 4 * A * C;
    if (disc >= 0 && A !== 0) {
      const root = Math.sqrt(disc);
      candidates.push((-B - root) / (2 * A), (-B + root) / (2 * A));
    }
  } else {
    // Rect and diamond are both 4 segments; intersect each.
    const corners: Point[] =
      kind === "diamond"
        ? [
            { x: center.x, y: box.y },
            { x: box.x + box.width, y: center.y },
            { x: center.x, y: box.y + box.height },
            { x: box.x, y: center.y },
          ]
        : [
            { x: box.x, y: box.y },
            { x: box.x + box.width, y: box.y },
            { x: box.x + box.width, y: box.y + box.height },
            { x: box.x, y: box.y + box.height },
          ];
    for (let index = 0; index < 4; index++) {
      const a = corners[index];
      const b = corners[(index + 1) % 4];
      const ex = b.x - a.x;
      const ey = b.y - a.y;
      const denominator = dx * ey - dy * ex;
      if (Math.abs(denominator) < 1e-9) continue;
      const t = ((a.x - from.x) * ey - (a.y - from.y) * ex) / denominator;
      const u = ((a.x - from.x) * dy - (a.y - from.y) * dx) / denominator;
      if (u >= -1e-6 && u <= 1 + 1e-6) candidates.push(t);
    }
  }

  const hits = candidates.filter((t) => t > 1e-6).sort((a, b) => a - b);
  if (hits.length === 0) return through;
  const t = hits[0];
  const scale = Math.max(0, t - gap / length);
  return { x: from.x + dx * scale, y: from.y + dy * scale };
}

// ---------------------------------------------------------------------------
// Binding resolution (write-time, never render-time)
// ---------------------------------------------------------------------------

export interface BindableObject {
  id: string;
  mark: Mark;
}

/** Screen-constant band around the outline that triggers orbit binding. */
export function bindBandFor(zoom: number): number {
  return Math.min(30, Math.max(15, 15 / (zoom * 1.5)));
}

export interface BindTarget {
  object: BindableObject;
  mode: "inside" | "orbit";
}

/**
 * Find a bind candidate for a connector endpoint. Anywhere INSIDE a shape is
 * an inside-bind (the endpoint will stay exactly where dropped); a band
 * around the outline is an orbit-bind (endpoint rests on the perimeter,
 * aimed where the user pointed).
 */
export function findBindTarget(objects: BindableObject[], point: Point, zoom = 1): BindTarget | null {
  const band = bindBandFor(zoom);

  for (let index = objects.length - 1; index >= 0; index--) {
    const candidate = objects[index];
    if (!isShape(candidate.mark)) continue;

    const box = markBounds(candidate.mark);
    const outer = inflated(box, band);

    // Outside the outer band means no binding candidate.
    if (!insideShape(candidate.mark.kind, outer, point)) continue;

    const insideOriginal = insideShape(candidate.mark.kind, box, point);

    // Outside the real shape but inside the outer band = orbit.
    if (!insideOriginal) {
      return { object: candidate, mode: "orbit" };
    }

    const inner = inflated(box, -band);

    // Inside the real shape but not deep enough to survive the inward band = orbit.
    // This is the important V3 rule: the outline band includes the inside edge too.
    if (inner.width > 0 && inner.height > 0 && !insideShape(candidate.mark.kind, inner, point)) {
      return { object: candidate, mode: "orbit" };
    }

    // Tiny shapes may not have a valid inner box after shrinking. In that case,
    // use the original inside test as the least surprising fallback.
    return { object: candidate, mode: "inside" };
  }

  return null;
}

export function makeBinding(target: BindTarget, point: Point): Binding {
  const anchor = pointToAnchor(markBounds(target.object.mark), point);
  return {
    objectId: target.object.id,
    mode: target.mode,
    fixedPoint: { x: clampFixedCoord(anchor.x), y: clampFixedCoord(anchor.y) },
  };
}

const ORBIT_BASE_GAP = 5;

/**
 * Recompute a connector's bound endpoints from current shape geometry.
 * Inside bindings resolve to the stored fixed point exactly; orbit bindings
 * intersect (neighbor → fixedPoint) with the perimeter plus a gap.
 */
export function withBoundEndpoints(
  mark: LinearMark,
  lookup: (objectId: string) => Mark | undefined,
): LinearMark {
  const points = [...mark.points];
  let changed = false;
  const apply = (binding: Binding | undefined, endIndex: number, neighborIndex: number) => {
    if (!binding) return binding;
    const target = lookup(binding.objectId);
    if (!target || !isShape(target)) return undefined; // bound shape is gone — release
    const box = markBounds(target);
    const fixed = anchorToPoint(box, binding.fixedPoint);
    const next =
      binding.mode === "inside"
        ? fixed
        : orbitPoint(target.kind, box, points[neighborIndex], fixed, ORBIT_BASE_GAP + styleOf(target).strokeWidth / 2);
    if (next.x !== points[endIndex].x || next.y !== points[endIndex].y) {
      points[endIndex] = next;
      changed = true;
    }
    return binding;
  };
  const startBinding = apply(mark.startBinding, 0, Math.min(1, points.length - 1));
  const endBinding = apply(mark.endBinding, points.length - 1, Math.max(0, points.length - 2));
  if (!changed && startBinding === mark.startBinding && endBinding === mark.endBinding) return mark;
  return { ...mark, points, startBinding, endBinding };
}

/** Re-sync every connector's bound endpoints against current shapes. */
export function syncBindings<T extends { id: string; mark: Mark }>(objects: T[]): T[] {
  const lookup = (id: string) => objects.find((object) => object.id === id)?.mark;
  let changed = false;
  const next = objects.map((object) => {
    if (!isLinear(object.mark)) return object;
    const synced = withBoundEndpoints(object.mark, lookup);
    if (synced === object.mark) return object;
    changed = true;
    return { ...object, mark: synced };
  });
  return changed ? next : objects;
}

// ---------------------------------------------------------------------------
// Handles (selection interaction model)
// ---------------------------------------------------------------------------

export type Handle =
  | { type: "point"; index: number; at: Point }
  | { type: "midpoint"; afterIndex: number; at: Point }
  | { type: "resize"; corner: "nw" | "ne" | "sw" | "se"; at: Point };

/** Segments shorter than this on screen don't get midpoint hints. */
const MIDPOINT_MIN_SEGMENT = 40;

/**
 * Handles for the currently selected mark. Linear marks show EVERY actual
 * point as a handle on plain selection — no hidden edit mode, and no phantom
 * segment midpoints on multi-point arrows. The only midpoint handle is the
 * create-bend hint on a straight 2-point arrow; further bends come from
 * click-click drawing.
 */
export function handlesFor(mark: Mark, options?: { zoom?: number }): Handle[] {
  const zoom = options?.zoom ?? 1;
  if (isLinear(mark)) {
    const handles: Handle[] = mark.points.map((point, index) => ({ type: "point", index, at: point }));
    if (mark.points.length === 2) {
      const [a, b] = mark.points;
      if (Math.hypot(b.x - a.x, b.y - a.y) * zoom >= MIDPOINT_MIN_SEGMENT) {
        handles.push({ type: "midpoint", afterIndex: 0, at: { x: (a.x + b.x) / 2, y: (a.y + b.y) / 2 } });
      }
    }
    return handles;
  }
  if (isShape(mark) || mark.kind === "redact" || mark.kind === "image") {
    const box = markBounds(mark);
    return [
      { type: "resize", corner: "nw", at: { x: box.x, y: box.y } },
      { type: "resize", corner: "ne", at: { x: box.x + box.width, y: box.y } },
      { type: "resize", corner: "sw", at: { x: box.x, y: box.y + box.height } },
      { type: "resize", corner: "se", at: { x: box.x + box.width, y: box.y + box.height } },
    ];
  }
  return [];
}

/** Screen-constant grab radius (Excalidraw's POINT_HANDLE_SIZE + 1). */
export function handleTolerance(zoom: number): number {
  return 11 / zoom;
}

export function hitHandle(handles: Handle[], point: Point, tolerance: number): Handle | null {
  for (const handle of handles) {
    if (Math.abs(handle.at.x - point.x) <= tolerance && Math.abs(handle.at.y - point.y) <= tolerance) {
      return handle;
    }
  }
  return null;
}

/** Apply a resize-corner drag to a shape/redact/image mark. */
export function resizedShape(mark: Mark, corner: "nw" | "ne" | "sw" | "se", to: Point): Mark {
  if (!isShape(mark) && mark.kind !== "redact" && mark.kind !== "image") return mark;
  let { x, y } = mark;
  let right = mark.x + mark.width;
  let bottom = mark.y + mark.height;
  if (corner === "nw") ({ x, y } = to);
  if (corner === "ne") (right = to.x), (y = to.y);
  if (corner === "sw") (x = to.x), (bottom = to.y);
  if (corner === "se") (right = to.x), (bottom = to.y);
  return {
    ...mark,
    x: Math.min(x, right),
    y: Math.min(y, bottom),
    width: Math.abs(right - x),
    height: Math.abs(bottom - y),
  };
}

/** Move one point of a linear mark (drops the binding on that end — the user grabbed it). */
export function withMovedPoint(
  mark: LinearMark,
  index: number,
  to: Point,
): LinearMark {
  const points = mark.points.map((point, i) => (i === index ? to : point));
  return {
    ...mark,
    points,
    startBinding: index === 0 ? undefined : mark.startBinding,
    endBinding: index === mark.points.length - 1 ? undefined : mark.endBinding,
  };
}

/** Insert a bend point after `afterIndex` (grabbing a midpoint handle). */
export function withInsertedPoint(
  mark: LinearMark,
  afterIndex: number,
  at: Point,
): LinearMark {
  const points = [...mark.points.slice(0, afterIndex + 1), at, ...mark.points.slice(afterIndex + 1)];
  return { ...mark, points };
}

// ---------------------------------------------------------------------------
// Distance-based hit testing (bounding boxes feel wrong for sparse strokes)
// ---------------------------------------------------------------------------

function segmentDistance(point: Point, a: Point, b: Point): number {
  const abx = b.x - a.x;
  const aby = b.y - a.y;
  const lengthSq = abx * abx + aby * aby;
  const t = lengthSq === 0 ? 0 : Math.min(1, Math.max(0, ((point.x - a.x) * abx + (point.y - a.y) * aby) / lengthSq));
  const px = a.x + t * abx;
  const py = a.y + t * aby;
  return Math.sqrt((point.x - px) ** 2 + (point.y - py) ** 2);
}

function polylineDistance(point: Point, points: Point[]): number {
  let best = Number.POSITIVE_INFINITY;
  for (let index = 0; index < points.length - 1; index++) {
    best = Math.min(best, segmentDistance(point, points[index], points[index + 1]));
  }
  return points.length === 1 ? segmentDistance(point, points[0], points[0]) : best;
}

const HIT_TOLERANCE = 8;

/**
 * True when the point touches the mark's actual geometry. Excalidraw's
 * selection rule: transparent shapes hit only near their border (so stacked
 * marks don't fight); filled shapes hit anywhere inside.
 */
export function markHit(mark: Mark, point: Point): boolean {
  if (mark.kind === "pen" || isLinear(mark)) {
    return polylineDistance(point, mark.points) <= Math.max(HIT_TOLERANCE, styleOf(mark).strokeWidth + 5);
  }
  const box = markBounds(mark);
  if (mark.kind === "text" || mark.kind === "redact" || mark.kind === "image") {
    return (
      point.x >= box.x - 4 && point.x <= box.x + box.width + 4 && point.y >= box.y - 4 && point.y <= box.y + box.height + 4
    );
  }
  const withinOuter = insideShape(mark.kind, inflated(box, HIT_TOLERANCE), point);
  if (!withinOuter) return false;
  if (styleOf(mark).backgroundColor !== "transparent") return true;
  const inner = inflated(box, -HIT_TOLERANCE);
  if (inner.width <= 0 || inner.height <= 0) return true;
  return !insideShape(mark.kind, inner, point);
}

export function hitTestMarks(marks: Mark[], point: Point): number {
  for (let index = marks.length - 1; index >= 0; index--) {
    if (markHit(marks[index], point)) return index;
  }
  return -1;
}

// ---------------------------------------------------------------------------
// Rounded corners
// ---------------------------------------------------------------------------

/** Excalidraw's adaptive radius: fixed 32px, proportional 25% for small shapes. */
export function cornerRadius(width: number, height: number, edges: Edges): number {
  if (edges !== "round") return 0;
  return Math.min(32, Math.min(Math.abs(width), Math.abs(height)) * 0.25);
}

export function newSeed(): number {
  return Math.floor(Math.random() * 2 ** 31);
}

// ---------------------------------------------------------------------------
// Routed linear marks (Excalidraw-style bent arrows)
// ---------------------------------------------------------------------------

/** Bend corner radius before clamping to half the adjacent segment length. */
export const BEND_RADIUS = 28;

/** Arc-length midpoint of a polyline — the anchor for a linear mark's label. */
export function polylineMidpoint(points: Point[]): Point {
  if (points.length === 0) return { x: 0, y: 0 };
  if (points.length === 1) return points[0];
  const lengths: number[] = [0];
  for (let index = 1; index < points.length; index++) {
    lengths.push(lengths[index - 1] + Math.hypot(points[index].x - points[index - 1].x, points[index].y - points[index - 1].y));
  }
  const half = lengths[lengths.length - 1] / 2;
  for (let index = 1; index < points.length; index++) {
    if (lengths[index] < half) continue;
    const segment = lengths[index] - lengths[index - 1];
    const t = segment === 0 ? 0 : (half - lengths[index - 1]) / segment;
    const a = points[index - 1];
    const b = points[index];
    return { x: a.x + (b.x - a.x) * t, y: a.y + (b.y - a.y) * t };
  }
  return points[points.length - 1];
}

/** Liang-Barsky: the [t0, t1] span of segment a→b that lies inside `rect`. */
function segmentRectSpan(a: Point, b: Point, rect: Rect): [number, number] | null {
  const dx = b.x - a.x;
  const dy = b.y - a.y;
  let t0 = 0;
  let t1 = 1;
  const clips: Array<[number, number]> = [
    [-dx, a.x - rect.x],
    [dx, rect.x + rect.width - a.x],
    [-dy, a.y - rect.y],
    [dy, rect.y + rect.height - a.y],
  ];
  for (const [p, q] of clips) {
    if (p === 0) {
      if (q < 0) return null;
      continue;
    }
    const t = q / p;
    if (p < 0) {
      if (t > t1) return null;
      if (t > t0) t0 = t;
    } else {
      if (t < t0) return null;
      if (t < t1) t1 = t;
    }
  }
  return t0 <= t1 ? [t0, t1] : null;
}

/**
 * Split a polyline into the runs that lie OUTSIDE `rect` — how a connector's
 * stroke breaks around its label instead of striking through the text.
 * Returns an empty array when the whole polyline is swallowed by the rect.
 */
export function splitPolylineAroundRect(points: Point[], rect: Rect): Point[][] {
  if (points.length < 2) return [points];
  const lerp = (a: Point, b: Point, t: number): Point => ({ x: a.x + (b.x - a.x) * t, y: a.y + (b.y - a.y) * t });
  const startsInside =
    points[0].x >= rect.x && points[0].x <= rect.x + rect.width && points[0].y >= rect.y && points[0].y <= rect.y + rect.height;
  const pieces: Point[][] = [];
  let current: Point[] = startsInside ? [] : [points[0]];
  let inside = startsInside;
  for (let index = 0; index < points.length - 1; index++) {
    const a = points[index];
    const b = points[index + 1];
    const span = segmentRectSpan(a, b, rect);
    if (!span) {
      if (!inside) current.push(b);
      continue;
    }
    const [t0, t1] = span;
    if (!inside) {
      if (t0 > 1e-4) current.push(lerp(a, b, t0));
      if (current.length > 1) pieces.push(current);
      current = [];
      inside = true;
    }
    if (t1 < 1 - 1e-4) {
      current = [lerp(a, b, t1), b];
      inside = false;
    }
  }
  if (!inside && current.length > 1) pieces.push(current);
  return pieces;
}

/**
 * SVG path through the points with each interior corner rounded locally by a
 * quadratic curve — a routed arrow, never a global spline. The radius clamps
 * to half of each adjacent segment so corners can't overshoot.
 */
export function routedPolylinePath(points: Point[], radius: number): string {
  if (points.length === 0) return "";
  if (points.length === 1) return `M ${points[0].x} ${points[0].y}`;
  let d = `M ${points[0].x} ${points[0].y}`;
  for (let index = 1; index < points.length - 1; index++) {
    const prev = points[index - 1];
    const corner = points[index];
    const next = points[index + 1];
    const inLen = Math.hypot(corner.x - prev.x, corner.y - prev.y);
    const outLen = Math.hypot(next.x - corner.x, next.y - corner.y);
    const r = Math.min(radius, inLen / 2, outLen / 2);
    if (r < 0.5 || inLen < 1e-6 || outLen < 1e-6) {
      d += ` L ${corner.x} ${corner.y}`;
      continue;
    }
    const inPoint = {
      x: corner.x - ((corner.x - prev.x) / inLen) * r,
      y: corner.y - ((corner.y - prev.y) / inLen) * r,
    };
    const outPoint = {
      x: corner.x + ((next.x - corner.x) / outLen) * r,
      y: corner.y + ((next.y - corner.y) / outLen) * r,
    };
    d += ` L ${inPoint.x} ${inPoint.y} Q ${corner.x} ${corner.y}, ${outPoint.x} ${outPoint.y}`;
  }
  const last = points[points.length - 1];
  d += ` L ${last.x} ${last.y}`;
  return d;
}
