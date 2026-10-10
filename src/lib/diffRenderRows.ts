import type { DiffFileModel } from "./diffBlockModel";

/**
 * Turns the block model into the exact rows a unified diff renders.
 *
 * The invariant that matters: every row this emits addresses a line *inside*
 * the block being walked, and each block's two loops are bounded by that
 * block's own `deletions`/`additions` counts. A line therefore cannot be
 * emitted twice or skipped, no matter how the deletion and addition runs are
 * sized relative to each other — the failure mode the previous row-scanning
 * pairer had, where a replacement's additions rendered twice and its first
 * deletion vanished.
 *
 * Pairing for word-level highlighting falls out of the same structure: within
 * one replacement, the nth deletion is the line the nth addition replaced, and
 * a surplus line on either side simply has no counterpart.
 */

export type DiffRenderRow =
  | { kind: "hunk"; key: string; label: string; hiddenBefore: number | null }
  | {
      kind: "context" | "deletion" | "addition";
      key: string;
      oldNumber: number | null;
      newNumber: number | null;
      text: string;
      /** Index into the side's line array — the highlighter's row address. */
      lineIndex: number;
      /** The line this one replaced (or was replaced by), for word diffing. */
      pairText: string | null;
      /** Git reported no trailing newline after this line. */
      noEof: boolean;
    };

/** One side's cell in a side-by-side row. */
export interface DiffSideCell {
  kind: "context" | "deletion" | "addition";
  number: number;
  text: string;
  lineIndex: number;
  pairText: string | null;
  noEof: boolean;
}

export type DiffSplitRow =
  | { kind: "hunk"; key: string; label: string; hiddenBefore: number | null }
  | { kind: "pair"; key: string; left: DiffSideCell | null; right: DiffSideCell | null };

/**
 * Rows for a split (side-by-side) render, from the same block model as the
 * unified one.
 *
 * Alignment is the block's own arithmetic rather than a second pass over the
 * rendered output: a replacement of D deletions by A additions occupies
 * `max(D, A)` rows, the nth deletion sits across from the nth addition, and
 * whichever side runs out leaves an empty cell. A second parser for the split
 * layout would be a second place for the two sides to drift apart.
 */
export function splitDiffRows(
  model: DiffFileModel,
  { hunkSeparators = true }: UnifiedRowOptions = {},
): DiffSplitRow[] {
  const rows: DiffSplitRow[] = [];
  let previousOldEnd: number | null = null;

  model.hunks.forEach((hunk, hunkIndex) => {
    if (hunkSeparators) {
      const hiddenBefore =
        previousOldEnd === null
          ? hunk.oldStart > 1
            ? hunk.oldStart - 1
            : null
          : Math.max(hunk.oldStart - previousOldEnd, 0);
      if (hunkIndex > 0 || hiddenBefore !== null || hunk.label) {
        rows.push({
          kind: "hunk",
          key: `hunk-${hunkIndex}`,
          label: hunk.label,
          hiddenBefore: hiddenBefore && hiddenBefore > 0 ? hiddenBefore : null,
        });
      }
    }

    let oldNumber = hunk.oldStart;
    let newNumber = hunk.newStart;

    for (const block of hunk.blocks) {
      if (block.kind === "context") {
        for (let offset = 0; offset < block.lines; offset++) {
          const oldIndex = block.oldIndex + offset;
          const newIndex = block.newIndex + offset;
          const text = model.newLines[newIndex] ?? "";
          rows.push({
            kind: "pair",
            key: `c${hunkIndex}-${newIndex}`,
            left: {
              kind: "context",
              number: oldNumber + offset,
              text,
              lineIndex: oldIndex,
              pairText: null,
              noEof: model.noEofOldIndex === oldIndex,
            },
            right: {
              kind: "context",
              number: newNumber + offset,
              text,
              lineIndex: newIndex,
              pairText: null,
              noEof: model.noEofNewIndex === newIndex,
            },
          });
        }
        oldNumber += block.lines;
        newNumber += block.lines;
        continue;
      }

      const height = Math.max(block.deletions, block.additions);
      for (let offset = 0; offset < height; offset++) {
        const oldIndex = block.oldIndex + offset;
        const newIndex = block.newIndex + offset;
        const hasLeft = offset < block.deletions;
        const hasRight = offset < block.additions;
        rows.push({
          kind: "pair",
          key: `x${hunkIndex}-${block.oldIndex}-${offset}`,
          left: hasLeft
            ? {
                kind: "deletion",
                number: oldNumber + offset,
                text: model.oldLines[oldIndex] ?? "",
                lineIndex: oldIndex,
                pairText: hasRight ? (model.newLines[newIndex] ?? null) : null,
                noEof: model.noEofOldIndex === oldIndex,
              }
            : null,
          right: hasRight
            ? {
                kind: "addition",
                number: newNumber + offset,
                text: model.newLines[newIndex] ?? "",
                lineIndex: newIndex,
                pairText: hasLeft ? (model.oldLines[oldIndex] ?? null) : null,
                noEof: model.noEofNewIndex === newIndex,
              }
            : null,
        });
      }
      oldNumber += block.deletions;
      newNumber += block.additions;
    }

    previousOldEnd = oldNumber;
  });

  return rows;
}

export interface UnifiedRowOptions {
  /** Emit a separator row before each hunk. The first hunk's is suppressed
   *  when the diff starts at the top of the file and nothing is hidden. */
  hunkSeparators?: boolean;
}

/** Rows for a unified (stacked) render, in display order. */
export function unifiedDiffRows(
  model: DiffFileModel,
  { hunkSeparators = true }: UnifiedRowOptions = {},
): DiffRenderRow[] {
  const rows: DiffRenderRow[] = [];
  let previousOldEnd: number | null = null;

  model.hunks.forEach((hunk, hunkIndex) => {
    if (hunkSeparators) {
      // How much of the file the hunk skipped over. Known only between hunks;
      // before the first one the file's own start is the only anchor.
      const hiddenBefore =
        previousOldEnd === null
          ? hunk.oldStart > 1
            ? hunk.oldStart - 1
            : null
          : Math.max(hunk.oldStart - previousOldEnd, 0);
      if (hunkIndex > 0 || hiddenBefore !== null || hunk.label) {
        rows.push({
          kind: "hunk",
          key: `hunk-${hunkIndex}`,
          label: hunk.label,
          hiddenBefore: hiddenBefore && hiddenBefore > 0 ? hiddenBefore : null,
        });
      }
    }

    let oldNumber = hunk.oldStart;
    let newNumber = hunk.newStart;

    for (const block of hunk.blocks) {
      if (block.kind === "context") {
        for (let offset = 0; offset < block.lines; offset++) {
          const lineIndex = block.newIndex + offset;
          rows.push({
            kind: "context",
            key: `c${hunkIndex}-${lineIndex}`,
            oldNumber: oldNumber + offset,
            newNumber: newNumber + offset,
            text: model.newLines[lineIndex] ?? "",
            lineIndex,
            pairText: null,
            noEof: model.noEofNewIndex === lineIndex,
          });
        }
        oldNumber += block.lines;
        newNumber += block.lines;
        continue;
      }

      // Deletions first, then additions: the unified reading order. Each loop
      // is bounded by its own side's count, so neither can run into the other.
      for (let offset = 0; offset < block.deletions; offset++) {
        const lineIndex = block.oldIndex + offset;
        rows.push({
          kind: "deletion",
          key: `d${hunkIndex}-${lineIndex}`,
          oldNumber: oldNumber + offset,
          newNumber: null,
          text: model.oldLines[lineIndex] ?? "",
          lineIndex,
          pairText: offset < block.additions ? (model.newLines[block.newIndex + offset] ?? null) : null,
          noEof: model.noEofOldIndex === lineIndex,
        });
      }
      for (let offset = 0; offset < block.additions; offset++) {
        const lineIndex = block.newIndex + offset;
        rows.push({
          kind: "addition",
          key: `a${hunkIndex}-${lineIndex}`,
          oldNumber: null,
          newNumber: newNumber + offset,
          text: model.newLines[lineIndex] ?? "",
          lineIndex,
          pairText: offset < block.deletions ? (model.oldLines[block.oldIndex + offset] ?? null) : null,
          noEof: model.noEofNewIndex === lineIndex,
        });
      }
      oldNumber += block.deletions;
      newNumber += block.additions;
    }

    previousOldEnd = oldNumber;
  });

  return rows;
}
