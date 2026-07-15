/**
 * Cave Wall image import helpers: decode PNG/JPEG/WebP (and gif), normalize to
 * PNG base64 for painting_save_asset, and compute viewport-centered
 * aspect-preserving layout for image marks.
 *
 * Pure layout / decode utilities live here so they can be unit-tested without
 * React. Persistence + mark insertion stay in the canvas / WallEditor layer.
 */

import {
  createImageMark,
  ImageMarkError,
  isSupportedImageMarkMimeType,
  normalizeImageMimeType,
  type ImageMark,
} from "../../lib/imageMarkModel";

export const IMPORT_IMAGE_ACCEPT = "image/png,image/jpeg,image/jpg,image/webp";

export type ViewportRect = {
  /** Visible frame-space origin (top-left of camera viewport in frame coords). */
  x: number;
  y: number;
  /** Visible frame-space size (viewport CSS size / zoom). */
  width: number;
  height: number;
};

export type NormalizedImportRaster = {
  /** PNG base64 payload without data: prefix (for painting_save_asset). */
  pngBase64: string;
  naturalWidth: number;
  naturalHeight: number;
  /** Source mime before normalization (presentation metadata on the mark). */
  sourceMimeType: string;
};

function stripDataUrl(base64OrDataUrl: string): string {
  const idx = base64OrDataUrl.indexOf("base64,");
  if (idx >= 0) return base64OrDataUrl.slice(idx + "base64,".length);
  return base64OrDataUrl;
}

/**
 * Fit natural image size into the viewport with aspect preserved.
 * Max extent is 80% of the smaller viewport dimension so the mark sits clearly
 * inside the current camera, then centered in the viewport.
 */
export function fitImageInViewport(
  naturalWidth: number,
  naturalHeight: number,
  viewport: ViewportRect,
  options?: { maxFraction?: number },
): { x: number; y: number; width: number; height: number } {
  const nw = Math.max(1, naturalWidth);
  const nh = Math.max(1, naturalHeight);
  const fraction = options?.maxFraction ?? 0.8;
  const maxW = Math.max(1, viewport.width * fraction);
  const maxH = Math.max(1, viewport.height * fraction);
  const scale = Math.min(maxW / nw, maxH / nh, 1);
  const width = Math.max(1, nw * scale);
  const height = Math.max(1, nh * scale);
  const x = viewport.x + (viewport.width - width) / 2;
  const y = viewport.y + (viewport.height - height) / 2;
  return { x, y, width, height };
}

export function decodeBlobToDataUrl(blob: Blob): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onerror = () => reject(new ImageMarkError("IMAGE_MARK_ASSET_MALFORMED", "Failed to read image file."));
    reader.onload = () => {
      if (typeof reader.result !== "string") {
        reject(new ImageMarkError("IMAGE_MARK_ASSET_MALFORMED", "Image file produced an empty read."));
        return;
      }
      resolve(reader.result);
    };
    reader.readAsDataURL(blob);
  });
}

export function loadImageFromDataUrl(dataUrl: string): Promise<HTMLImageElement> {
  return new Promise((resolve, reject) => {
    const img = new Image();
    img.onload = () => resolve(img);
    img.onerror = () =>
      reject(
        new ImageMarkError(
          "IMAGE_MARK_ASSET_MALFORMED",
          "Could not decode image. Supported types: PNG, JPEG, WebP.",
        ),
      );
    img.src = dataUrl;
  });
}

/**
 * Decode a File/Blob (PNG/JPEG/WebP), draw to canvas, export PNG base64.
 * Throws ImageMarkError with actionable codes on unsupported mime or decode failure.
 */
export async function normalizeRasterToPngBase64(
  blob: Blob,
  declaredMime?: string | null,
): Promise<NormalizedImportRaster> {
  const rawMime = declaredMime || blob.type || "image/png";
  let sourceMimeType: string;
  try {
    sourceMimeType = normalizeImageMimeType(rawMime);
  } catch (error) {
    if (error instanceof ImageMarkError) throw error;
    throw new ImageMarkError(
      "IMAGE_MARK_UNSUPPORTED_MIME",
      `Unsupported image type "${rawMime}". Use PNG, JPEG, or WebP.`,
    );
  }
  if (!isSupportedImageMarkMimeType(sourceMimeType) || sourceMimeType === "image/gif") {
    // GIF is allowed on marks for reopen legacy, but import UI targets png/jpeg/webp.
    if (sourceMimeType === "image/gif") {
      // still allow decode path for robustness
    } else if (!isSupportedImageMarkMimeType(sourceMimeType)) {
      throw new ImageMarkError(
        "IMAGE_MARK_UNSUPPORTED_MIME",
        `Unsupported image type "${rawMime}". Use PNG, JPEG, or WebP.`,
      );
    }
  }
  if (!["image/png", "image/jpeg", "image/webp", "image/gif"].includes(sourceMimeType)) {
    throw new ImageMarkError(
      "IMAGE_MARK_UNSUPPORTED_MIME",
      `Unsupported image type "${rawMime}". Use PNG, JPEG, or WebP.`,
    );
  }

  const dataUrl = await decodeBlobToDataUrl(blob);
  const img = await loadImageFromDataUrl(dataUrl);
  const naturalWidth = Math.max(1, img.naturalWidth || img.width);
  const naturalHeight = Math.max(1, img.naturalHeight || img.height);

  if (typeof document === "undefined") {
    // Node/test fallback: if already PNG, pass through base64; otherwise require canvas.
    const stripped = stripDataUrl(dataUrl);
    if (sourceMimeType === "image/png") {
      return { pngBase64: stripped, naturalWidth, naturalHeight, sourceMimeType };
    }
    throw new ImageMarkError(
      "IMAGE_MARK_ASSET_MALFORMED",
      "Image normalization requires a browser canvas to convert non-PNG rasters.",
    );
  }

  const canvas = document.createElement("canvas");
  canvas.width = naturalWidth;
  canvas.height = naturalHeight;
  const ctx = canvas.getContext("2d");
  if (!ctx) {
    throw new ImageMarkError("IMAGE_MARK_ASSET_MALFORMED", "Could not create canvas for image normalization.");
  }
  ctx.drawImage(img, 0, 0);
  const pngDataUrl = canvas.toDataURL("image/png");
  return {
    pngBase64: stripDataUrl(pngDataUrl),
    naturalWidth,
    naturalHeight,
    sourceMimeType,
  };
}

export type BuildInsertedImageMarkInput = {
  assetId: string;
  naturalWidth: number;
  naturalHeight: number;
  viewport: ViewportRect;
  /** Prefer image/png after normalization; source mime may be jpeg/webp. */
  mimeType?: string;
};

/** Build a durable ImageMark centered/fitted in the viewport (no raster bytes). */
export function buildInsertedImageMark(input: BuildInsertedImageMarkInput): ImageMark {
  const layout = fitImageInViewport(input.naturalWidth, input.naturalHeight, input.viewport);
  return createImageMark({
    assetId: input.assetId,
    x: layout.x,
    y: layout.y,
    width: layout.width,
    height: layout.height,
    mimeType: input.mimeType ?? "image/png",
    naturalWidth: input.naturalWidth,
    naturalHeight: input.naturalHeight,
  });
}

/** Pick the first supported image item from a clipboard DataTransfer. */
export function imageFileFromDataTransfer(data: DataTransfer | null): File | null {
  if (!data) return null;
  const files = data.files;
  if (files && files.length > 0) {
    for (let i = 0; i < files.length; i++) {
      const file = files[i];
      const mime = (file.type || "").toLowerCase();
      if (mime === "image/png" || mime === "image/jpeg" || mime === "image/jpg" || mime === "image/webp") {
        return file;
      }
    }
  }
  if (data.items) {
    for (let i = 0; i < data.items.length; i++) {
      const item = data.items[i];
      if (item.kind === "file" && item.type.startsWith("image/")) {
        const file = item.getAsFile();
        if (file) return file;
      }
    }
  }
  return null;
}

export function formatImageImportError(error: unknown): string {
  if (error instanceof ImageMarkError) {
    return error.message;
  }
  if (error instanceof Error) return error.message;
  return String(error);
}
