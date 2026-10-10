import type {
  PendingDiff,
  WorkspaceDirectoryEntry,
  WorkspaceDirectoryStat,
  WorkspaceFileEntry,
} from "../ipc/codeMode";

export interface WorkspaceTreeFileNode {
  kind: "file";
  name: string;
  path: string;
  added: number;
  removed: number;
  pending: boolean;
  untracked: boolean;
  modified: boolean;
}

export interface WorkspaceTreeFolderNode {
  kind: "folder";
  name: string;
  path: string;
  children: WorkspaceTreeNode[];
  added: number;
  removed: number;
  pending: boolean;
}

export type WorkspaceTreeNode = WorkspaceTreeFileNode | WorkspaceTreeFolderNode;

export function workspaceDirectoryEntriesToNodes(
  entries: WorkspaceDirectoryEntry[],
  files: WorkspaceFileEntry[] = [],
  directoryStats: WorkspaceDirectoryStat[] = [],
): WorkspaceTreeNode[] {
  const filesByPath = new Map(files.map((file) => [file.path, file]));
  const statsByPath = new Map(directoryStats.map((stat) => [stat.path, stat]));
  return entries.map((entry) => {
    if (entry.isDirectory) {
      const stat = statsByPath.get(entry.path);
      return {
        kind: "folder" as const,
        name: entry.name,
        path: entry.path,
        children: [],
        added: stat?.added ?? 0,
        removed: stat?.removed ?? 0,
        pending: stat?.pending ?? false,
      };
    }
    const file = filesByPath.get(entry.path);
    return {
      kind: "file" as const,
      name: entry.name,
      path: entry.path,
      added: file?.added ?? 0,
      removed: file?.removed ?? 0,
      pending: file?.pending ?? false,
      untracked: file?.untracked ?? false,
      modified: file?.modified ?? false,
    };
  });
}

/**
 * Diff selection scope for the viewport diff area.
 * - null: show every pending diff (no selection).
 * - file: show only that file's diff.
 * - folder: show the combined diffs of every changed file under that folder.
 */
export type DiffScope = { path: string; kind: "file" | "folder" } | null;

interface MutableFolder {
  name: string;
  path: string;
  folders: Map<string, MutableFolder>;
  files: WorkspaceTreeFileNode[];
}

function newFolder(name: string, path: string): MutableFolder {
  return { name, path, folders: new Map(), files: [] };
}

function finalizeFolder(
  folder: MutableFolder,
  directoryStats: ReadonlyMap<string, WorkspaceDirectoryStat>,
): WorkspaceTreeFolderNode {
  const childFolders = [...folder.folders.values()]
    .map((child) => finalizeFolder(child, directoryStats))
    .sort((left, right) => left.name.localeCompare(right.name));
  const childFiles = [...folder.files].sort((left, right) => left.name.localeCompare(right.name));
  const children: WorkspaceTreeNode[] = [...childFolders, ...childFiles];
  const fullStat = directoryStats.get(folder.path);
  return {
    kind: "folder",
    name: folder.name,
    path: folder.path,
    children,
    added: fullStat?.added ?? children.reduce((sum, child) => sum + child.added, 0),
    removed: fullStat?.removed ?? children.reduce((sum, child) => sum + child.removed, 0),
    pending: fullStat?.pending ?? children.some((child) => child.pending),
  };
}

/**
 * Builds a nested folder/file tree from the flat workspace file list
 * (paths are root-relative with "/" separators). Folders sort before files;
 * both sort alphabetically within a level.
 */
export function buildWorkspaceTreeNodes(
  files: WorkspaceFileEntry[],
  directoryStats: WorkspaceDirectoryStat[] = [],
): WorkspaceTreeNode[] {
  const root = newFolder("", "");
  for (const stat of directoryStats) {
    const segments = stat.path.split("/").filter(Boolean);
    let cursor = root;
    for (const segment of segments) {
      const path = cursor.path ? `${cursor.path}/${segment}` : segment;
      let next = cursor.folders.get(segment);
      if (!next) {
        next = newFolder(segment, path);
        cursor.folders.set(segment, next);
      }
      cursor = next;
    }
  }
  for (const file of files) {
    const segments = file.path.split("/").filter(Boolean);
    if (segments.length === 0) continue;
    let cursor = root;
    for (const segment of segments.slice(0, -1)) {
      const path = cursor.path ? `${cursor.path}/${segment}` : segment;
      let next = cursor.folders.get(segment);
      if (!next) {
        next = newFolder(segment, path);
        cursor.folders.set(segment, next);
      }
      cursor = next;
    }
    cursor.files.push({
      kind: "file",
      name: segments[segments.length - 1],
      path: file.path,
      added: file.added,
      removed: file.removed,
      pending: file.pending,
      untracked: file.untracked,
      modified: file.modified,
    });
  }
  const statsByPath = new Map(directoryStats.map((stat) => [stat.path, stat]));
  return finalizeFolder(root, statsByPath).children;
}

/** Files with pending or committed-but-unstaged changes, i.e. "touched" files. */
export function touchedFiles(files: WorkspaceFileEntry[]): WorkspaceFileEntry[] {
  return files.filter((file) => file.pending || file.added > 0 || file.removed > 0);
}

/**
 * Resolves which pending diffs the viewport diff area should show for the
 * current selection: a single file's diff, or the combined diffs of all
 * changed files inside a folder.
 */
export function diffsInScope(diffs: PendingDiff[], scope: DiffScope): PendingDiff[] {
  if (!scope) return diffs;
  if (scope.kind === "file") return diffs.filter((diff) => diff.path === scope.path);
  const prefix = `${scope.path}/`;
  return diffs.filter((diff) => diff.path.startsWith(prefix));
}

/** Resolves which path-keyed records (e.g. applied diffs) fall in the current
 *  viewport scope — the same file/folder rules as {@link diffsInScope}. */
export function pathsInScope<T extends { path: string }>(records: T[], scope: DiffScope): T[] {
  if (!scope) return records;
  if (scope.kind === "file") return records.filter((record) => record.path === scope.path);
  const prefix = `${scope.path}/`;
  return records.filter((record) => record.path.startsWith(prefix));
}

/** User-facing label for the active diff scope. */
export function diffScopeLabel(scope: DiffScope): string {
  if (!scope) return "All changes";
  return scope.kind === "folder" ? `${scope.path}/` : scope.path;
}

/**
 * Folder expansion state for the Project Root tree. The set holds only the
 * folders the user explicitly opened, so every folder starts collapsed: a
 * fresh tree, a workspace refresh, or a rebuilt node list can never re-open
 * folders the user did not open themselves.
 */
export function isFolderExpanded(expandedFolders: ReadonlySet<string>, path: string): boolean {
  return expandedFolders.has(path);
}

/** Flips one folder open/closed without touching the rest of the user's state. */
export function toggleFolderExpansion(
  expandedFolders: ReadonlySet<string>,
  path: string,
): ReadonlySet<string> {
  const next = new Set(expandedFolders);
  if (next.has(path)) next.delete(path);
  else next.add(path);
  return next;
}

/**
 * Client-side tree search: keeps only folders that contain a matching file
 * (by case-insensitive substring on the file's full path) and returns the
 * set of folder paths that must be force-expanded to reveal every match.
 * An empty query returns the tree unfiltered with no forced expansion.
 */
export function filterWorkspaceTreeNodes(
  nodes: WorkspaceTreeNode[],
  query: string,
): { nodes: WorkspaceTreeNode[]; matchedFolders: ReadonlySet<string> } {
  const trimmed = query.trim().toLowerCase();
  if (!trimmed) return { nodes, matchedFolders: new Set() };
  const matchedFolders = new Set<string>();

  function filterLevel(level: WorkspaceTreeNode[]): WorkspaceTreeNode[] {
    const result: WorkspaceTreeNode[] = [];
    for (const node of level) {
      if (node.kind === "file") {
        if (node.path.toLowerCase().includes(trimmed)) result.push(node);
        continue;
      }
      const children = filterLevel(node.children);
      if (children.length > 0) {
        matchedFolders.add(node.path);
        result.push({ ...node, children });
      }
    }
    return result;
  }

  return { nodes: filterLevel(nodes), matchedFolders };
}
