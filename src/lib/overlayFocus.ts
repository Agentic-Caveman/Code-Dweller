/** Release focus before an approval overlay disables or removes its controls.
 * Browser focus reassignment after unmount can scroll an unrelated chat
 * surface. Never reposition the timeline or blur an element outside the
 * overlay that is actually being resolved. */
export function releaseOverlayFocus(selector: string): void {
  if (typeof document === "undefined" || typeof HTMLElement === "undefined") return;
  const active = document.activeElement;
  if (active instanceof HTMLElement && active.closest(selector)) active.blur();
}
