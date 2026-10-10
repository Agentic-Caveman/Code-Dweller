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
