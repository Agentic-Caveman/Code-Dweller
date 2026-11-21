import { type ReactNode } from "react";
import rough from "roughjs/bin/rough";
import type { Options } from "roughjs/bin/core";
import { getStroke } from "perfect-freehand";
import {
  BEND_RADIUS,
  cornerRadius,
  isLinear,
  lineHeightFor,
  markBounds,
  polylineMidpoint,
  routedPolylinePath,
  splitPolylineAroundRect,
  styleOf,
  type ImageMark,
  type LinearMark,
  type Mark,
  type MarkStyle,
  type Point,
  type Rect,
} from "../../lib/paintingGeometry";

export { INK } from "../../lib/paintingGeometry";
/**
 * Hand-drawn identity: Segoe Print ships with Windows (the app's target),
 * Comic Sans is the fallback, cursive the last resort. Canvas bake uses the
 * same stack so exports match the screen.
 */
export const HAND_FONT_FAMILY = '"Segoe Print", "Comic Sans MS", cursive';

export function handFontCanvas(fontSize: number): string {
  return `${fontSize}px "Segoe Print", "Comic Sans MS", cursive`;
}

/**
 * Resolved raster for an image mark. Callers load via paintingReadAsset (or a
 * cache) and pass PNG-normalized (or original mime) data URLs / base64.
 * Missing assets must surface as `{ status: "unavailable" }` — never throw.
 */
export type ResolvedImageAsset =
  | { status: "ready"; dataUrl: string }
  | { status: "unavailable"; reason?: string }
  | { status: "loading" };

/** Look up a painting asset by id for live SVG. Sync map/cache from PaintingLayer. */
export type ResolveImageAsset = (assetId: string) => ResolvedImageAsset | undefined;

/** Async resolver for bake / thumbnail / Send to Agent (may call paintingReadAsset). */
export type ResolveImageAssetAsync = (assetId: string) => Promise<ResolvedImageAsset | undefined>;

/** Build a data URL from raw base64 (PNG-normalized assets preferred). */
export function imageAssetDataUrl(base64: string, mimeType = "image/png"): string {
  const mime = mimeType && mimeType.includes("/") ? mimeType : "image/png";
  if (base64.startsWith("data:")) return base64;
  return `data:${mime};base64,${base64}`;
}

/** Deterministic unavailable placeholder (shared live + bake styling). */
export const IMAGE_UNAVAILABLE = {
  fill: "rgba(40, 42, 48, 0.92)",
  stroke: "rgba(232, 236, 241, 0.45)",
  strokeWidth: 1.5,
  dash: "6 4",
  label: "Image unavailable",
  labelColor: "rgba(232, 236, 241, 0.7)",
} as const;

const generator = rough.generator();

/**
 * Excalidraw's wobble discipline: the seed keeps it stable, preserveVertices
 * keeps endpoints/corners exact below cartoonist sloppiness (so handles sit
 * ON the stroke), and roughness scales down for small marks so they never
 * look mangled.
 */
function roughOptions(mark: { seed: number; style: MarkStyle }, sizeHint?: number): Options {
  const style = mark.style;
  const nonSolid = style.strokeStyle !== "solid";
  let roughness: number = style.roughness;
  if (sizeHint !== undefined && sizeHint < 40) {
    roughness = Math.min(roughness / (sizeHint < 10 ? 3 : 2), 2.5);
  }
  const options: Options = {
    seed: Math.max(1, mark.seed | 0),
    stroke: style.strokeColor,
    strokeWidth: style.strokeWidth + (nonSolid ? 0.5 : 0),
    roughness,
    bowing: 1.15,
    preserveVertices: style.roughness < 2,
    disableMultiStroke: nonSolid,
  };
  if (nonSolid) {
    options.strokeLineDash =
      style.strokeStyle === "dashed" ? [8, 8 + style.strokeWidth] : [1.5, 6 + style.strokeWidth];
  }
  if (style.backgroundColor !== "transparent") {
    options.fill = style.backgroundColor;
    options.fillStyle = style.fillStyle;
    options.fillWeight = style.strokeWidth / 2;
    options.hachureGap = style.strokeWidth * 4;
  }
  return options;
}

export interface PathInfo {
  d: string;
  stroke: string;
  strokeWidth: number;
  fill?: string;
}

function toPathInfos(drawable: ReturnType<typeof generator.rectangle>): PathInfo[] {
  return generator.toPaths(drawable).map((path) => ({
    d: path.d,
    stroke: path.stroke,
    strokeWidth: path.strokeWidth,
    fill: path.fill && path.fill !== "none" ? path.fill : undefined,
  }));
}

function penPath(points: Point[], strokeWidth: number): string {
  const outline = getStroke(points, {
    size: 2.25 * strokeWidth,
    thinning: 0.6,
    smoothing: 0.55,
    streamline: 0.45,
    simulatePressure: true,
  });
  if (outline.length === 0) return "";
  const [first, ...rest] = outline;
  let d = `M ${first[0].toFixed(2)} ${first[1].toFixed(2)}`;
  for (const [x, y] of rest) d += ` L ${x.toFixed(2)} ${y.toFixed(2)}`;
  return `${d} Z`;
}

function roundedRectPath(x: number, y: number, width: number, height: number, radius: number): string {
  const r = Math.min(radius, Math.abs(width) / 2, Math.abs(height) / 2);
  return (
    `M ${x + r} ${y} L ${x + width - r} ${y} Q ${x + width} ${y}, ${x + width} ${y + r}` +
    ` L ${x + width} ${y + height - r} Q ${x + width} ${y + height}, ${x + width - r} ${y + height}` +
    ` L ${x + r} ${y + height} Q ${x} ${y + height}, ${x} ${y + height - r}` +
    ` L ${x} ${y + r} Q ${x} ${y}, ${x + r} ${y} Z`
  );
}

function arrowHeadPaths(points: Point[], mark: { seed: number; style: MarkStyle }): PathInfo[] {
  if (points.length < 2) return [];
  const tip = points[points.length - 1];
  const before = points[points.length - 2];
  const angle = Math.atan2(tip.y - before.y, tip.x - before.x);
  const size = 8 + 3 * mark.style.strokeWidth;
  const left = { x: tip.x - size * Math.cos(angle - 0.42), y: tip.y - size * Math.sin(angle - 0.42) };
  const right = { x: tip.x - size * Math.cos(angle + 0.42), y: tip.y - size * Math.sin(angle + 0.42) };
  const headOptions = (bump: number): Options => {
    const options = roughOptions({ seed: mark.seed + bump, style: mark.style });
    delete options.fill;
    delete options.strokeLineDash; // heads stay solid for legibility on dashed arrows
    return options;
  };
  return [
    ...toPathInfos(generator.line(left.x, left.y, tip.x, tip.y, headOptions(1))),
    ...toPathInfos(generator.line(right.x, right.y, tip.x, tip.y, headOptions(2))),
  ];
}

const LABEL_GAP_PADDING = 4;

/**
 * Measured label width in the hand font, so the stroke gap hugs the text the
 * way Excalidraw's does. Falls back to the geometry estimate where no DOM
 * canvas exists (unit tests).
 */
let labelMeasureCtx: CanvasRenderingContext2D | null | undefined;
function labelTextWidth(text: string, fontSize: number): number {
  const lines = text.split("\n");
  if (labelMeasureCtx === undefined) {
    labelMeasureCtx = typeof document === "undefined" ? null : document.createElement("canvas").getContext("2d");
  }
  if (labelMeasureCtx) {
    labelMeasureCtx.font = handFontCanvas(fontSize);
    return Math.max(6, ...lines.map((line) => labelMeasureCtx!.measureText(line).width));
  }
  return Math.max(6, ...lines.map((line) => line.length * fontSize * 0.62));
}

/** The rect a linear mark's stroke must break around for its bound label. */
export function linearLabelGap(container: LinearMark, label: Extract<Mark, { kind: "text" }>): Rect {
  const fontSize = styleOf(label).fontSize;
  const width = labelTextWidth(label.text, fontSize);
  const height = label.text.split("\n").length * lineHeightFor(fontSize);
  const mid = polylineMidpoint(container.points);
  return {
    x: mid.x - width / 2 - LABEL_GAP_PADDING,
    y: mid.y - height / 2 - LABEL_GAP_PADDING,
    width: width + LABEL_GAP_PADDING * 2,
    height: height + LABEL_GAP_PADDING * 2,
  };
}

/**
 * Reverse label lookup: for each text mark bound to a linear container,
 * map the container mark (by reference) to the stroke gap its label carves.
 */
export function linearLabelGapLookup(
  marks: Mark[],
  containerOf: (id: string) => Mark | undefined,
): (mark: Mark) => Rect | undefined {
  const gaps = new Map<Mark, Rect>();
  for (const mark of marks) {
    if (mark.kind !== "text" || !mark.containerId) continue;
    const container = containerOf(mark.containerId);
    if (container && isLinear(container)) gaps.set(container, linearLabelGap(container, mark));
  }
  return (mark) => gaps.get(mark);
}

/**
 * Vector geometry for a mark, shared by the live SVG layer and the canvas
 * bake. Text, redaction, and image marks are handled by the renderers
 * directly (text isn't a path; redaction must be a plain opaque fill; images
 * are rasters resolved by assetId). `labelGap` splits a linear mark's stroke
 * around its bound label.
 */
export function markPathInfos(mark: Mark, labelGap?: Rect): PathInfo[] {
  switch (mark.kind) {
    case "pen":
      return mark.points.length > 1
        ? [{ d: penPath(mark.points, mark.style.strokeWidth), stroke: "none", strokeWidth: 0, fill: mark.style.strokeColor }]
        : [];
    case "rect": {
      const sizeHint = Math.min(Math.abs(mark.width), Math.abs(mark.height));
      const radius = cornerRadius(mark.width, mark.height, mark.style.edges);
      if (radius > 0) {
        return toPathInfos(
          generator.path(roundedRectPath(mark.x, mark.y, mark.width, mark.height, radius), roughOptions(mark, sizeHint)),
        );
      }
      return toPathInfos(generator.rectangle(mark.x, mark.y, mark.width, mark.height, roughOptions(mark, sizeHint)));
    }
    case "ellipse":
      return toPathInfos(
        generator.ellipse(
          mark.x + mark.width / 2,
          mark.y + mark.height / 2,
          mark.width,
          mark.height,
          roughOptions(mark, Math.min(Math.abs(mark.width), Math.abs(mark.height))),
        ),
      );
    case "diamond": {
      const cx = mark.x + mark.width / 2;
      const cy = mark.y + mark.height / 2;
      return toPathInfos(
        generator.polygon(
          [
            [cx, mark.y],
            [mark.x + mark.width, cy],
            [cx, mark.y + mark.height],
            [mark.x, cy],
          ],
          roughOptions(mark, Math.min(Math.abs(mark.width), Math.abs(mark.height))),
        ),
      );
    }
    case "arrow":
    case "line": {
      // Routed arrows, never global splines: sharp edges are a plain
      // polyline; round edges keep the same route with each corner rounded
      // locally. A bound label breaks the stroke into runs around its box.
      // The arrowhead reads the original final segment either way.
      const runs = labelGap ? splitPolylineAroundRect(mark.points, labelGap) : [mark.points];
      const infos = runs
        .filter((run) => run.length > 1)
        .flatMap((run, index) => {
          const options = roughOptions({ seed: mark.seed + index, style: mark.style });
          delete options.fill;
          const body =
            run.length > 2 && mark.style.edges === "round"
              ? generator.path(routedPolylinePath(run, BEND_RADIUS), options)
              : generator.linearPath(run.map((point): [number, number] => [point.x, point.y]), options);
          return toPathInfos(body);
        });
      return mark.kind === "arrow" ? [...infos, ...arrowHeadPaths(mark.points, mark)] : infos;
    }
    case "image":
      // Images are rasters, not vector paths — renderMark / bakeToPng draw them.
      return [];
    default:
      return [];
  }
}

/** Frame-space container center for contained text, given a lookup. */
export function containedTextLayout(
  mark: Extract<Mark, { kind: "text" }>,
  container: Mark | undefined,
): { x: number; y: number; align: "left" | "center" } {
  if (!container) return { x: mark.x, y: mark.y, align: "left" };
  // A linear container anchors its label at the polyline's arc-length middle
  // (Excalidraw's arrow label), so the label travels with the arrow.
  if (isLinear(container)) {
    const mid = polylineMidpoint(container.points);
    const lines = mark.text.split("\n").length;
    return { x: mid.x, y: mid.y - (lines * lineHeightFor(styleOf(mark).fontSize)) / 2, align: "center" };
  }
  const box = markBounds(container);
  const lines = mark.text.split("\n").length;
  return {
    x: box.x + box.width / 2,
    y: box.y + box.height / 2 - (lines * lineHeightFor(styleOf(mark).fontSize)) / 2,
    align: "center",
  };
}

/** Live SVG for an image mark: ready raster, loading skeleton, or unavailable. */
export function renderImageMark(
  mark: ImageMark,
  key: number | string,
  opacity: number,
  resolved: ResolvedImageAsset | undefined,
): ReactNode {
  const asset = resolved ?? { status: "unavailable" as const, reason: "missing-resolver" };
  if (asset.status === "ready") {
    return (
      <image
        key={key}
        href={asset.dataUrl}
        x={mark.x}
        y={mark.y}
        width={mark.width}
        height={mark.height}
        opacity={opacity}
        preserveAspectRatio="none"
      />
    );
  }
  const label = asset.status === "loading" ? "Loading image…" : IMAGE_UNAVAILABLE.label;
  const fontSize = Math.max(10, Math.min(14, Math.abs(mark.height) * 0.22));
  return (
    <g key={key} opacity={opacity} data-image-state={asset.status}>
      <rect
        x={mark.x}
        y={mark.y}
        width={mark.width}
        height={mark.height}
        fill={IMAGE_UNAVAILABLE.fill}
        stroke={IMAGE_UNAVAILABLE.stroke}
        strokeWidth={IMAGE_UNAVAILABLE.strokeWidth}
        strokeDasharray={IMAGE_UNAVAILABLE.dash}
        pointerEvents="none"
      />
      <line
        x1={mark.x}
        y1={mark.y}
        x2={mark.x + mark.width}
        y2={mark.y + mark.height}
        stroke={IMAGE_UNAVAILABLE.stroke}
        strokeWidth={1}
        opacity={0.55}
        pointerEvents="none"
      />
      <line
        x1={mark.x + mark.width}
        y1={mark.y}
        x2={mark.x}
        y2={mark.y + mark.height}
        stroke={IMAGE_UNAVAILABLE.stroke}
        strokeWidth={1}
        opacity={0.55}
        pointerEvents="none"
      />
      <text
        x={mark.x + mark.width / 2}
        y={mark.y + mark.height / 2}
        fill={IMAGE_UNAVAILABLE.labelColor}
        fontSize={fontSize}
        fontFamily={HAND_FONT_FAMILY}
        textAnchor="middle"
        dominantBaseline="middle"
        pointerEvents="none"
      >
        {label}
      </text>
    </g>
  );
}

export function renderMark(
  mark: Mark,
  key: number | string,
  isDraft = false,
  containerLookup?: (id: string) => Mark | undefined,
  labelGap?: Rect,
  resolveImageAsset?: ResolveImageAsset,
): ReactNode {
  if (mark.kind === "redact") {
    return <rect key={key} x={mark.x} y={mark.y} width={mark.width} height={mark.height} fill="#000" opacity={isDraft ? 0.72 : 1} />;
  }
  const opacity = (styleOf(mark).opacity / 100) * (isDraft ? 0.72 : 1);
  if (mark.kind === "image") {
    return renderImageMark(mark, key, opacity, resolveImageAsset?.(mark.assetId));
  }
  if (mark.kind === "text") {
    const fontSize = mark.style.fontSize;
    const lineHeight = lineHeightFor(fontSize);
    const layout = containedTextLayout(mark, mark.containerId ? containerLookup?.(mark.containerId) : undefined);
    return (
      <text
        key={key}
        x={layout.x}
        y={layout.y}
        fill={mark.style.strokeColor}
        opacity={opacity}
        fontSize={fontSize}
        fontFamily={HAND_FONT_FAMILY}
        dominantBaseline="hanging"
        textAnchor={layout.align === "center" ? "middle" : "start"}
      >
        {mark.text.split("\n").map((line, index) => (
          <tspan key={index} x={layout.x} dy={index === 0 ? 0 : lineHeight}>
            {line}
          </tspan>
        ))}
      </text>
    );
  }
  return (
    <g key={key} opacity={opacity}>
      {markPathInfos(mark, labelGap).map((info, index) => (
        <path
          key={index}
          d={info.d}
          stroke={info.stroke}
          strokeWidth={info.strokeWidth}
          fill={info.fill ?? "none"}
          strokeLinecap="round"
        />
      ))}
    </g>
  );
}

async function decodeImage(dataUrl: string): Promise<HTMLImageElement | null> {
  try {
    const image = new Image();
    image.src = dataUrl;
    await image.decode();
    return image;
  } catch {
    return null;
  }
}

/** Draw unavailable / loading placeholder for an image mark on canvas. */
function bakeImageUnavailable(
  ctx: CanvasRenderingContext2D,
  mark: ImageMark,
  label: string = IMAGE_UNAVAILABLE.label,
): void {
  ctx.fillStyle = IMAGE_UNAVAILABLE.fill;
  ctx.fillRect(mark.x, mark.y, mark.width, mark.height);
  ctx.strokeStyle = IMAGE_UNAVAILABLE.stroke;
  ctx.lineWidth = IMAGE_UNAVAILABLE.strokeWidth;
  ctx.setLineDash([6, 4]);
  ctx.strokeRect(mark.x, mark.y, mark.width, mark.height);
  ctx.setLineDash([]);
  ctx.beginPath();
  ctx.moveTo(mark.x, mark.y);
  ctx.lineTo(mark.x + mark.width, mark.y + mark.height);
  ctx.moveTo(mark.x + mark.width, mark.y);
  ctx.lineTo(mark.x, mark.y + mark.height);
  ctx.strokeStyle = IMAGE_UNAVAILABLE.stroke;
  ctx.lineWidth = 1;
  const prevAlpha = ctx.globalAlpha;
  ctx.globalAlpha = prevAlpha * 0.55;
  ctx.stroke();
  ctx.globalAlpha = prevAlpha;
  const fontSize = Math.max(10, Math.min(14, Math.abs(mark.height) * 0.22));
  ctx.font = handFontCanvas(fontSize);
  ctx.fillStyle = IMAGE_UNAVAILABLE.labelColor;
  ctx.textAlign = "center";
  ctx.textBaseline = "middle";
  ctx.fillText(label, mark.x + mark.width / 2, mark.y + mark.height / 2);
  ctx.textAlign = "left";
  ctx.textBaseline = "alphabetic";
}

/**
 * Bake a frame plus marks into PNG base64 at physical resolution, using the
 * exact same drawable geometry as the live layer. Redactions are ALWAYS
 * burned first as plain opaque fills — no code path may produce a raster
 * with recoverable redacted pixels. `frameBase64: null` bakes marks over a
 * plain dark ground (frameless Cave Wall paintings).
 *
 * Image marks resolve via `resolveImageAsset` (sync cache) or
 * `resolveImageAssetAsync` (paintingReadAsset). Missing assets never throw;
 * they bake as the deterministic unavailable placeholder so thumbnails and
 * Send to Agent still succeed.
 */
export async function bakeToPng(input: {
  frameBase64: string | null;
  physicalWidth: number;
  physicalHeight: number;
  devicePixelRatio: number;
  marks: Mark[];
  /** Canvas-space origin for expanded frameless paintings; zero by default. */
  originX?: number;
  originY?: number;
  /** Extra scale applied to marks (painting-layer zoom); the frame is unaffected. */
  marksScale?: number;
  redactionsOnly?: boolean;
  containerLookup?: (id: string) => Mark | undefined;
  /** Sync asset map (preferred when assets are already loaded). */
  resolveImageAsset?: ResolveImageAsset;
  /** Async asset loader used when sync lookup misses or returns loading. */
  resolveImageAssetAsync?: ResolveImageAssetAsync;
}): Promise<string> {
  const canvas = document.createElement("canvas");
  canvas.width = input.physicalWidth;
  canvas.height = input.physicalHeight;
  const ctx = canvas.getContext("2d");
  if (!ctx) throw new Error("canvas 2d context unavailable");
  if (input.frameBase64) {
    const image = new Image();
    image.src = `data:image/png;base64,${input.frameBase64}`;
    await image.decode();
    ctx.drawImage(image, 0, 0, input.physicalWidth, input.physicalHeight);
  } else {
    ctx.fillStyle = "#0b0b0d";
    ctx.fillRect(0, 0, input.physicalWidth, input.physicalHeight);
  }
  const markScale = input.devicePixelRatio * (input.marksScale ?? 1);
  ctx.scale(markScale, markScale);
  if (input.originX || input.originY) ctx.translate(-(input.originX ?? 0), -(input.originY ?? 0));

  for (const mark of input.marks) {
    if (mark.kind === "redact") {
      ctx.fillStyle = "#000000";
      ctx.fillRect(mark.x, mark.y, mark.width, mark.height);
    }
  }
  if (input.redactionsOnly) {
    return canvas.toDataURL("image/png").slice("data:image/png;base64,".length);
  }

  ctx.lineCap = "round";
  ctx.lineJoin = "round";
  const labelGapFor = linearLabelGapLookup(input.marks, (id) => input.containerLookup?.(id));

  async function resolveForBake(assetId: string): Promise<ResolvedImageAsset> {
    const sync = input.resolveImageAsset?.(assetId);
    if (sync?.status === "ready") return sync;
    if (sync?.status === "unavailable") return sync;
    if (input.resolveImageAssetAsync) {
      try {
        const asyncResult = await input.resolveImageAssetAsync(assetId);
        if (asyncResult) return asyncResult;
      } catch {
        return { status: "unavailable", reason: "read-failed" };
      }
    }
    if (sync?.status === "loading") return { status: "unavailable", reason: "still-loading" };
    return { status: "unavailable", reason: "missing" };
  }

  for (const mark of input.marks) {
    if (mark.kind === "redact") continue;
    ctx.globalAlpha = styleOf(mark).opacity / 100;
    if (mark.kind === "image") {
      const resolved = await resolveForBake(mark.assetId);
      if (resolved.status === "ready") {
        const dataUrl = resolved.dataUrl.startsWith("data:")
          ? resolved.dataUrl
          : imageAssetDataUrl(resolved.dataUrl, mark.mimeType || "image/png");
        const img = await decodeImage(dataUrl);
        if (img) {
          ctx.drawImage(img, mark.x, mark.y, mark.width, mark.height);
        } else {
          bakeImageUnavailable(ctx, mark);
        }
      } else {
        bakeImageUnavailable(
          ctx,
          mark,
          resolved.status === "loading" ? "Loading image…" : IMAGE_UNAVAILABLE.label,
        );
      }
      continue;
    }
    if (mark.kind === "text") {
      const fontSize = mark.style.fontSize;
      const lineHeight = lineHeightFor(fontSize);
      const layout = containedTextLayout(mark, mark.containerId ? input.containerLookup?.(mark.containerId) : undefined);
      ctx.font = handFontCanvas(fontSize);
      ctx.fillStyle = mark.style.strokeColor;
      ctx.textBaseline = "top";
      ctx.textAlign = layout.align === "center" ? "center" : "left";
      mark.text.split("\n").forEach((line, index) => {
        ctx.fillText(line, layout.x, layout.y + index * lineHeight);
      });
      ctx.textAlign = "left";
      continue;
    }
    for (const info of markPathInfos(mark, labelGapFor(mark))) {
      const path = new Path2D(info.d);
      if (info.fill) {
        ctx.fillStyle = info.fill;
        ctx.fill(path);
      }
      if (info.stroke && info.stroke !== "none" && info.strokeWidth > 0) {
        ctx.strokeStyle = info.stroke;
        ctx.lineWidth = info.strokeWidth;
        ctx.stroke(path);
      }
    }
  }
  ctx.globalAlpha = 1;
  return canvas.toDataURL("image/png").slice("data:image/png;base64,".length);
}
