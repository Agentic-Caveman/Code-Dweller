import type { PanelBounds } from "./types";

/** Tauri outerSize/outerPosition are physical; WebviewWindow options are logical. */
export function physicalBoundsToLogical(bounds: PanelBounds, scaleFactor: number): PanelBounds {
  const scale = Number.isFinite(scaleFactor) && scaleFactor > 0 ? scaleFactor : 1;
  return {
    x: Math.round(bounds.x / scale),
    y: Math.round(bounds.y / scale),
    width: Math.round(bounds.width / scale),
    height: Math.round(bounds.height / scale),
  };
}

/**
 * A detached panel is a single window, not a panoramic surface. Keep its
 * restored dimensions inside the work area of one monitor even when previous
 * versions saved an inflated physical-pixel width.
 */
export function fitPanelBoundsToWorkArea(
  bounds: PanelBounds,
  workArea: PanelBounds,
  minimum: { width: number; height: number },
): PanelBounds {
  const finite = (value: number, fallback: number) => Number.isFinite(value) ? value : fallback;
  const maxWidth = Math.max(1, Math.round(workArea.width));
  const maxHeight = Math.max(1, Math.round(workArea.height));
  const width = Math.min(maxWidth, Math.max(Math.min(minimum.width, maxWidth), finite(bounds.width, minimum.width)));
  const height = Math.min(maxHeight, Math.max(Math.min(minimum.height, maxHeight), finite(bounds.height, minimum.height)));
  const x = Math.min(workArea.x + maxWidth - width, Math.max(workArea.x, finite(bounds.x, workArea.x)));
  const y = Math.min(workArea.y + maxHeight - height, Math.max(workArea.y, finite(bounds.y, workArea.y)));
  return { x: Math.round(x), y: Math.round(y), width: Math.round(width), height: Math.round(height) };
}
