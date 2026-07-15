/**
 * Cave Wall surface coordinate conversion.
 *
 * Pipeline (no transform-origin tricks, no fixed offsets):
 *   rendered client point
 *   → surface-local rendered point (minus bounding rect origin)
 *   → logical surface point (× clientWidth/rect.width, clientHeight/rect.height)
 *   → frame point (inverse camera translate + zoom)
 *
 * CSS `documentElement.style.zoom` (UI zoom) can make getBoundingClientRect
 * dimensions disagree with layout clientWidth/clientHeight. All pointer,
 * pan, wheel, toolbar-zoom, and import placement paths share this path so
 * those spaces stay aligned.
 */

export interface Point2 {
  x: number;
  y: number;
}

export interface SurfaceMetrics {
  /** getBoundingClientRect().left */
  rectLeft: number;
  /** getBoundingClientRect().top */
  rectTop: number;
  /** getBoundingClientRect().width (rendered) */
  rectWidth: number;
  /** getBoundingClientRect().height (rendered) */
  rectHeight: number;
  /** element.clientWidth (logical layout) */
  clientWidth: number;
  /** element.clientHeight (logical layout) */
  clientHeight: number;
}

export interface Camera2 {
  x: number;
  y: number;
  zoom: number;
}

export function surfaceMetricsFromElement(el: {
  getBoundingClientRect: () => DOMRect | { left: number; top: number; width: number; height: number };
  clientWidth: number;
  clientHeight: number;
} | null | undefined): SurfaceMetrics | null {
  if (!el) return null;
  const rect = el.getBoundingClientRect();
  return {
    rectLeft: rect.left,
    rectTop: rect.top,
    rectWidth: rect.width,
    rectHeight: rect.height,
    clientWidth: el.clientWidth,
    clientHeight: el.clientHeight,
  };
}

/** Scale factors: rendered surface px → logical layout px. */
export function renderedToLogicalScale(metrics: SurfaceMetrics): Point2 {
  return {
    x: metrics.rectWidth > 0 ? metrics.clientWidth / metrics.rectWidth : 1,
    y: metrics.rectHeight > 0 ? metrics.clientHeight / metrics.rectHeight : 1,
  };
}

/** Rendered client → surface-local rendered. */
export function clientToSurfaceLocalRendered(
  clientX: number,
  clientY: number,
  metrics: SurfaceMetrics,
): Point2 {
  return {
    x: clientX - metrics.rectLeft,
    y: clientY - metrics.rectTop,
  };
}

/** Surface-local rendered → logical surface (clientWidth/Height space). */
export function surfaceLocalRenderedToLogical(
  localRendered: Point2,
  metrics: SurfaceMetrics,
): Point2 {
  const s = renderedToLogicalScale(metrics);
  return { x: localRendered.x * s.x, y: localRendered.y * s.y };
}

/** Rendered client → logical surface point. */
export function clientToLogicalSurface(
  clientX: number,
  clientY: number,
  metrics: SurfaceMetrics,
): Point2 {
  return surfaceLocalRenderedToLogical(
    clientToSurfaceLocalRendered(clientX, clientY, metrics),
    metrics,
  );
}

/** Logical surface → frame (inverse camera). */
export function logicalSurfaceToFrame(logical: Point2, camera: Camera2): Point2 {
  const z = camera.zoom === 0 ? 1 : camera.zoom;
  return {
    x: (logical.x - camera.x) / z,
    y: (logical.y - camera.y) / z,
  };
}

/**
 * Full conversion: rendered client point → frame point.
 * Shared by pointer placement, double-click text, etc.
 */
export function clientToFrame(
  clientX: number,
  clientY: number,
  metrics: SurfaceMetrics,
  camera: Camera2,
): Point2 {
  return logicalSurfaceToFrame(clientToLogicalSurface(clientX, clientY, metrics), camera);
}

/**
 * Normalize a rendered-space delta (e.g. pointer move) into logical surface delta.
 * Used for pan: camera.x/y live in logical surface space.
 */
export function renderedDeltaToLogical(
  dxRendered: number,
  dyRendered: number,
  metrics: SurfaceMetrics,
): Point2 {
  const s = renderedToLogicalScale(metrics);
  return { x: dxRendered * s.x, y: dyRendered * s.y };
}

/** Viewport center in logical surface coordinates (toolbar +/- zoom). */
export function logicalSurfaceCenter(metrics: SurfaceMetrics): Point2 {
  return {
    x: metrics.clientWidth / 2,
    y: metrics.clientHeight / 2,
  };
}

/**
 * Cursor-anchored camera zoom: cursor is a logical surface point.
 * Preserves the frame point under the cursor.
 */
export function zoomCameraAtLogicalCursor(
  camera: Camera2,
  cursorLogical: Point2,
  factor: number,
  minZoom = 0.15,
  maxZoom = 3,
): Camera2 {
  const zoom = Math.min(maxZoom, Math.max(minZoom, camera.zoom * factor));
  const scale = zoom / camera.zoom;
  return {
    zoom,
    x: cursorLogical.x - (cursorLogical.x - camera.x) * scale,
    y: cursorLogical.y - (cursorLogical.y - camera.y) * scale,
  };
}

/** Visible frame-space rect from logical surface size + camera (import placement). */
export function viewportInFrame(
  metrics: Pick<SurfaceMetrics, "clientWidth" | "clientHeight">,
  camera: Camera2,
  fallbackWidth = 800,
  fallbackHeight = 600,
): { x: number; y: number; width: number; height: number } {
  const z = Math.max(0.01, camera.zoom);
  const cw = metrics.clientWidth > 0 ? metrics.clientWidth : fallbackWidth;
  const ch = metrics.clientHeight > 0 ? metrics.clientHeight : fallbackHeight;
  return {
    x: -camera.x / z,
    y: -camera.y / z,
    width: cw / z,
    height: ch / z,
  };
}
