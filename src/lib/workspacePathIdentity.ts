/**
 * Stable comparison key for Windows workspace roots.
 *
 * Rust canonicalization may return the extended-length `\\?\` spelling while
 * session state still carries the ordinary drive/UNC spelling. Those strings
 * name the same filesystem location and must not cause viewport re-hydration.
 */
export function workspacePathIdentity(path: string): string {
  return path
    .replace(/^\\\\\?\\UNC\\/i, "\\\\")
    .replace(/^\\\\\?\\/i, "")
    .replace(/\\/g, "/")
    .replace(/\/+$/, "")
    .toLowerCase();
}

export function sameWorkspacePath(left: string | null | undefined, right: string | null | undefined): boolean {
  if (!left || !right) return left == null && right == null;
  return workspacePathIdentity(left) === workspacePathIdentity(right);
}

/** Human-facing filesystem path for Copy full path. Keep the canonical path
 * untouched for authorization; Windows' extended-length prefix is only useful
 * to Win32 APIs, not to someone pasting a path into another application.
 * Only convert drive and UNC paths that have an ordinary equivalent.
 */
export function copyableWorkspacePath(path: string): string {
  return path
    .replace(/^\\\\\?\\UNC\\(?=[^\\])/i, "\\\\")
    .replace(/^\\\\\?\\(?=[A-Za-z]:\\)/i, "");
}
