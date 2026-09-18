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

export type GitDiffFileStatus = "modified" | "added" | "deleted" | "renamed" | "binary" | "mode";

export interface GitDiffFile {
  path: string;
  oldPath: string | null;
  newPath: string | null;
  added: number;
  removed: number;
  status: GitDiffFileStatus;
  metadata: GitDiffLine[];
  hunks: GitDiffLine[];
  bodyOmitted?: boolean;
  contentAvailable?: boolean;
  contentComplete?: boolean;
  sizeBytes?: number | null;
  diffBytes?: number | null;
  identity?: {
    sha256: string;
    byteLength: number;
    modifiedAt?: string | null;
  } | null;
  summary?: string;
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

/**
 * Human-readable label for an `@@ -a,b +c,d @@ context` hunk header: the
 * enclosing function/section that git appends after the second `@@`. Returns
 * an empty string when git provides no context. The raw line-range numbers are
 * git plumbing and are intentionally dropped for display.
 */
export function hunkContextLabel(text: string): string {
  const match = /^@@[^@]*@@\s?(.*)$/.exec(text);
  return match?.[1]?.trim() ?? "";
}

// Metadata lines worth surfacing to a human: file lifecycle and mode changes.
// The rest of a git file header (`diff --git`, `index <hash>..<hash>`, the
// `---`/`+++` path echoes) is plumbing already conveyed by the file header and
// its status badge, so it is filtered out of the disclosure.
const MEANINGFUL_META_PREFIXES = [
  "new file",
  "deleted file",
  "rename from",
  "rename to",
  "copy from",
  "copy to",
  "similarity index",
  "old mode",
  "new mode",
  "Binary files",
];

/** Filters a file's raw metadata down to the lines a human benefits from. */
export function meaningfulMetadata(metadata: GitDiffLine[]): GitDiffLine[] {
  return metadata.filter((line) =>
    MEANINGFUL_META_PREFIXES.some((prefix) => line.text.startsWith(prefix)),
  );
}

export function classifyDiffLine(line: string): GitDiffLineType {
  if (META_PREFIXES.some((prefix) => line.startsWith(prefix))) return "meta";
  if (line.startsWith("@@")) return "hunk";
  if (line.startsWith("+")) return "add";
  if (line.startsWith("-")) return "rem";
  return "ctx";
}

/** Extracts `-a,b +c,d` starts from an `@@ -a,b +c,d @@ …` hunk header. */
export function parseHunkRange(text: string): { oldStart: number; newStart: number } | null {
  const match = /^@@ -(\d+)(?:,\d+)? \+(\d+)(?:,\d+)? @@/.exec(text);
  return match
    ? { oldStart: Number.parseInt(match[1], 10), newStart: Number.parseInt(match[2], 10) }
    : null;
}

export type GitDiffRow =
  | { kind: "hunk"; context: string }
  | { kind: "meta"; text: string; oldNumber: null; newNumber: null; marker: " " }
  | {
      kind: "add" | "rem" | "ctx";
      text: string;
      oldNumber: number | null;
      newNumber: number | null;
      marker: "+" | "-" | " ";
    };

/**
 * Turns typed diff lines into renderable rows the way a real diff viewer
 * does: real file line numbers derived from the `@@` hunk starts, and the
 * +/-/space marker separated from the code text instead of echoed inline.
 * Line numbers stay null until the first hunk header anchors them.
 */
export function buildGitDiffRows(lines: GitDiffLine[]): GitDiffRow[] {
  let oldLine = 0;
  let newLine = 0;
  return lines.map((line) => {
    if (line.type === "hunk") {
      const range = parseHunkRange(line.text);
      if (range) {
        oldLine = range.oldStart;
        newLine = range.newStart;
      }
      return { kind: "hunk" as const, context: hunkContextLabel(line.text) };
    }
    if (line.type === "meta") {
      return { kind: "meta" as const, text: line.text, oldNumber: null, newNumber: null, marker: " " as const };
    }
    const marker = line.type === "add" ? ("+" as const) : line.type === "rem" ? ("-" as const) : (" " as const);
    const text = line.text.slice(1);
    if (line.type === "add") {
      return { kind: line.type, text, oldNumber: null, newNumber: newLine++, marker };
    }
    if (line.type === "rem") {
      return { kind: line.type, text, oldNumber: oldLine++, newNumber: null, marker };
    }
    return { kind: line.type, text, oldNumber: oldLine++, newNumber: newLine++, marker };
  });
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

function decodeGitPath(raw: string): string | null {
  const value = raw.trim();
  if (!value || value === "/dev/null") return null;
  let decoded = value;
  if (decoded.startsWith('"') && decoded.endsWith('"')) {
    decoded = decoded.slice(1, -1).replace(/\\([0-7]{3}|[\\"tnr])/g, (_match, escape: string) => {
      if (/^[0-7]{3}$/.test(escape)) return String.fromCharCode(Number.parseInt(escape, 8));
      return escape === "t" ? "\t" : escape === "n" ? "\n" : escape === "r" ? "\r" : escape;
    });
  }
  return decoded.replace(/^[ab]\//, "");
}

function diffHeaderPaths(line: string): [string | null, string | null] {
  const input = line.slice("diff --git ".length);
  const tokens = input.match(/"(?:\\.|[^"])*"|\S+/g) ?? [];
  return [decodeGitPath(tokens[0] ?? ""), decodeGitPath(tokens[1] ?? "")];
}

/** Parse a complete Git diff into stable file sections. Raw metadata remains
 * attached to its file but is separate from the normally visible hunk stream. */
export function parseGitDiffFiles(diff: string): GitDiffFile[] {
  const rawLines = parseGitDiffLines(diff);
  if (rawLines.length === 0) return [];
  const sections: GitDiffLine[][] = [];
  let current: GitDiffLine[] = [];
  for (const line of rawLines) {
    if (line.text.startsWith("diff --git ") && current.length > 0) {
      sections.push(current);
      current = [];
    }
    current.push(line);
  }
  if (current.length > 0) sections.push(current);

  return sections.map((lines, index) => {
    const metadata = lines.filter((line) => line.type === "meta");
    const hunks = lines.filter((line) => line.type !== "meta");
    const header = lines.find((line) => line.text.startsWith("diff --git "))?.text;
    let [oldPath, newPath] = header ? diffHeaderPaths(header) : [null, null];
    const oldHeader = lines.find((line) => line.text.startsWith("--- "));
    const newHeader = lines.find((line) => line.text.startsWith("+++ "));
    if (oldHeader) oldPath = decodeGitPath(oldHeader.text.slice(4));
    if (newHeader) newPath = decodeGitPath(newHeader.text.slice(4));
    const renameFrom = lines.find((line) => line.text.startsWith("rename from "));
    const renameTo = lines.find((line) => line.text.startsWith("rename to "));
    if (renameFrom) oldPath = decodeGitPath(renameFrom.text.slice("rename from ".length));
    if (renameTo) newPath = decodeGitPath(renameTo.text.slice("rename to ".length));
    const texts = lines.map((line) => line.text);
    const status: GitDiffFileStatus = texts.some((line) => line.startsWith("Binary files"))
      ? "binary"
      : renameFrom || renameTo
        ? "renamed"
        : texts.some((line) => line.startsWith("new file"))
          ? "added"
          : texts.some((line) => line.startsWith("deleted file"))
            ? "deleted"
            : texts.some((line) => line.startsWith("old mode") || line.startsWith("new mode")) && hunks.length === 0
              ? "mode"
              : "modified";
    return {
      path: newPath ?? oldPath ?? `unknown-file-${index + 1}`,
      oldPath,
      newPath,
      added: hunks.filter((line) => line.type === "add").length,
      removed: hunks.filter((line) => line.type === "rem").length,
      status,
      metadata,
      hunks,
    };
  });
}
