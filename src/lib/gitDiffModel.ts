import type { GitDiffScopeInput } from "../ipc/codeMode";
import type { DiffScope } from "./workspaceTreeModel";

/**
 * Maps the Project Root tree selection to the typed backend diff scope:
 * no selection means the full working-tree diff.
 */
export function gitDiffScopeForSelection(scope: DiffScope): GitDiffScopeInput {
  if (!scope) return { kind: "all" };
  return { kind: scope.kind, path: scope.path };
}

export type GitDiffLineType = "meta" | "hunk" | "add" | "rem" | "ctx";

export interface GitDiffLine {
  type: GitDiffLineType;
  text: string;
}

// Header/metadata prefixes must be tested before the +/- prefixes: "--- a/x"
// and "+++ b/x" are file headers, not removed/added lines.
const META_PREFIXES = [
  "diff --git",
  "index ",
  "--- ",
  "+++ ",
  "new file",
  "deleted file",
  "similarity index",
  "rename from",
  "rename to",
  "copy from",
  "copy to",
  "old mode",
  "new mode",
  "Binary files",
];

function classifyDiffLine(line: string): GitDiffLineType {
  if (META_PREFIXES.some((prefix) => line.startsWith(prefix))) return "meta";
  if (line.startsWith("@@")) return "hunk";
  if (line.startsWith("+")) return "add";
  if (line.startsWith("-")) return "rem";
  return "ctx";
}

/**
 * Splits a raw `git diff` body into typed lines for rendering. An empty or
 * whitespace-only diff yields no lines, which the UI shows as a "no git
 * changes" state instead of an empty code block.
 */
export function parseGitDiffLines(diff: string): GitDiffLine[] {
  if (!diff.trim()) return [];
  return diff
    .replace(/\r?\n$/, "")
    .split(/\r?\n/)
    .map((text) => ({ type: classifyDiffLine(text), text }));
}
