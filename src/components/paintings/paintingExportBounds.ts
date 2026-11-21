import { markBounds, type Mark } from "../../lib/paintingGeometry";

export interface PaintingExportBounds {
  /** Origin of the exported raster in untransformed painting coordinates. */
  x: number;
  y: number;
  width: number;
  height: number;
}

/**
 * A blank Cave Wall painting has a default 1920×1080 *starting* canvas,
 * not an absolute drawing boundary. The editor can pan and draw beyond it.
 * Extend the export to cover every mark rather than clipping any marks that
 * happen to lie outside the starting canvas.
 */
export function framelessPaintingExportBounds(
  frameWidth: number,
  frameHeight: number,
  marks: readonly Mark[],
  padding = 32,
): PaintingExportBounds {
  let left = 0;
  let top = 0;
  let right = frameWidth;
  let bottom = frameHeight;
  for (const mark of marks) {
    const box = markBounds(mark);
    if (![box.x, box.y, box.width, box.height].every(Number.isFinite)) continue;
    const minX = Math.min(box.x, box.x + box.width);
    const minY = Math.min(box.y, box.y + box.height);
    const maxX = Math.max(box.x, box.x + box.width);
    const maxY = Math.max(box.y, box.y + box.height);
    // Include a border for marks extending outside the original canvas. Marks
    // inside the starting canvas should not introduce extra empty background.
    if (minX < left) left = Math.floor(minX - padding);
    if (minY < top) top = Math.floor(minY - padding);
    if (maxX > right) right = Math.ceil(maxX + padding);
    if (maxY > bottom) bottom = Math.ceil(maxY + padding);
  }
  return {
    x: left,
    y: top,
    width: Math.ceil(right - left),
    height: Math.ceil(bottom - top),
  };
}
