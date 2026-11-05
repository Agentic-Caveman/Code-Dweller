import { parseHunkRange, hunkContextLabel, type GitDiffLine } from "./gitDiffModel";

/**
 * Block model for a single file's diff.
 *
 * A unified patch is a flat stream of `+`/`-`/` ` lines, but a diff is not
 * flat: it is a sequence of *blocks*, and every block is either unchanged
 * context or one replacement (a run of deletions paired with a run of
 * additions). Rendering decisions — which deleted line sits across from which
 * added line, how many rows a hunk occupies, where a word-level highlight
 * applies — are all properties of the block, not of a line.
 *
 * Deriving that structure at render time from a flat row list is where the
 * previous renderer went wrong: its scanner walked past the end of a deletion
 * run into the following additions, so additions rendered twice and the run's
 * first deletion was dropped entirely. Parsing the blocks once, here, makes
 * that class of bug unrepresentable: a change block knows its own counts, and
 * nothing downstream has to guess where it ends.
 *
 * The shape: two flat arrays holding each side's line text, with blocks
 * carrying *indexes into* those arrays plus counts. Line text is stored once
 * and rows address it, which is what lets row counts be computed without
 * materializing rows.
 */

export type DiffBlock =
  | {
      kind: "context";
      /** Number of unchanged lines. Present identically on both sides. */
      lines: number;
      /** Index into {@link DiffFileModel.oldLines} where this block starts. */
      oldIndex: number;
      /** Index into {@link DiffFileModel.newLines} where this block starts. */
      newIndex: number;
    }
  | {
      kind: "change";
      /** Count of `-` lines in this replacement. May be 0 for a pure insert. */
      deletions: number;
      /** Count of `+` lines in this replacement. May be 0 for a pure delete. */
      additions: number;
      /** Index into {@link DiffFileModel.oldLines} of the first deletion. */
      oldIndex: number;
      /** Index into {@link DiffFileModel.newLines} of the first addition. */
      newIndex: number;
    };

export interface DiffHunk {
  /** First old-file line number this hunk covers, from the `@@` header. */
  oldStart: number;
  /** First new-file line number this hunk covers, from the `@@` header. */
  newStart: number;
  /** The enclosing function/section git names after the second `@@`. */
  label: string;
  blocks: DiffBlock[];
}

export interface DiffFileModel {
  hunks: DiffHunk[];
  /** Every context and deleted line, in file order: the old side's text. */
  oldLines: string[];
  /** Every context and added line, in file order: the new side's text. */
  newLines: string[];
  /** Raw `diff --git`/`index`/mode header lines, kept out of the body. */
  metadata: string[];
  /**
   * Index in `oldLines`/`newLines` of a final line that git reported as having
   * no trailing newline, or null. Git states this with a `\ No newline at end
   * of file` line, which is a note *about* the preceding line rather than a
   * line of the file — rendering it as content (as the previous parser did,
   * since it matches no `+`/`-`/`@@` prefix) both shows plumbing as code and
   * shifts every following line number by one.
   */
  noEofOldIndex: number | null;
  noEofNewIndex: number | null;
  /** Body rows a unified render produces, excluding hunk separators. */
  unifiedRowCount: number;
  /** Body rows a split render would produce, excluding hunk separators. */
  splitRowCount: number;
}

const NO_NEWLINE_PREFIX = "\\ No newline at end of file";

/**
 * Parses one file's diff lines into the block model. Accepts the mixed line
 * stream every call site already holds, including leading metadata lines and
 * bodies with no `@@` header at all (a bare preview), which anchor at line 1.
 */
export function buildDiffFileModel(lines: GitDiffLine[]): DiffFileModel {
  const hunks: DiffHunk[] = [];
  const oldLines: string[] = [];
  const newLines: string[] = [];
  const metadata: string[] = [];
  let noEofOldIndex: number | null = null;
  let noEofNewIndex: number | null = null;
  let lastSide: "ctx" | "add" | "rem" | null = null;

  const currentHunk = (): DiffHunk => {
    const open = hunks[hunks.length - 1];
    if (open) return open;
    // A body with no `@@` header still renders; anchor it at the file start.
    const synthetic: DiffHunk = { oldStart: 1, newStart: 1, label: "", blocks: [] };
    hunks.push(synthetic);
    return synthetic;
  };

  for (const line of lines) {
    if (line.text.startsWith(NO_NEWLINE_PREFIX)) {
      // Attaches to whichever side produced the line above it. A context line
      // is present on both sides, so it marks both.
      if (lastSide === "rem" || lastSide === "ctx") noEofOldIndex = oldLines.length - 1;
      if (lastSide === "add" || lastSide === "ctx") noEofNewIndex = newLines.length - 1;
      continue;
    }
    if (line.type === "meta") {
      metadata.push(line.text);
      continue;
    }
    if (line.type === "hunk") {
      const range = parseHunkRange(line.text);
      hunks.push({
        oldStart: range?.oldStart ?? 1,
        newStart: range?.newStart ?? 1,
        label: hunkContextLabel(line.text),
        blocks: [],
      });
      lastSide = null;
      continue;
    }

    const hunk = currentHunk();
    const blocks = hunk.blocks;
    const open = blocks[blocks.length - 1];
    const text = line.text.slice(1);

    if (line.type === "ctx") {
      oldLines.push(text);
      newLines.push(text);
      if (open?.kind === "context") open.lines += 1;
      else blocks.push({ kind: "context", lines: 1, oldIndex: oldLines.length - 1, newIndex: newLines.length - 1 });
      lastSide = "ctx";
      continue;
    }

    if (line.type === "rem") {
      oldLines.push(text);
      // Deletions extend the open replacement only while it has no additions
      // yet; git never interleaves, and a `-` after a `+` starts a new block.
      if (open?.kind === "change" && open.additions === 0) open.deletions += 1;
      else
        blocks.push({
          kind: "change",
          deletions: 1,
          additions: 0,
          oldIndex: oldLines.length - 1,
          newIndex: newLines.length,
        });
      lastSide = "rem";
      continue;
    }

    newLines.push(text);
    if (open?.kind === "change") open.additions += 1;
    else
      blocks.push({
        kind: "change",
        deletions: 0,
        additions: 1,
        oldIndex: oldLines.length,
        newIndex: newLines.length - 1,
      });
    lastSide = "add";
  }

  let unifiedRowCount = 0;
  let splitRowCount = 0;
  for (const hunk of hunks) {
    for (const block of hunk.blocks) {
      if (block.kind === "context") {
        unifiedRowCount += block.lines;
        splitRowCount += block.lines;
      } else {
        unifiedRowCount += block.deletions + block.additions;
        splitRowCount += Math.max(block.deletions, block.additions);
      }
    }
  }

  return {
    hunks,
    oldLines,
    newLines,
    metadata,
    noEofOldIndex,
    noEofNewIndex,
    unifiedRowCount,
    splitRowCount,
  };
}
