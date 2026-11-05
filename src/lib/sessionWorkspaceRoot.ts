/** The workspace root a newly created session starts with.
 *
 *  A new session starts EMPTY — the Project Root picker resets to "select
 *  root" and the workspace is the app's own source root until a folder is
 *  picked. This used to copy whatever root was active at that instant, so a new
 *  session silently adopted the previous session's project, and a new session
 *  made from a rootless one inherited nothing while the picker still showed a
 *  folder.
 *
 *  An explicitly requested root (opening a session into a known project) still
 *  wins; only the implicit copy is gone.
 */
export function workspaceRootForNewSession(
  requestedRoot: string | null | undefined,
): string | null {
  if (!requestedRoot) return null;
  return requestedRoot.trim() || null;
}
