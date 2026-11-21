import { useEffect } from "react";
import { suppressNativeSurfaces } from "../lib/nativeOverlaySuppression";

/**
 * WebView2's native child surface is painted above DOM z-indexes. A visible
 * overlay must hide it before its content can cover the browser pane.
 *
 * These are interactive overlays, not tooltips or persistent panels. Keep
 * semantic dialogs/menus as the default so new overlays automatically work;
 * the data selectors cover existing full-screen layers without dialog roles.
 */
export const NATIVE_BLOCKING_OVERLAY_SELECTOR = [
  'dialog[open]',
  '[role="dialog"]',
  '[aria-modal="true"]',
  '[role="menu"]',
  '[role="listbox"]',
  '[data-center-stage-overlay]',
  '[data-paint-overlay]',
  '[data-vision-warning]',
  '[data-smart-paste-modal]',
  '[data-first-run-flow]',
  '[data-task-activity-modal]',
  '[data-fafo-confirm]',
  '[data-messaging-token-modal]',
].join(", ");

function visibleBlockingOverlay(root: Document): boolean {
  // Native WebView2 only needs to stand down when a blocking overlay occupies
  // the SAME visible screen area as its browser hole. In particular, chat
  // history can contain inline OpenUI chips with role="listbox" thousands of
  // pixels above the viewport: getClientRects().length is nonzero for those
  // off-screen elements, and previously kept the browser hidden forever.
  const viewport = { left: 0, top: 0, right: window.innerWidth, bottom: window.innerHeight };
  const intersects = (a: DOMRect, b: Pick<DOMRect, "left" | "right" | "top" | "bottom">) =>
    a.right > b.left && a.left < b.right && a.bottom > b.top && a.top < b.bottom;
  const browserHoles = Array.from(root.querySelectorAll<HTMLElement>("[data-browser-hole]"))
    .filter((hole) => hole.getClientRects().length > 0
      && window.getComputedStyle(hole).visibility !== "hidden"
      && intersects(hole.getBoundingClientRect(), viewport))
    .map((hole) => hole.getBoundingClientRect());
  if (!browserHoles.length) return false;
  for (const overlay of root.querySelectorAll<HTMLElement>(NATIVE_BLOCKING_OVERLAY_SELECTOR)) {
    // Hidden Activity panels remain mounted. Their dialogs and menus cannot
    // suppress a browser belonging to the visible workspace.
    if (overlay.getClientRects().length === 0) continue;
    if (window.getComputedStyle(overlay).visibility === "hidden") continue;
    // A native modal's backdrop covers the viewport beyond the dialog box.
    if (overlay.matches("dialog:modal")) return true;
    const bounds = overlay.getBoundingClientRect();
    if (!intersects(bounds, viewport)) continue;
    if (browserHoles.some((hole) => intersects(bounds, hole))) return true;
  }
  return false;
}

function containsBlockingOverlay(node: Node): boolean {
  if (node.nodeType !== 1) return false;
  const element = node as Element;
  return element.matches(NATIVE_BLOCKING_OVERLAY_SELECTOR)
    || element.matches("[data-browser-hole]")
    || element.querySelector(NATIVE_BLOCKING_OVERLAY_SELECTOR) !== null
    || element.querySelector("[data-browser-hole]") !== null;
}

/**
 * One host for the complete window, including body portals and native
 * <dialog> top-layer changes. Mutation observation only rechecks the viewport
 * when an overlay subtree enters/leaves or a related visibility attribute
 * changes; streaming chat text never causes a full-page selector walk.
 */
export function watchNativeOverlaySuppression(root: Document = document): () => void {
  let release: (() => void) | null = null;
  const reconcile = () => {
    const blocked = visibleBlockingOverlay(root);
    if (blocked && !release) release = suppressNativeSurfaces();
    if (!blocked && release) {
      release();
      release = null;
    }
  };
  const observer = new MutationObserver((records) => {
    if (!records.some((record) => {
      if (record.type === "attributes") {
        // When a native <dialog> closes, or a dialog/menu loses its role, it
        // no longer matches our selector. Still rescan on that transition so
        // the browser is reliably restored.
        if (record.attributeName === "open" || record.attributeName === "role"
          || record.attributeName === "aria-modal") return true;
        return containsBlockingOverlay(record.target);
      }
      for (const node of record.addedNodes) if (containsBlockingOverlay(node)) return true;
      for (const node of record.removedNodes) if (containsBlockingOverlay(node)) return true;
      return false;
    })) return;
    reconcile();
  });
  observer.observe(root.body, {
    subtree: true,
    childList: true,
    attributes: true,
    attributeFilter: ["open", "hidden", "style", "class", "role", "aria-modal", "aria-hidden"],
  });
  // Scrolling does not alter an inline listbox's attributes or its layout
  // rectangles count. Recheck its actual viewport intersection on scroll.
  root.addEventListener("scroll", reconcile, true);
  window.addEventListener("resize", reconcile);
  reconcile();
  return () => {
    observer.disconnect();
    root.removeEventListener("scroll", reconcile, true);
    window.removeEventListener("resize", reconcile);
    release?.();
    release = null;
  };
}

export function NativeOverlaySuppressionRuntime() {
  useEffect(() => watchNativeOverlaySuppression(), []);
  return null;
}
