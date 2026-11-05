/**
 * A local result (a static HTML output) waiting to open in the internal
 * Browser.
 *
 * The browser's native host only exists once its surface has mounted and
 * claimed its bounds, so the request waits here until the panel for this
 * session takes it. The panel then opens it through `browser_pane_open_local`:
 * the path is authorized and served over Code Dweller's own loopback route,
 * never handed to the page as `file://`, and no server process is started for
 * a file that does not need one.
 *
 * Deliberately free of imports: the browser panel reads this, and nothing
 * that panel loads should drag the panel controller in with it.
 */
let pending: { path: string; sessionId: string; sandboxHtml: boolean } | null = null;
const listeners = new Set<() => void>();

export function requestBrowserLocalOpen(path: string, sessionId: string, sandboxHtml = false): void {
  pending = { path, sessionId, sandboxHtml };
  for (const listener of listeners) listener();
}

/** The browser panel for `sessionId` claims its pending request, once. */
export function takeBrowserLocalOpen(
  sessionId: string | null,
): { path: string; sandboxHtml: boolean } | null {
  if (!pending || !sessionId || pending.sessionId !== sessionId) return null;
  const { path, sandboxHtml } = pending;
  pending = null;
  return { path, sandboxHtml };
}

export function subscribeBrowserLocalOpen(listener: () => void): () => void {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}
