import type { PendingDiff } from "../ipc/codeMode";
import type { GitDiffLine } from "./gitDiffModel";

// Shared pure diff-row assembler used by both the Live Diff tab and the inline
// chat diff cards. Kept framework-free so the row model is unit-testable and so
// the two surfaces render identical rows from one source of truth.

export type DiffRow = {
  key: string;
  type: "ctx" | "rem" | "add";
  lineNumber: number;
  prefix: " " | "-" | "+";
  code: string;
};

function splitDiffContent(content: string) {
  const lines = content.split(/\r?\n/);
  return lines.filter((line, index) => line || index < lines.length - 1);
}

export function buildDiffRows(diff: Pick<PendingDiff, "oldContent" | "newContent" | "previewRows">): DiffRow[] {
  if (diff.previewRows?.length) {
    return diff.previewRows.map((row, index) => ({
      key: `preview-${index}`,
      type: row.type,
      lineNumber: row.n,
      prefix: row.type === "add" ? "+" : row.type === "rem" ? "-" : " ",
      code: row.code,
    }));
  }

  const oldLines = splitDiffContent(diff.oldContent);
  const newLines = splitDiffContent(diff.newContent);
  const matrix = Array.from({ length: oldLines.length + 1 }, () => Array<number>(newLines.length + 1).fill(0));

  for (let oldIndex = oldLines.length - 1; oldIndex >= 0; oldIndex -= 1) {
    for (let newIndex = newLines.length - 1; newIndex >= 0; newIndex -= 1) {
      matrix[oldIndex][newIndex] =
        oldLines[oldIndex] === newLines[newIndex]
          ? matrix[oldIndex + 1][newIndex + 1] + 1
          : Math.max(matrix[oldIndex + 1][newIndex], matrix[oldIndex][newIndex + 1]);
    }
  }

  const rows: DiffRow[] = [];
  let oldIndex = 0;
  let newIndex = 0;
  let oldLineNumber = 1;
  let newLineNumber = 1;

  while (oldIndex < oldLines.length || newIndex < newLines.length) {
    if (oldIndex < oldLines.length && newIndex < newLines.length && oldLines[oldIndex] === newLines[newIndex]) {
      rows.push({
        key: `ctx-${oldIndex}-${newIndex}`,
        type: "ctx",
        lineNumber: newLineNumber,
        prefix: " ",
        code: oldLines[oldIndex],
      });
      oldIndex += 1;
      newIndex += 1;
      oldLineNumber += 1;
      newLineNumber += 1;
    } else if (
      newIndex < newLines.length &&
      (oldIndex === oldLines.length || matrix[oldIndex][newIndex + 1] >= matrix[oldIndex + 1][newIndex])
    ) {
      rows.push({
        key: `add-${newIndex}-${rows.length}`,
        type: "add",
        lineNumber: newLineNumber,
        prefix: "+",
        code: newLines[newIndex],
      });
      newIndex += 1;
      newLineNumber += 1;
    } else if (oldIndex < oldLines.length) {
      rows.push({
        key: `rem-${oldIndex}-${rows.length}`,
        type: "rem",
        lineNumber: oldLineNumber,
        prefix: "-",
        code: oldLines[oldIndex],
      });
      oldIndex += 1;
      oldLineNumber += 1;
    }
  }

  return rows;
}

/**
 * Renders a staged edit through the same pipeline as a git diff.
 *
 * A pending edit arrives as whole old/new contents (or a precomputed preview)
 * rather than as a patch, which is why it once had a renderer of its own —
 * and that renderer drifted: one line-number column instead of two, no word
 * or syntax highlighting, its own colour table. Emitting a unified patch here
 * instead means the staged preview, the git body and the chat cards are the
 * same rows with the same treatment.
 */
export function pendingDiffLines(
  diff: Pick<PendingDiff, "oldContent" | "newContent" | "previewRows">,
): GitDiffLine[] {
  const rows = buildDiffRows(diff);
  if (rows.length === 0) return [];
  // A bounded preview can start partway down the file; anchor the synthetic
  // hunk at its first row so the numbers stay the file's own.
  const start = rows[0].lineNumber || 1;
  const oldCount = rows.filter((row) => row.type !== "add").length;
  const newCount = rows.filter((row) => row.type !== "rem").length;
  return [
    { type: "hunk", text: `@@ -${start},${oldCount} +${start},${newCount} @@` },
    ...rows.map((row) => ({ type: row.type, text: `${row.prefix}${row.code}` })),
  ];
}
