import { invoke } from "../diagnostics/transitionInstrumentation";

/**
 * Additional writable locations: user-selected folders the agent may write
 * to in one Main session. These are filesystem capabilities
 * only — never project roots, never workspace composition (no R/M/Wi, git
 * integration, or ownership change). The store is backend-owned; the UI can
 * only add/remove through these commands.
 */
export const WORKSPACE_LOCATIONS_COMMANDS = {
  list: "additional_writable_locations_list",
  add: "additional_writable_locations_add",
  remove: "additional_writable_locations_remove",
} as const;

export interface AdditionalWritableLocation {
  path: string;
  addedAt: string;
}

export interface WritableFolderGitView {
  branch: string | null;
  /** Git-repository-relative prefix of the granted folder (empty for a repository root). */
  folderPrefix: string;
  added: number;
  removed: number;
  diff: import("./codeMode").WorkspaceGitDiff | null;
}

export type WritableFolderDiffView = "uncommitted" | "unstaged" | "staged" | "committed" | "branch";

/** Browsing and diff inspection do not expand the grant, workspace root or commit scope. */
export async function writableFolderDirectory(sessionId: string, root: string, path = "") {
  return invoke<import("./codeMode").WorkspaceDirectoryListing>("writable_folder_directory", { sessionId, root, path });
}

export async function writableFolderFileContent(sessionId: string, root: string, path: string) {
  return invoke<{ content: string | null; message: string | null }>("writable_folder_file_content", {
    sessionId, root, path,
  });
}

/** User-clicked context-menu actions revalidate the exact live session grant in Rust. */
export async function writableFolderPathAction(
  sessionId: string,
  root: string,
  path: string,
  action: "resolve" | "reveal" | "open-default",
): Promise<string> {
  return invoke<string>("writable_folder_path_action", { sessionId, root, path, action });
}

export async function writableFolderGitDiff(
  sessionId: string,
  root: string,
  view: WritableFolderDiffView = "uncommitted",
  filePath?: string,
  cursor?: string,
): Promise<WritableFolderGitView> {
  return invoke<WritableFolderGitView>("writable_folder_git_diff", {
    sessionId, root, view, filePath: filePath ?? null, cursor: cursor ?? null,
  });
}

export const WRITABLE_LOCATIONS_CHANGED = "codedweller:writable-locations-changed";

function notifyLocationsChanged(sessionId: string) {
    if (typeof window !== "undefined") {
    window.dispatchEvent(new CustomEvent(WRITABLE_LOCATIONS_CHANGED, { detail: sessionId }));
  }
}

export async function listAdditionalWritableLocations(
  sessionId: string,
): Promise<AdditionalWritableLocation[]> {
  return invoke<AdditionalWritableLocation[]>(WORKSPACE_LOCATIONS_COMMANDS.list, {
    sessionId,
  });
}

export async function addAdditionalWritableLocation(
  sessionId: string,
  path: string,
): Promise<AdditionalWritableLocation> {
  const location = await invoke<AdditionalWritableLocation>(WORKSPACE_LOCATIONS_COMMANDS.add, {
    sessionId,
    path,
  });
  notifyLocationsChanged(sessionId);
  return location;
}

export async function removeAdditionalWritableLocation(
  sessionId: string,
  path: string,
): Promise<boolean> {
  const removed = await invoke<boolean>(WORKSPACE_LOCATIONS_COMMANDS.remove, {
    sessionId,
    path,
  });
  notifyLocationsChanged(sessionId);
  return removed;
}
