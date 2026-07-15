import type { PendingDiff, WorkspaceGitDiff } from "../ipc/codeMode";
import { parseGitDiffFiles, parseGitDiffLines, type GitDiffFile, type GitDiffLine } from "./gitDiffModel";
import { diffScopeLabel, diffsInScope, type DiffScope } from "./workspaceTreeModel";

export type LiveDiffRenderState =
  | { kind: "pending"; scopedDiffs: PendingDiff[]; scopeLabel: string }
  | { kind: "git"; files: GitDiffFile[]; lines: GitDiffLine[]; rawDiff: string; scopeLabel: string; refreshing: boolean }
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
  if (lines.length > 0) {
    return {
      kind: "git",
      files: parseGitDiffFiles(rawDiff),
      lines,
      rawDiff,
      scopeLabel,
      refreshing: gitDiffLoading,
    };
  }
  if (gitDiffLoading) {
    return { kind: "loading", message: `Loading git changes for ${scopeLabel}.` };
  }
  if (gitDiffError) {
    return { kind: "error", message: gitDiffError };
  }
  return { kind: "empty", message: `No pending or git changes in ${scopeLabel}.` };
}
