/**
 * Image-mark model integration boundary.
 *
 * Durable painting JSON never embeds raster bytes. Callers:
 * 1. Persist PNG (or converted) bytes via `painting_save_asset` → assetId
 * 2. Build a mark with `createImageMark` / `normalizeImageMarkInput`
 * 3. Resolve bytes later with `painting_read_asset` + `imageAssetDataUrl`
 *
 * Invalid inputs throw clear, actionable errors (no silent empty marks).
 * Persistence migration still uses a lenient path via `migrateMark` so old
 * documents load; new creation goes through the strict API below.
 */

import type { ImageMark } from "./paintingGeometry";
import { describeError } from "./describeError";

export type { ImageMark };

/** MIME types the painting asset pipeline accepts for image marks. */
export const SUPPORTED_IMAGE_MARK_MIME_TYPES = [
  "image/png",
  "image/jpeg",
  "image/jpg",
  "image/webp",
  "image/gif",
] as const;

export type SupportedImageMarkMimeType = (typeof SUPPORTED_IMAGE_MARK_MIME_TYPES)[number];

export class ImageMarkError extends Error {
  readonly code: string;

  constructor(code: string, message: string) {
    super(message);
    this.name = "ImageMarkError";
    this.code = code;
  }
}

export type ImageMarkCreateInput = {
  assetId: string;
  x?: number;
  y?: number;
  width?: number;
  height?: number;
  mimeType?: string;
  naturalWidth?: number;
  naturalHeight?: number;
};

function isFiniteNumber(value: unknown): value is number {
  return typeof value === "number" && Number.isFinite(value);
}

function requireFinite(name: string, value: unknown, opts?: { positive?: boolean; nonNegative?: boolean }): number {
  if (value === undefined || value === null || value === "") {
    throw new ImageMarkError("IMAGE_MARK_MISSING_FIELD", `Image mark is missing required field "${name}".`);
  }
  const n = typeof value === "number" ? value : Number(value);
  if (!Number.isFinite(n)) {
    throw new ImageMarkError(
      "IMAGE_MARK_INVALID_NUMBER",
      `Image mark field "${name}" must be a finite number (got ${JSON.stringify(value)}).`,
    );
  }
  if (opts?.positive && !(n > 0)) {
    throw new ImageMarkError(
      "IMAGE_MARK_INVALID_DIMENSION",
      `Image mark field "${name}" must be greater than 0 (got ${n}).`,
    );
  }
  if (opts?.nonNegative && n < 0) {
    throw new ImageMarkError(
      "IMAGE_MARK_INVALID_DIMENSION",
      `Image mark field "${name}" must be greater than or equal to 0 (got ${n}).`,
    );
  }
  return n;
}

/** Normalize common aliases to a canonical image/* MIME. */
export function normalizeImageMimeType(raw: unknown): string {
  if (raw === undefined || raw === null || raw === "") return "image/png";
  if (typeof raw !== "string") {
    throw new ImageMarkError(
      "IMAGE_MARK_UNSUPPORTED_MIME",
      `Image mark mimeType must be a string (got ${typeof raw}). Supported: ${SUPPORTED_IMAGE_MARK_MIME_TYPES.join(", ")}.`,
    );
  }
  const trimmed = raw.trim().toLowerCase();
  if (!trimmed.includes("/")) {
    // bare subtype or extension
    if (trimmed === "png") return "image/png";
    if (trimmed === "jpg" || trimmed === "jpeg") return "image/jpeg";
    if (trimmed === "webp") return "image/webp";
    if (trimmed === "gif") return "image/gif";
    throw new ImageMarkError(
      "IMAGE_MARK_UNSUPPORTED_MIME",
      `Unsupported image mark mimeType "${raw}". Use one of: ${SUPPORTED_IMAGE_MARK_MIME_TYPES.join(", ")}.`,
    );
  }
  if (trimmed === "image/jpg") return "image/jpeg";
  return trimmed;
}

export function isSupportedImageMarkMimeType(mime: string): boolean {
  const normalized = mime === "image/jpg" ? "image/jpeg" : mime;
  return (SUPPORTED_IMAGE_MARK_MIME_TYPES as readonly string[]).includes(normalized) || normalized === "image/jpeg";
}

/**
 * Validate asset id shape (matches backend `validate_id`: alphanumeric + hyphen, 1–64).
 * Does not check that the asset exists on disk — that is a storage concern.
 */
export function assertValidImageAssetId(assetId: unknown): string {
  if (typeof assetId !== "string" || assetId.length === 0) {
    throw new ImageMarkError(
      "IMAGE_MARK_MISSING_ASSET_ID",
      'Image mark requires a non-empty string "assetId" from painting_save_asset (raster bytes must not be embedded in painting JSON).',
    );
  }
  if (assetId.length > 64 || !/^[A-Za-z0-9-]+$/.test(assetId)) {
    throw new ImageMarkError(
      "IMAGE_MARK_INVALID_ASSET_ID",
      `Image mark assetId is invalid (${JSON.stringify(assetId)}). Use the id returned by painting_save_asset (alphanumeric and hyphens, max 64 chars).`,
    );
  }
  return assetId;
}

/**
 * Strict create path for new image marks after assets are stored.
 * Throws ImageMarkError with actionable codes on bad input.
 */
export function createImageMark(input: ImageMarkCreateInput): ImageMark {
  if (!input || typeof input !== "object") {
    throw new ImageMarkError(
      "IMAGE_MARK_MALFORMED_INPUT",
      "Image mark create input must be an object with assetId, layout, and mime metadata.",
    );
  }
  const assetId = assertValidImageAssetId(input.assetId);
  const mimeType = normalizeImageMimeType(input.mimeType);
  if (!isSupportedImageMarkMimeType(mimeType)) {
    throw new ImageMarkError(
      "IMAGE_MARK_UNSUPPORTED_MIME",
      `Unsupported image mark mimeType "${input.mimeType}". Supported: ${SUPPORTED_IMAGE_MARK_MIME_TYPES.join(", ")}. Convert the image before painting_save_asset.`,
    );
  }

  const x = input.x === undefined ? 0 : requireFinite("x", input.x);
  const y = input.y === undefined ? 0 : requireFinite("y", input.y);
  const width = requireFinite("width", input.width ?? 0, { positive: true });
  const height = requireFinite("height", input.height ?? 0, { positive: true });
  const naturalWidth =
    input.naturalWidth === undefined ? width : requireFinite("naturalWidth", input.naturalWidth, { nonNegative: true });
  const naturalHeight =
    input.naturalHeight === undefined
      ? height
      : requireFinite("naturalHeight", input.naturalHeight, { nonNegative: true });

  return {
    kind: "image",
    assetId,
    x,
    y,
    width,
    height,
    mimeType,
    naturalWidth,
    naturalHeight,
  };
}

/**
 * Normalize a raw object (e.g. IPC / import) into a durable ImageMark.
 * Strips embedded raster fields. Throws on missing assetId or unsupported mime
 * for the strict path; use migrateMark for lenient document load.
 */
export function normalizeImageMarkInput(raw: Record<string, unknown>, options?: { strict?: boolean }): ImageMark {
  const strict = options?.strict !== false;
  if (!raw || typeof raw !== "object") {
    throw new ImageMarkError("IMAGE_MARK_MALFORMED_INPUT", "Image mark payload must be a JSON object.");
  }
  if (raw.kind !== undefined && raw.kind !== "image") {
    throw new ImageMarkError(
      "IMAGE_MARK_WRONG_KIND",
      `Expected kind "image" for image mark normalization (got ${JSON.stringify(raw.kind)}).`,
    );
  }

  // Reject accidental raster embedding in strict create/import paths.
  const embeddedKeys = ["data", "base64", "src", "bytes", "pngBase64", "imageBase64"] as const;
  for (const key of embeddedKeys) {
    if (raw[key] !== undefined && strict) {
      throw new ImageMarkError(
        "IMAGE_MARK_EMBEDDED_RASTER",
        `Image mark must not embed raster field "${key}". Store bytes with painting_save_asset and pass only assetId.`,
      );
    }
  }

  if (strict) {
    return createImageMark({
      assetId: typeof raw.assetId === "string" ? raw.assetId : String(raw.assetId ?? ""),
      x: raw.x as number | undefined,
      y: raw.y as number | undefined,
      width: raw.width as number | undefined,
      height: raw.height as number | undefined,
      mimeType: typeof raw.mimeType === "string" ? raw.mimeType : undefined,
      naturalWidth: raw.naturalWidth as number | undefined,
      naturalHeight: raw.naturalHeight as number | undefined,
    });
  }

  // Lenient: empty assetId allowed for migration of broken docs (renders unavailable).
  const assetId = typeof raw.assetId === "string" ? raw.assetId : "";
  let mimeType = "image/png";
  try {
    mimeType = normalizeImageMimeType(
      typeof raw.mimeType === "string" && raw.mimeType.length > 0 ? raw.mimeType : "image/png",
    );
  } catch {
    mimeType = "image/png";
  }
  const num = (v: unknown) => (isFiniteNumber(Number(v)) ? Number(v) : 0);
  return {
    kind: "image",
    assetId,
    x: num(raw.x),
    y: num(raw.y),
    width: num(raw.width),
    height: num(raw.height),
    mimeType: isSupportedImageMarkMimeType(mimeType) ? (mimeType === "image/jpg" ? "image/jpeg" : mimeType) : "image/png",
    naturalWidth: num(raw.naturalWidth),
    naturalHeight: num(raw.naturalHeight),
  };
}

/**
 * Translate storage/read failures into application-level image-mark errors.
 * Use at the integration boundary when painting_read_asset fails.
 */
export function imageMarkAssetError(assetId: string, cause: unknown): ImageMarkError {
  const detail = describeError(cause);
  if (/invalid painting\/asset id/i.test(detail) || /invalid.*asset/i.test(detail)) {
    return new ImageMarkError(
      "IMAGE_MARK_INVALID_ASSET_ID",
      `Cannot read image mark asset ${JSON.stringify(assetId)}: ${detail}`,
    );
  }
  if (/read asset/i.test(detail) || /os error 2|not found|no such file/i.test(detail)) {
    return new ImageMarkError(
      "IMAGE_MARK_ASSET_UNREADABLE",
      `Image asset ${JSON.stringify(assetId)} is missing or unreadable. Re-import the image with painting_save_asset. (${detail})`,
    );
  }
  if (/empty asset|invalid png payload|decode/i.test(detail)) {
    return new ImageMarkError(
      "IMAGE_MARK_ASSET_MALFORMED",
      `Image asset ${JSON.stringify(assetId)} payload is empty or not valid base64/PNG. (${detail})`,
    );
  }
  return new ImageMarkError(
    "IMAGE_MARK_ASSET_ERROR",
    `Image asset ${JSON.stringify(assetId)} failed: ${detail}`,
  );
}
