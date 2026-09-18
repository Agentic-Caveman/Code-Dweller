/**
 * Suppression for OS-level child surfaces (currently the live browser webview).
 *
 * A Tauri child webview is composited by the OS above the whole page: it
 * ignores z-index, stacking contexts and any DOM overlay drawn over it. So
 * anything that must render above the app — Cave Paintings, a modal, a
 * full-screen dialog — has to ask the native surface to stand down first, or it
 * will draw *underneath* a black rectangle.
 *
 * Reference-counted, because overlays can nest: the surface returns only when
 * the last claim is released.
 */

type Listener = (suppressed: boolean) => void;

let depth = 0;
const listeners = new Set<Listener>();

function notify() {
  const suppressed = depth > 0;
  for (const listener of listeners) listener(suppressed);
}

/**
 * Hide native child surfaces until the returned function is called. Safe to
 * call the releaser more than once.
 */
export function suppressNativeSurfaces(): () => void {
  depth += 1;
  if (depth === 1) notify();
  let released = false;
  return () => {
    if (released) return;
    released = true;
    depth = Math.max(0, depth - 1);
    if (depth === 0) notify();
  };
}

export function nativeSurfacesSuppressed(): boolean {
  return depth > 0;
}

export function subscribeNativeSuppression(listener: Listener): () => void {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}
