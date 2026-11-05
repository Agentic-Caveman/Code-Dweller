import type { PendingDiff, WorkspaceGitDiff, WorkspaceGitDiffFile } from "../ipc/codeMode";
import { parseGitDiffFiles, parseGitDiffLines, type GitDiffFile, type GitDiffLine } from "./gitDiffModel";
import { diffScopeLabel, diffsInScope, type DiffScope } from "./workspaceTreeModel";

export type LiveDiffRenderState =
  | { kind: "pending"; scopedDiffs: PendingDiff[]; scopeLabel: string }
  | {
      kind: "git";
      files: GitDiffFile[];
      lines: GitDiffLine[];
      rawDiff: string;
      /** What the loaded diff actually covers — see {@link loadedScopeLabel}. */
      scopeLabel: string;
      refreshing: boolean;
      complete: boolean;
      totalBytes: number | null;
      returnedBytes: number;
      nextCursor: string | null;
    }
  | { kind: "loading"; message: string }
  | { kind: "error"; message: string }
  | { kind: "empty"; message: string };

export interface LiveDiffRenderInput {
  pendingDiffs: PendingDiff[];
  scope: DiffScope;
  gitDiff: WorkspaceGitDiff | null;
  gitDiffLoading: boolean;
  gitDiffError: string | null;
}

export function buildLiveDiffRenderState({
  pendingDiffs,
  scope,
  gitDiff,
  gitDiffLoading,
  gitDiffError,
}: LiveDiffRenderInput): LiveDiffRenderState {
  const scopeLabel = diffScopeLabel(scope);
  const scopedDiffs = diffsInScope(pendingDiffs, scope);
  if (scopedDiffs.length > 0) {
    return { kind: "pending", scopedDiffs, scopeLabel };
  }
  const rawDiff = gitDiff?.diff ?? "";
  const lines = parseGitDiffLines(rawDiff);
  const parsedFiles = parseGitDiffFiles(rawDiff);
  const files = mergeGitDiffFiles(parsedFiles, gitDiff?.fileIndex ?? []);
  if (files.length > 0) {
    return {
      kind: "git",
      files,
      lines,
      rawDiff,
      scopeLabel: loadedScopeLabel(gitDiff, scopeLabel),
      refreshing: gitDiffLoading,
      complete: gitDiff?.complete ?? true,
      totalBytes: gitDiff?.totalBytes ?? null,
      returnedBytes: gitDiff?.returnedBytes ?? rawDiff.length,
      nextCursor: gitDiff?.nextCursor ?? null,
    };
  }
  // "Loading" means "nothing is known for this scope yet", not "a request is in
  // flight". The store keeps the previous result across a reload of the same
  // scope, so once a scope has answered, a re-poll must keep showing that
  // answer — exactly what the `git` branch above already does with
  // `refreshing`. Without this, an empty scope flipped between the loading and
  // empty messages on every refresh, and the workspace watcher fires often
  // enough (any build output, any git operation) to make that a visible
  // flicker rather than a single flash.
  if (gitDiffLoading && !gitDiff) {
    return { kind: "loading", message: `Loading git changes for ${scopeLabel}.` };
  }
  if (gitDiffError) {
    return { kind: "error", message: gitDiffError };
  }
  return { kind: "empty", message: `No pending or git changes in ${scopeLabel}.` };
}

/**
 * Names what the loaded diff body actually covers, which is not always the
 * tree selection. Fetching one file's body on demand ("View diff") answers
 * with a file-scoped response while the selection is still the whole tree, and
 * labelling that "All changes" — as reading the selection alone did — told the
 * reader they were looking at every change when one file was on screen.
 */
function loadedScopeLabel(gitDiff: WorkspaceGitDiff | null, selectionLabel: string): string {
  if (gitDiff?.scopeKind === "file" && gitDiff.path) return gitDiff.path;
  if (gitDiff?.scopeKind === "folder" && gitDiff.path) return `${gitDiff.path}/`;
  return selectionLabel;
}

function mergeGitDiffFiles(parsed: GitDiffFile[], summaries: WorkspaceGitDiffFile[]): GitDiffFile[] {
  if (summaries.length === 0) return parsed;
  const parsedByPath = new Map(parsed.map((file) => [file.path, file]));
  return summaries.map((summary) => {
    const existing = parsedByPath.get(summary.path);
    if (existing) {
      return {
        ...existing,
        bodyOmitted: summary.bodyOmitted,
        contentAvailable: summary.contentAvailable,
        contentComplete: summary.contentComplete,
        sizeBytes: summary.sizeBytes,
        diffBytes: summary.diffBytes,
        identity: summary.identity,
        summary: summary.summary,
      };
    }
    return {
      path: summary.path,
      oldPath: summary.oldPath ?? null,
      newPath: summary.newPath ?? summary.path,
      added: summary.addedLines,
      removed: summary.removedLines,
      status: normalizeGitDiffStatus(summary.status),
      metadata: [],
      hunks: [],
      bodyOmitted: summary.bodyOmitted,
      contentAvailable: summary.contentAvailable,
      contentComplete: summary.contentComplete,
      sizeBytes: summary.sizeBytes,
      diffBytes: summary.diffBytes,
      identity: summary.identity,
      summary: summary.summary,
    };
  });
}

function normalizeGitDiffStatus(status: string): GitDiffFile["status"] {
  if (status === "added" || status === "deleted" || status === "renamed" || status === "binary" || status === "mode") {
    return status;
  }
  return "modified";
}
