export interface ViewportPoint {
  x: number;
  y: number;
}

export interface ViewportBounds {
  left: number;
  top: number;
  width: number;
  height: number;
}

export interface RenderedMenuBounds {
  left: number;
  top: number;
  width: number;
  height: number;
}

/** A fixed-position portal's effective rendered-to-layout CSS-pixel mapping. */
export interface PortalCoordinateSystem {
  /** Rendered viewport coordinate of the portal's layout origin. */
  originX: number;
  originY: number;
  /** Rendered CSS pixels per portal layout CSS pixel. */
  scaleX: number;
  scaleY: number;
}

/** A position suitable for the portal element's fixed `left`/`top` styles. */
export interface MenuPosition {
  left: number;
  top: number;
}

export interface PortalElementLike {
  getBoundingClientRect: () => {
    left: number;
    top: number;
    width: number;
    height: number;
  };
  clientWidth: number;
  clientHeight: number;
}

type PortalRect = {
  left: number;
  top: number;
  width: number;
  height: number;
};

export const CONTEXT_MENU_GAP = 4;

function finiteOr(value: number, fallback: number): number {
  return Number.isFinite(value) ? value : fallback;
}

function positiveOr(value: number, fallback: number): number {
  return Number.isFinite(value) && value > 0 ? value : fallback;
}

function clamp(value: number, minimum: number, maximum: number): number {
  return Math.min(Math.max(value, minimum), Math.max(minimum, maximum));
}

function readRect(element: PortalElementLike | null | undefined): PortalRect | null {
  if (!element) return null;
  try {
    const rect = element.getBoundingClientRect();
    return {
      left: finiteOr(rect.left, 0),
      top: finiteOr(rect.top, 0),
      width: Math.max(0, finiteOr(rect.width, 0)),
      height: Math.max(0, finiteOr(rect.height, 0)),
    };
  } catch {
    return null;
  }
}

function computedStyleFor(element: PortalElementLike | null | undefined): CSSStyleDeclaration | null {
  if (!element || typeof window === "undefined") return null;
  try {
    if (typeof window.getComputedStyle === "function") {
      return window.getComputedStyle(element as Element);
    }
    if (typeof getComputedStyle === "function") {
      return getComputedStyle(element as Element);
    }
  } catch {
    return null;
  }
  return null;
}

function computedNumber(element: PortalElementLike | null | undefined, property: string): number {
  const styles = computedStyleFor(element);
  if (!styles) return 1;
  try {
    const declared = styles.getPropertyValue(property);
    const computed = property === "zoom" ? (styles as CSSStyleDeclaration & { zoom?: string }).zoom : undefined;
    const parsed = Number.parseFloat(declared || computed || "");
    return positiveOr(parsed, 1);
  } catch {
    return 1;
  }
}

function transformScale(element: PortalElementLike | null | undefined): ViewportPoint {
  const styles = computedStyleFor(element);
  if (!styles) return { x: 1, y: 1 };

  try {
    const transform = styles.transform;
    if (!transform || transform === "none") return { x: 1, y: 1 };
    const values = transform.startsWith("matrix3d(")
      ? transform.slice(9, -1).split(",").map(Number)
      : transform.startsWith("matrix(")
        ? transform.slice(7, -1).split(",").map(Number)
        : [];
    if (values.length === 16) {
      return {
        x: positiveOr(Math.hypot(values[0], values[1]), 1),
        y: positiveOr(Math.hypot(values[4], values[5]), 1),
      };
    }
    if (values.length === 6) {
      return {
        x: positiveOr(Math.hypot(values[0], values[1]), 1),
        y: positiveOr(Math.hypot(values[2], values[3]), 1),
      };
    }
  } catch {
    // A non-matrix transform is still covered by the rendered rectangle when
    // the portal element has usable layout dimensions.
  }
  return { x: 1, y: 1 };
}

function measuredScale(
  element: PortalElementLike | null | undefined,
  rect: PortalRect | null,
  axis: "x" | "y",
): number {
  if (!element || !rect) return Number.NaN;
  const layoutSize = axis === "x" ? element.clientWidth : element.clientHeight;
  const renderedSize = axis === "x" ? rect.width : rect.height;
  return layoutSize > 0 && renderedSize > 0 ? renderedSize / layoutSize : Number.NaN;
}

/**
 * Read the body portal's effective CSS-pixel coordinate system.
 *
 * The project applies its supported UI zoom with
 * `document.documentElement.style.zoom`. The body is the portal's containing
 * layer, so its rendered rectangle divided by its layout client dimensions is
 * the authoritative observation of that zoom and any ancestor scale transform.
 * Root and portal computed values remain fallbacks for mocks or WebViews that
 * report already-scaled rectangles without usable client dimensions.
 */
export function getPortalCoordinateSystem(
  portal: PortalElementLike | null | undefined = typeof document === "undefined" ? null : document.body,
  root: PortalElementLike | null | undefined = typeof document === "undefined" ? null : document.documentElement,
): PortalCoordinateSystem {
  const portalRect = readRect(portal);
  const rootRect = readRect(root);
  const portalScaleX = measuredScale(portal, portalRect, "x");
  const portalScaleY = measuredScale(portal, portalRect, "y");
  const rootScaleX = measuredScale(root, rootRect, "x");
  const rootScaleY = measuredScale(root, rootRect, "y");
  const rootTransform = transformScale(root);
  const portalTransform = portal === root ? { x: 1, y: 1 } : transformScale(portal);
  const explicitZoom = computedNumber(root, "zoom") * (portal === root ? 1 : computedNumber(portal, "zoom"));
  const fallbackScaleX = explicitZoom * rootTransform.x * portalTransform.x;
  const fallbackScaleY = explicitZoom * rootTransform.y * portalTransform.y;

  return {
    originX: finiteOr(portalRect?.left ?? rootRect?.left ?? 0, 0),
    originY: finiteOr(portalRect?.top ?? rootRect?.top ?? 0, 0),
    scaleX: positiveOr(portalScaleX, positiveOr(rootScaleX, fallbackScaleX)),
    scaleY: positiveOr(portalScaleY, positiveOr(rootScaleY, fallbackScaleY)),
  };
}

/**
 * Convert a viewport client point into the portal's fixed-position CSS pixels.
 * The gap is applied in rendered viewport pixels, keeping the visible menu just
 * below/right of the pointer while avoiding any tree or page scroll offsets.
 */
export function normalizeViewportCoordinates(
  point: ViewportPoint,
  coordinateSystem: PortalCoordinateSystem,
  gap = CONTEXT_MENU_GAP,
): MenuPosition {
  const scaleX = positiveOr(coordinateSystem.scaleX, 1);
  const scaleY = positiveOr(coordinateSystem.scaleY, 1);
  const renderedGap = finiteOr(gap, CONTEXT_MENU_GAP);
  return {
    left: (finiteOr(point.x, 0) + renderedGap - finiteOr(coordinateSystem.originX, 0)) / scaleX,
    top: (finiteOr(point.y, 0) + renderedGap - finiteOr(coordinateSystem.originY, 0)) / scaleY,
  };
}

/** Resolve the visual viewport without falling back to layout/page scroll coordinates. */
export function getVisualViewportBounds(
  visualViewport: {
    width: number;
    height: number;
    offsetLeft?: number;
    offsetTop?: number;
  } | null | undefined,
  fallback: { width: number; height: number },
): ViewportBounds {
  const width = positiveOr(visualViewport?.width ?? Number.NaN, positiveOr(fallback.width, 0));
  const height = positiveOr(visualViewport?.height ?? Number.NaN, positiveOr(fallback.height, 0));
  return {
    left: finiteOr(visualViewport?.offsetLeft ?? 0, 0),
    top: finiteOr(visualViewport?.offsetTop ?? 0, 0),
    width,
    height,
  };
}

/**
 * Clamp after the menu has rendered and supplied its real viewport rectangle.
 *
 * `renderedMenu` is deliberately measured geometry, not a reservation guessed
 * from menu classes. The correction is converted back to fixed-position CSS
 * pixels with the effective portal scale so zoom never causes proportional
 * lower-right drift.
 */
export function clampMeasuredMenuPosition({
  pointer,
  currentPosition,
  renderedMenu,
  viewport,
  coordinateSystem,
  gap = CONTEXT_MENU_GAP,
}: {
  pointer: ViewportPoint;
  currentPosition: MenuPosition;
  renderedMenu: RenderedMenuBounds;
  viewport: ViewportBounds;
  coordinateSystem: PortalCoordinateSystem;
  gap?: number;
}): MenuPosition {
  const scaleX = positiveOr(coordinateSystem.scaleX, 1);
  const scaleY = positiveOr(coordinateSystem.scaleY, 1);
  const viewportLeft = finiteOr(viewport.left, 0);
  const viewportTop = finiteOr(viewport.top, 0);
  const viewportRight = viewportLeft + positiveOr(viewport.width, 0);
  const viewportBottom = viewportTop + positiveOr(viewport.height, 0);
  const menuWidth = Math.max(0, finiteOr(renderedMenu.width, 0));
  const menuHeight = Math.max(0, finiteOr(renderedMenu.height, 0));
  const renderedGap = finiteOr(gap, CONTEXT_MENU_GAP);
  const desiredLeft = finiteOr(pointer.x, 0) + renderedGap;
  const desiredTop = finiteOr(pointer.y, 0) + renderedGap;
  const renderedLeft = clamp(desiredLeft, viewportLeft, viewportRight - menuWidth);
  const renderedTop = clamp(desiredTop, viewportTop, viewportBottom - menuHeight);

  return {
    left: finiteOr(currentPosition.left, 0) + (renderedLeft - finiteOr(renderedMenu.left, 0)) / scaleX,
    top: finiteOr(currentPosition.top, 0) + (renderedTop - finiteOr(renderedMenu.top, 0)) / scaleY,
  };
}
