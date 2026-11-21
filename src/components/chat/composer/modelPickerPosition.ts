export const MODEL_PICKER_MENU_GAP = 8;
export const MODEL_PICKER_VIEWPORT_PADDING = 8;
export const MODEL_PICKER_MENU_WIDTH = 380;
export const MODEL_PICKER_MENU_MAX_HEIGHT = 420;

export interface ModelPickerAnchorRect {
  top: number;
  bottom: number;
  left: number;
  right: number;
}

export interface ModelPickerViewport {
  width: number;
  height: number;
}

export interface ModelPickerMenuSize {
  width: number;
  /** The menu's full scroll height, before its viewport max-height is applied. */
  contentHeight: number;
}

export interface ModelPickerPosition {
  left: number;
  top: number;
  width: number;
  maxHeight: number;
  placement: "above" | "below";
}

function clamp(value: number, min: number, max: number): number {
  return Math.max(min, Math.min(value, max));
}

/**
 * Place the model menu in viewport coordinates, keeping it inside the visible
 * viewport and choosing the side of its trigger with the most usable room.
 * The caller portals the menu to the document body so pane overflow does not
 * clip it, and recalculates this geometry on resize/scroll.
 */
export function calculateModelPickerPosition(
  anchor: ModelPickerAnchorRect,
  menu: ModelPickerMenuSize,
  viewport: ModelPickerViewport,
): ModelPickerPosition {
  const padding = MODEL_PICKER_VIEWPORT_PADDING;
  const gap = MODEL_PICKER_MENU_GAP;
  const maxWidth = Math.max(0, viewport.width - padding * 2);
  const width = Math.min(menu.width || MODEL_PICKER_MENU_WIDTH, maxWidth);
  const maxViewportHeight = Math.max(0, viewport.height - padding * 2);
  const desiredHeight = Math.min(
    Math.max(0, menu.contentHeight),
    MODEL_PICKER_MENU_MAX_HEIGHT,
    maxViewportHeight,
  );
  const aboveSpace = Math.max(0, anchor.top - gap - padding);
  const belowSpace = Math.max(0, viewport.height - anchor.bottom - gap - padding);

  let placement: ModelPickerPosition["placement"];
  if (aboveSpace >= desiredHeight) placement = "above";
  else if (belowSpace >= desiredHeight) placement = "below";
  else placement = aboveSpace >= belowSpace ? "above" : "below";

  const sideSpace = placement === "above" ? aboveSpace : belowSpace;
  const maxHeight = Math.min(MODEL_PICKER_MENU_MAX_HEIGHT, maxViewportHeight, sideSpace);
  const renderedHeight = Math.min(desiredHeight, maxHeight);
  const rightEdge = viewport.width - padding;
  const maxLeft = Math.max(padding, rightEdge - width);
  let left = anchor.left;
  if (left + width > rightEdge) left = anchor.right - width;
  left = clamp(left, padding, maxLeft);

  const preferredTop = placement === "above"
    ? anchor.top - gap - renderedHeight
    : anchor.bottom + gap;
  const maxTop = Math.max(padding, viewport.height - padding - renderedHeight);

  return {
    left,
    top: clamp(preferredTop, padding, maxTop),
    width,
    maxHeight,
    placement,
  };
}
