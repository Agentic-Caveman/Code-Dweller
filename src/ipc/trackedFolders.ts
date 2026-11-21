import { invoke } from "../diagnostics/transitionInstrumentation";

export const TRACKED_FOLDER_COMMANDS = {
  list: "tracked_folders_list",
  add: "tracked_folders_add",
  remove: "tracked_folders_remove",
  listDirectory: "tracked_folder_list_directory",
  readFile: "tracked_folder_read_file",
  search: "tracked_folder_search",
} as const;

/** Notify already-mounted Project Folder panels when composition changes elsewhere. */
export const TRACKED_FOLDERS_CHANGED = "codedweller:tracked-folders-changed";

function notifyTrackedFoldersChanged(sessionId: string) {
  if (typeof window !== "undefined") {
    window.dispatchEvent(new CustomEvent(TRACKED_FOLDERS_CHANGED, { detail: sessionId }));
  }
}

export type TrackedFolderAvailability =
  | "available"
  | "missing"
  | "identity_changed"
  | "unreadable";

export interface TrackedFolderRecord {
  id: string;
  canonicalPath: string;
  directoryIdentity: string;
  addedAt: string;
  availability: TrackedFolderAvailability;
  displayName?: string | null;
  git?: boolean | null;
}

export interface TrackedFolderComposition {
  sessionId: string;
  revision: number;
  folders: TrackedFolderRecord[];
}

export interface TrackedFolderDirectoryEntry {
  name: string;
  isDirectory: boolean;
  isReparse: boolean;
  followable: boolean;
}

export interface TrackedFolderDirectoryListing {
  folderId: string;
  compositionRevision: number;
  canonicalPath: string;
  directoryIdentity: string;
  relativePath: string;
  entries: TrackedFolderDirectoryEntry[];
  truncated: boolean;
}

export interface TrackedFolderReadRange {
  startLine: number;
  endLine: number;
}

export interface TrackedFolderFileContent {
  folderId: string;
  compositionRevision: number;
  canonicalPath: string;
  directoryIdentity: string;
  relativePath: string;
  content: string;
  startLine: number;
  endLine: number;
  totalLines: number;
}

export interface TrackedFolderSearchOptions {
  caseSensitive?: boolean;
  maxResults?: number;
  maxFiles?: number;
  maxBytes?: number;
}

export interface TrackedFolderSearchHit {
  path: string;
  line: number;
  text: string;
}

export interface TrackedFolderSearchResult {
  folderId: string;
  compositionRevision: number;
  canonicalPath: string;
  directoryIdentity: string;
  relativePath: string;
  hits: TrackedFolderSearchHit[];
  scannedFiles: number;
  scannedBytes: number;
  truncated: boolean;
}

export async function trackedFoldersList(
  sessionId: string,
): Promise<TrackedFolderComposition> {
  return invoke<TrackedFolderComposition>(TRACKED_FOLDER_COMMANDS.list, { sessionId });
}

export async function trackedFoldersAdd(
  sessionId: string,
  path: string,
): Promise<TrackedFolderComposition> {
  const composition = await invoke<TrackedFolderComposition>(TRACKED_FOLDER_COMMANDS.add, { sessionId, path });
  notifyTrackedFoldersChanged(sessionId);
  return composition;
}

export async function trackedFoldersRemove(
  sessionId: string,
  folderId: string,
): Promise<TrackedFolderComposition> {
  const composition = await invoke<TrackedFolderComposition>(TRACKED_FOLDER_COMMANDS.remove, { sessionId, folderId });
  notifyTrackedFoldersChanged(sessionId);
  return composition;
}

export async function trackedFolderListDirectory(
  sessionId: string,
  folderId: string,
  relativePath: string,
): Promise<TrackedFolderDirectoryListing> {
  return invoke<TrackedFolderDirectoryListing>(TRACKED_FOLDER_COMMANDS.listDirectory, {
    sessionId,
    folderId,
    relativePath,
  });
}

export async function trackedFolderReadFile(
  sessionId: string,
  folderId: string,
  relativePath: string,
  optionalRange?: TrackedFolderReadRange,
): Promise<TrackedFolderFileContent> {
  return invoke<TrackedFolderFileContent>(TRACKED_FOLDER_COMMANDS.readFile, {
    sessionId,
    folderId,
    relativePath,
    optionalRange,
  });
}

export async function trackedFolderSearch(
  sessionId: string,
  folderId: string,
  relativePath: string,
  query: string,
  options?: TrackedFolderSearchOptions,
): Promise<TrackedFolderSearchResult> {
  return invoke<TrackedFolderSearchResult>(TRACKED_FOLDER_COMMANDS.search, {
    sessionId,
    folderId,
    relativePath,
    query,
    options,
  });
}
