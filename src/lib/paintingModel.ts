/**
 * Cave Paintings object model: labels, entity anchors, hit ranking, the
 * model-facing manifest, and the persisted painting document. Interaction
 * geometry lives in paintingGeometry.ts; this module owns semantics.
 */

import {
  INK,
  isLinear,
  markBounds,
  newSeed,
  normalizeStyle,
  type Binding,
  type Mark,
  type MarkStyle,
  type Point,
  type Rect,
} from "./paintingGeometry";
import { normalizeImageMarkInput } from "./imageMarkModel";

export type { Mark, MarkStyle, Point, Rect };
export {
  markBounds,
  translated,
  isLinear,
  isShape,
  isImage,
  newSeed,
  DEFAULT_STYLE,
  INK,
} from "./paintingGeometry";
export type { ImageMark } from "./paintingGeometry";
export {
  createImageMark,
  normalizeImageMarkInput,
  normalizeImageMimeType,
  imageMarkAssetError,
  ImageMarkError,
  SUPPORTED_IMAGE_MARK_MIME_TYPES,
  assertValidImageAssetId,
} from "./imageMarkModel";
export type { ImageMarkCreateInput, SupportedImageMarkMimeType } from "./imageMarkModel";

export interface PaintingObject {
  id: string;
  label: string;
  mark: Mark;
  note?: string;
  createdAt: string;
}

/** Stable per-kind label counters. Deleting an object never decrements. */
export type LabelCounters = Record<string, number>;

const LABEL_PREFIX: Record<Mark["kind"], string> = {
  pen: "D",
  rect: "S",
  ellipse: "S",
  diamond: "S",
  redact: "X",
  arrow: "A",
  line: "L",
  text: "N",
  image: "I",
};

export function assignLabel(counters: LabelCounters, kind: Mark["kind"]): { label: string; counters: LabelCounters } {
  const prefix = LABEL_PREFIX[kind];
  const next = (counters[prefix] ?? 0) + 1;
  return { label: `${prefix}${next}`, counters: { ...counters, [prefix]: next } };
}

// ---------------------------------------------------------------------------
// Entity anchors and deterministic geometric ranking
// ---------------------------------------------------------------------------

/** Line mapping for surfaces that render numbered lines (code tab). */
export interface AnchorLineInfo {
  /** Line number of the first visible row at capture time (1-indexed). */
  firstVisibleLine: number;
  lineHeight: number;
  /** Y of the line surface's content top in frame CSS px. */
  contentTop: number;
}

export interface EntityAnchor {
  entityId: string;
  entityKind: string;
  rect: Rect;
  lineInfo?: AnchorLineInfo;
}

export type MatchRelation = "encloses" | "inside" | "overlaps";

export interface AnchorMatch {
  entityId: string;
  entityKind: string;
  relation: MatchRelation;
  overlapRatio: number;
  rank: number;
  ambiguous: boolean;
  /** Present when the anchor maps lines and the mark resolves to a range. */
  lineRange?: { start: number; end: number };
}

function intersectionArea(a: Rect, b: Rect): number {
  const width = Math.min(a.x + a.width, b.x + b.width) - Math.max(a.x, b.x);
  const height = Math.min(a.y + a.height, b.y + b.height) - Math.max(a.y, b.y);
  return width > 0 && height > 0 ? width * height : 0;
}

function contains(outer: Rect, inner: Rect): boolean {
  return (
    inner.x >= outer.x &&
    inner.y >= outer.y &&
    inner.x + inner.width <= outer.x + outer.width &&
    inner.y + inner.height <= outer.y + outer.height
  );
}

const AMBIGUITY_THRESHOLD = 0.15;
const NOISE_FLOOR = 0.02;

function lineRangeFor(bounds: Rect, anchor: EntityAnchor): { start: number; end: number } | undefined {
  const info = anchor.lineInfo;
  if (!info || info.lineHeight <= 0) return undefined;
  const start = Math.max(info.firstVisibleLine, info.firstVisibleLine + Math.floor((bounds.y - info.contentTop) / info.lineHeight));
  const end = Math.max(start, info.firstVisibleLine + Math.floor((bounds.y + bounds.height - info.contentTop) / info.lineHeight));
  return { start, end };
}

/**
 * Rank which entities a mark refers to. Deterministic geometry, no fake
 * confidence:
 * 1. Entity fully inside the mark ("circled the thing") — smallest area wins.
 * 2. Mark fully inside the entity ("marked within a surface") — smallest
 *    containing entity wins; this is the most common gesture.
 * 3. Otherwise overlap ratio (intersection / entity area), above a noise
 *    floor so a 1400px panel never shows up as "overlaps 1%".
 * Near-ties are flagged ambiguous so the agent can ask.
 */
export function rankAnchorMatches(bounds: Rect, anchors: EntityAnchor[]): AnchorMatch[] {
  const markArea = Math.max(1, bounds.width * bounds.height);
  const scored = anchors
    .map((anchor) => {
      const area = Math.max(1, anchor.rect.width * anchor.rect.height);
      const overlap = intersectionArea(bounds, anchor.rect);
      const relation: MatchRelation = contains(bounds, anchor.rect)
        ? "encloses"
        : contains(anchor.rect, bounds) || overlap / markArea > 0.92
          ? "inside"
          : "overlaps";
      return { anchor, area, overlapRatio: overlap / area, relation };
    })
    .filter((entry) =>
      entry.relation === "overlaps" ? entry.overlapRatio >= NOISE_FLOOR : entry.overlapRatio > 0 || entry.relation === "inside",
    );

  const relationOrder: Record<MatchRelation, number> = { encloses: 0, inside: 1, overlaps: 2 };
  scored.sort((a, b) => {
    if (a.relation !== b.relation) return relationOrder[a.relation] - relationOrder[b.relation];
    if (a.relation === "overlaps") return b.overlapRatio - a.overlapRatio;
    return a.area - b.area; // encloses/inside: most specific (smallest) entity first
  });

  const ambiguous =
    scored.length >= 2 &&
    scored[0].relation === scored[1].relation &&
    (scored[0].relation === "overlaps"
      ? Math.abs(scored[0].overlapRatio - scored[1].overlapRatio) < AMBIGUITY_THRESHOLD
      : Math.abs(scored[0].area - scored[1].area) / Math.max(scored[0].area, scored[1].area) < 0.12);

  return scored.slice(0, 3).map((entry, index) => ({
    entityId: entry.anchor.entityId,
    entityKind: entry.anchor.entityKind,
    relation: entry.relation,
    overlapRatio: Number(entry.overlapRatio.toFixed(3)),
    rank: index + 1,
    ambiguous: ambiguous && index < 2,
    lineRange: entry.relation === "overlaps" ? undefined : lineRangeFor(bounds, entry.anchor),
  }));
}

// ---------------------------------------------------------------------------
// Painting document (frontend shape of the persisted JSON)
// ---------------------------------------------------------------------------

export interface PaintingPrivacy {
  incognito: boolean;
  redactionsApplied: boolean;
}

export interface PaintingSource {
  kind: "overlay" | "caveWall" | "import";
  surface?: string;
  sessionId?: string;
  /** Page the frame was frozen from, when the surface is the live browser. */
  url?: string;
  /**
   * The element picked in the browser at freeze time. Provenance only — the
   * painting stays valid evidence on its own, and the element attachment is
   * independently valid without the painting.
   */
  element?: {
    html: string;
    selector: string;
    generation: number;
  };
}

export interface Painting {
  id?: string;
  title: string;
  createdAt?: string;
  updatedAt?: string;
  workspaceRoot?: string;
  source: PaintingSource;
  frame?: {
    assetId: string;
    cssWidth: number;
    cssHeight: number;
    devicePixelRatio: number;
    capturedAt: string;
  };
  thumbnailAssetId?: string;
  objects: PaintingObject[];
  objectAnchors: Record<string, AnchorMatch[]>;
  labelCounters: LabelCounters;
  privacy: PaintingPrivacy;
}

/**
 * Marks drawn before the style model existed rendered with the ink color and
 * sharp edges; migration pins those so old paintings keep their exact look
 * while new marks get the rounded default.
 */
const LEGACY_STYLE_FALLBACK: Partial<MarkStyle> = { strokeColor: INK, edges: "sharp" };

function migrateBinding(raw: unknown): Binding | undefined {
  if (!raw || typeof raw !== "object") return undefined;
  const binding = raw as { objectId?: string; mode?: string; fixedPoint?: Point; anchor?: Point; fixed?: boolean };
  if (!binding.objectId) return undefined;
  if (binding.mode === "inside" || binding.mode === "orbit") {
    return { objectId: binding.objectId, mode: binding.mode, fixedPoint: binding.fixedPoint ?? { x: 0.5, y: 0.5 } };
  }
  // V2 binding {anchor, fixed}: fixed kept its exact point (→ inside), the
  // rest aimed at the perimeter (→ orbit). The anchor is the fixed point.
  if (binding.anchor) {
    return { objectId: binding.objectId, mode: binding.fixed ? "inside" : "orbit", fixedPoint: binding.anchor };
  }
  return undefined;
}

/**
 * Migrate marks persisted before the multi-point/seeded/styled geometry
 * landed: arrows/lines stored as {x1,y1,x2,y2} become 2-point arrays, marks
 * without seeds get one, marks without a style get the legacy look, and V2
 * bindings become mode-based bindings.
 */
export function migrateMark(raw: Record<string, unknown>): Mark {
  const kind = raw.kind as string;
  if (kind === "redact") return raw as unknown as Mark;
  if (kind === "image") {
    // Lenient load path: strip embedded raster fields; never throw on open.
    // New marks must use createImageMark / normalizeImageMarkInput({ strict: true }).
    return normalizeImageMarkInput(raw, { strict: false });
  }
  if ((kind === "arrow" || kind === "line") && !Array.isArray(raw.points)) {
    return {
      kind,
      points: [
        { x: Number(raw.x1) || 0, y: Number(raw.y1) || 0 },
        { x: Number(raw.x2) || 0, y: Number(raw.y2) || 0 },
      ],
      seed: newSeed(),
      style: normalizeStyle(undefined, LEGACY_STYLE_FALLBACK),
    };
  }
  const mark = { ...(raw as unknown as Mark) } as Exclude<Mark, { kind: "redact" | "image" }>;
  if (mark.kind !== "text" && !(raw.seed as number)) {
    (mark as { seed: number }).seed = newSeed();
  }
  mark.style = normalizeStyle(raw.style, LEGACY_STYLE_FALLBACK);
  if (isLinear(mark)) {
    mark.startBinding = migrateBinding((raw as { startBinding?: unknown }).startBinding);
    mark.endBinding = migrateBinding((raw as { endBinding?: unknown }).endBinding);
  }
  return mark;
}

export function migratePainting(painting: Painting): Painting {
  return {
    ...painting,
    objects: (painting.objects ?? []).map((object) => ({
      ...object,
      mark: migrateMark(object.mark as unknown as Record<string, unknown>),
    })),
    objectAnchors: painting.objectAnchors ?? {},
    labelCounters: painting.labelCounters ?? {},
  };
}

// ---------------------------------------------------------------------------
// Model-facing manifest
// ---------------------------------------------------------------------------

const KIND_DESCRIPTION: Record<Mark["kind"], string> = {
  pen: "freehand mark",
  rect: "rectangle",
  ellipse: "circle",
  diamond: "diamond",
  redact: "redacted area (contents hidden)",
  arrow: "arrow",
  line: "line",
  text: "note",
  image: "image",
};

function describeMatch(match: AnchorMatch): string {
  const lines = match.lineRange
    ? match.lineRange.start === match.lineRange.end
      ? ` (line ${match.lineRange.start})`
      : ` (lines ${match.lineRange.start}-${match.lineRange.end})`
    : "";
  const maybe = match.ambiguous ? " — ambiguous, one of several candidates" : "";
  if (match.relation === "encloses") return `around ${match.entityKind} ${match.entityId}${lines}${maybe}`;
  if (match.relation === "inside") return `inside ${match.entityKind} ${match.entityId}${lines}${maybe}`;
  return `overlapping ${(match.overlapRatio * 100).toFixed(0)}% of ${match.entityKind} ${match.entityId}${maybe}`;
}

function describeObject(object: PaintingObject, anchors: AnchorMatch[] | undefined): string {
  const box = markBounds(object.mark);
  const at = `at x=${Math.round(box.x)} y=${Math.round(box.y)} w=${Math.round(box.width)} h=${Math.round(box.height)}`;
  let base: string;
  if (object.mark.kind === "text") {
    base = `${object.label}: note "${object.mark.text}" ${at}`;
  } else if (object.mark.kind === "image") {
    base = `${object.label}: image asset=${object.mark.assetId} (${object.mark.mimeType}) ${at}`;
  } else {
    base = `${object.label}: ${KIND_DESCRIPTION[object.mark.kind]} ${at}`;
  }
  const note = object.note ? `\n  note: "${object.note}"` : "";
  if (!anchors || anchors.length === 0) return base + note;
  return `${base}\n  → ${anchors.map(describeMatch).join("; ")}${note}`;
}

/**
 * Build the model-facing text manifest. It must stand alone for text-only
 * models; when the raster is delivered alongside it, say so instead of the
 * no-image caveat.
 */
export function buildPaintingManifest(painting: Painting, options?: { imageDelivered?: boolean }): string {
  const lines: string[] = [
    `Cave Painting: ${painting.title || "Untitled"}`,
    `Captured from: ${painting.source.surface ?? painting.source.kind}`,
  ];
  if (painting.frame) {
    lines.push(
      `Frame: ${painting.frame.cssWidth}×${painting.frame.cssHeight} css px (screenshot of the Code Dweller app at capture time)`,
    );
  }
  const visible = painting.objects.filter((object) => object.mark.kind !== "redact");
  const redactions = painting.objects.length - visible.length;
  lines.push("", "The user marked the following (labels are stable — refer to them in your reply):");
  for (const object of visible) {
    lines.push(describeObject(object, painting.objectAnchors[object.id]));
  }
  if (visible.length === 0) lines.push("(no annotation marks)");
  if (redactions > 0) {
    lines.push("", `${redactions} area(s) were redacted by the user; their contents are intentionally hidden.`);
  }
  const anyAmbiguous = Object.values(painting.objectAnchors).some((matches) => matches.some((m) => m.ambiguous));
  if (anyAmbiguous) {
    lines.push("", "Some marks matched multiple UI entities. If the target matters, ask the user which one they meant.");
  }
  // The image-delivery caveat is decided at send time (it depends on the
  // active model's vision capability), so it is only appended when the caller
  // passes an explicit boolean — never baked into a stored manifest.
  if (options?.imageDelivered === true) {
    lines.push("", "The annotated screenshot is attached as an image alongside this manifest.");
  } else if (options?.imageDelivered === false) {
    lines.push("", "Note: the raster image is not included in your context; rely on the labels, notes, and references above.");
  }
  return lines.join("\n");
}

/** Snapshot all anchorable entities currently in the DOM (CSS px). */
export function snapshotEntityAnchors(): EntityAnchor[] {
  const anchors: EntityAnchor[] = [];
  const push = (entityKind: string, entityId: string, element: Element, lineInfo?: AnchorLineInfo) => {
    const rect = element.getBoundingClientRect();
    if (rect.width === 0 || rect.height === 0) return;
    anchors.push({
      entityKind,
      entityId,
      rect: { x: rect.x, y: rect.y, width: rect.width, height: rect.height },
      lineInfo,
    });
  };
  document.querySelectorAll<HTMLElement>("[data-cd-entity]").forEach((element) => {
    const kind = element.dataset.cdEntity ?? "unknown";
    const id = element.dataset.cdEntityId ?? kind;
    let lineInfo: AnchorLineInfo | undefined;
    const surface = element.querySelector<HTMLElement>("[data-virtualized-line-surface]");
    if (surface) {
      const lineHeight = Number(surface.dataset.lineHeight ?? 0);
      if (lineHeight > 0) {
        const rect = surface.getBoundingClientRect();
        lineInfo = {
          lineHeight,
          firstVisibleLine: Math.floor(surface.scrollTop / lineHeight) + 1,
          contentTop: rect.top - (surface.scrollTop % lineHeight),
        };
      }
    }
    push(kind, id, element, lineInfo);
  });
  document.querySelectorAll<HTMLElement>("[data-chat-message-id]").forEach((element) => {
    const role = element.dataset.chatMessageRole ?? "message";
    push(role === "assistant" ? "assistantMessage" : "userMessage", `msg:${element.dataset.chatMessageId}`, element);
  });
  document.querySelectorAll<HTMLElement>("[data-panel-id]").forEach((element) => {
    push("panel", element.dataset.panelId ?? "panel", element);
  });
  const chatSurface = document.querySelector("[data-chat-surface]");
  if (chatSurface) push("surface", "chat", chatSurface);
  return anchors;
}
