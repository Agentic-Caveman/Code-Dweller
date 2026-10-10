/**
 * The path a reader recognises, from the path the runtime actually wrote to.
 *
 * A delegated run works inside a worker checkout, so its evidence records a
 * physical location like
 * `\\?\C:\Users\me\.codedweller\worker-roots\p-89e0…\sess-179…\checkout\src\app.ts`.
 * That is provenance: it identifies where the bytes were written, not which
 * file the user changed. Showing it as the file's name makes a one-line edit
 * unreadable and tells the reader nothing they can act on.
 *
 * The checkout marker is the boundary between the two: everything after it is
 * the project-relative path, which is the same whichever worker produced it.
 */

const CHECKOUT_MARKER = /[\\/]checkout[\\/]/i;
const VERBATIM_PREFIX = /^\\\\\?\\(?:UNC\\)?/;

/** Strips Windows' extended-length prefix and normalises separators. */
function normalize(path: string): string {
  return path.replace(VERBATIM_PREFIX, "").replace(/\\/g, "/");
}

/**
 * Project-relative path for display, or the normalised path unchanged when it
 * is not inside a worker checkout.
 */
export function logicalWorkspacePath(path: string): string {
  const match = CHECKOUT_MARKER.exec(path);
  if (!match) return normalize(path);
  return normalize(path.slice(match.index + match[0].length));
}

/** True when the physical path says something the logical one does not. */
export function hasDistinctPhysicalPath(path: string): boolean {
  return logicalWorkspacePath(path) !== normalize(path);
}
