import type { PendingDiff } from "../ipc/codeMode";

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
