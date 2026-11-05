import { Fragment, useEffect, useMemo, useRef, useState } from "react";
import { buildDiffFileModel, type DiffFileModel } from "../../lib/diffBlockModel";
import {
  splitDiffRows,
  unifiedDiffRows,
  type DiffRenderRow,
  type DiffSideCell,
} from "../../lib/diffRenderRows";
import type { GitDiffLine } from "../../lib/gitDiffModel";
import {
  languageFromPath,
  requestDocumentHighlight,
  type HighlightToken,
} from "../../lib/shikiHighlighter";

/**
 * The one diff body every surface renders.
 *
 * Three things here are structural rather than cosmetic:
 *
 * 1. Rows come from the parsed block model (`buildDiffFileModel` →
 *    `unifiedDiffRows`), so a replacement's deleted and added lines are paired
 *    by the parser instead of being guessed by a scanner walking the rendered
 *    row list.
 * 2. The whole body is *one* CSS grid rather than a grid per row. Line-number
 *    columns then size to the widest number in the file instead of a fixed
 *    44px that clipped five-digit files, and a row's tint spans the full
 *    scroll width instead of stopping where that particular line's text ends.
 * 3. Each side is syntax-highlighted as a document, not line by line, so a
 *    template literal or block comment keeps one colour across the lines it
 *    spans.
 */

// A token-ish split that keeps whitespace so rejoining is lossless. Operators
// and punctuation split separately so word-diffing marks the real unit of
// change rather than a whole sentence.
const TOKEN_RE = /(\s+|[A-Za-z0-9_$]+|.)/g;

const MAX_WORD_DIFF_TOKENS = 160;

type WordSegment = { text: string; changed: boolean };

/** Marks the parts of `oldText` that are not in `newText` (and vice versa). */
export function wordDiff(oldText: string, newText: string): { old: WordSegment[]; new: WordSegment[] } {
  const a = oldText.match(TOKEN_RE) ?? [];
  const b = newText.match(TOKEN_RE) ?? [];
  if (a.length > MAX_WORD_DIFF_TOKENS || b.length > MAX_WORD_DIFF_TOKENS) {
    return { old: [{ text: oldText, changed: false }], new: [{ text: newText, changed: false }] };
  }
  // Classic LCS table over tokens; tokens equal only when byte-identical.
  const m = a.length;
  const n = b.length;
  const lcs: number[][] = Array.from({ length: m + 1 }, () => new Array<number>(n + 1).fill(0));
  for (let i = m - 1; i >= 0; i--) {
    for (let j = n - 1; j >= 0; j--) {
      lcs[i][j] = a[i] === b[j] ? lcs[i + 1][j + 1] + 1 : Math.max(lcs[i + 1][j], lcs[i][j + 1]);
    }
  }
  const oldSegs: WordSegment[] = [];
  const newSegs: WordSegment[] = [];
  const push = (list: WordSegment[], text: string, changed: boolean) => {
    const last = list[list.length - 1];
    if (last && last.changed === changed) last.text += text;
    else list.push({ text, changed });
  };
  let i = 0;
  let j = 0;
  while (i < m && j < n) {
    if (a[i] === b[j]) {
      push(oldSegs, a[i], false);
      push(newSegs, b[j], false);
      i++;
      j++;
    } else if (lcs[i + 1][j] >= lcs[i][j + 1]) {
      push(oldSegs, a[i], true);
      i++;
    } else {
      push(newSegs, b[j], true);
      j++;
    }
  }
  while (i < m) push(oldSegs, a[i++], true);
  while (j < n) push(newSegs, b[j++], true);
  return { old: oldSegs, new: newSegs };
}

/** Character ranges of `text` that the word diff marked as changed. */
function changedRanges(segments: WordSegment[]): Array<[number, number]> {
  const ranges: Array<[number, number]> = [];
  let offset = 0;
  for (const segment of segments) {
    if (segment.changed && segment.text.length > 0) ranges.push([offset, offset + segment.text.length]);
    offset += segment.text.length;
  }
  return ranges;
}

/**
 * Paints one line: syntax colour from the highlighter, with the word-level
 * emphasis laid over it. Tokens are split at range boundaries so a changed
 * identifier keeps its syntax colour while gaining the emphasis background —
 * rather than the emphasis replacing the colour, as a naive overlay would.
 */
function paintLine(
  text: string,
  tokens: HighlightToken[] | null,
  ranges: Array<[number, number]>,
): Array<{ text: string; color: string; changed: boolean }> {
  // Tokens address this line by character offset, so they must reconstruct it
  // exactly. If a grammar ever disagrees, fall back to one uncoloured run
  // rather than painting the line at the wrong offsets.
  const usable =
    tokens && tokens.length > 0 && tokens.reduce((total, token) => total + token.text.length, 0) === text.length
      ? tokens
      : [{ text, color: "" }];
  const pieces: Array<{ text: string; color: string; changed: boolean }> = [];
  let offset = 0;
  for (const token of usable) {
    const end = offset + token.text.length;
    let cursor = offset;
    while (cursor < end) {
      const inside = ranges.find(([start, stop]) => cursor >= start && cursor < stop);
      const nextStart = ranges.find(([start]) => start > cursor)?.[0] ?? end;
      const next = Math.min(inside ? inside[1] : nextStart, end);
      pieces.push({
        text: text.slice(cursor, next > cursor ? next : end),
        color: token.color,
        changed: inside !== undefined,
      });
      cursor = next > cursor ? next : end;
    }
    offset = end;
  }
  return pieces;
}

function LineText({
  text,
  tokens,
  ranges,
  emphasis,
}: {
  text: string;
  tokens: HighlightToken[] | null;
  ranges: Array<[number, number]>;
  emphasis: string;
}) {
  const pieces = paintLine(text, tokens, ranges);
  return (
    <>
      {pieces.map((piece, index) => (
        <span
          key={index}
          className={piece.changed ? emphasis : undefined}
          style={piece.color ? { color: piece.color } : undefined}
        >
          {piece.text}
        </span>
      ))}
    </>
  );
}

const NUMBER_CELL = "select-none px-2 text-right tabular-nums text-[var(--text-muted)]";

export interface DiffCommentAnchor {
  side: "old" | "new";
  line: number;
}

export interface DiffRowComment extends DiffCommentAnchor {
  id: string;
  body: string;
}

/** The key a comment hangs on, so a row can find its own thread in O(1). */
function anchorKey(side: "old" | "new", line: number): string {
  return `${side}:${line}`;
}

/**
 * The gutter's "add a note here" affordance.
 *
 * It lives inside the line-number cell and appears on hover, so the gutter
 * stays a gutter until the reader reaches for it.
 */
function CommentAffordance({ onClick }: { onClick: () => void }) {
  return (
    <button
      type="button"
      data-diff-comment-add="true"
      title="Comment on this line"
      aria-label="Comment on this line"
      onClick={onClick}
      className="absolute right-0.5 top-1/2 hidden h-4 w-4 -translate-y-1/2 items-center justify-center rounded-[3px] bg-[var(--mode-accent)] text-[11px] font-semibold leading-none text-[var(--bg-base)] opacity-0 transition group-hover/line:flex group-hover/line:opacity-100 focus-visible:flex focus-visible:opacity-100"
    >
      +
    </button>
  );
}

function rowTint(kind: DiffRenderRow["kind"]): string {
  if (kind === "addition") return "bg-[rgba(61,186,110,0.10)]";
  if (kind === "deletion") return "bg-[rgba(217,85,85,0.10)]";
  return "";
}

/** Highlights one side of the diff as a whole document. */
function useSideTokens(lines: string[], language: string | null): HighlightToken[][] | null {
  const code = useMemo(() => lines.join("\n"), [lines]);
  const [tokens, setTokens] = useState<HighlightToken[][] | null>(null);
  useEffect(() => {
    if (!language || code.length === 0) {
      setTokens(null);
      return;
    }
    let cancelled = false;
    // Returns tokens straight away on a cache hit, otherwise calls back once
    // the grammar has loaded. Either way the body paints as plain text first.
    const ready = requestDocumentHighlight(code, language, (result) => {
      if (!cancelled) setTokens(result);
    });
    setTokens(ready);
    return () => {
      cancelled = true;
    };
  }, [code, language]);
  return tokens;
}

export type DiffLayout = "unified" | "split";

/** Below this the two columns are too narrow to read, so split falls back. */
const MIN_SPLIT_WIDTH = 680;

/** A row where one side has no line: a gap, not content. */
const EMPTY_SIDE_TINT = "bg-[rgba(231,229,224,0.03)]";

const EMPHASIS_ADDITION = "rounded-[3px] bg-[rgba(61,186,110,0.26)]";
const EMPHASIS_DELETION = "rounded-[3px] bg-[rgba(217,85,85,0.28)]";

function HunkSeparator({
  label,
  hiddenBefore,
  span,
}: {
  label: string;
  hiddenBefore: number | null;
  span: string;
}) {
  return (
    <div
      data-git-diff-line-type="hunk"
      className={`${span} flex items-center gap-2 border-y border-[var(--glass-border)] bg-[rgba(231,229,224,0.035)] px-3 py-1 text-[length:var(--text-micro)] uppercase tracking-[0.6px] text-[var(--text-muted)]`}
    >
      <span className="select-none opacity-55">⋯</span>
      {hiddenBefore !== null && (
        <span className="select-none tabular-nums">
          {hiddenBefore} unchanged {hiddenBefore === 1 ? "line" : "lines"}
        </span>
      )}
      {label && (
        <span className="min-w-0 truncate normal-case italic opacity-75" title={label}>
          {label}
        </span>
      )}
    </div>
  );
}

/**
 * The notes on one line, plus the box for writing another.
 *
 * Spans the full grid so a note reads as prose under the code it is about,
 * rather than being squeezed into a code column.
 */
function CommentLane({
  anchor,
  comments,
  composing,
  onSubmit,
  onCancel,
  onRemove,
}: {
  anchor: DiffCommentAnchor;
  comments: DiffRowComment[];
  composing: boolean;
  onSubmit: (body: string) => void;
  onCancel: () => void;
  onRemove?: (id: string) => void;
}) {
  const [draft, setDraft] = useState("");
  return (
    <div
      data-diff-comment-lane="true"
      className="col-span-4 border-y border-[var(--glass-border)] border-l-2 border-l-[var(--mode-accent)] bg-[rgba(var(--mode-accent-rgb),0.07)] px-3 py-2"
    >
      <div className="mb-1 text-[length:var(--text-micro)] uppercase tracking-[0.5px] text-[var(--text-muted)]">
        {anchor.side === "old" ? "Removed line" : "Line"} {anchor.line}
      </div>
      {comments.map((comment) => (
        <div
          key={comment.id}
          data-diff-comment={comment.id}
          className="mb-1.5 flex items-start gap-2 text-[length:var(--text-meta)] last:mb-0"
        >
          <span className="min-w-0 flex-1 whitespace-pre-wrap font-sans text-[var(--text-primary)]">
            {comment.body}
          </span>
          {onRemove && (
            <button
              type="button"
              data-diff-comment-remove={comment.id}
              title="Remove this note"
              onClick={() => onRemove(comment.id)}
              className="shrink-0 rounded-control px-1 text-[length:var(--text-micro)] uppercase text-[var(--text-muted)] transition hover:text-[var(--status-red)]"
            >
              Remove
            </button>
          )}
        </div>
      ))}
      {composing && (
        <div className="mt-1.5 font-sans">
          <textarea
            data-diff-comment-input="true"
            autoFocus
            rows={2}
            value={draft}
            placeholder="Request a change on this line"
            onChange={(event) => setDraft(event.target.value)}
            onKeyDown={(event) => {
              if (event.key === "Escape") onCancel();
              if (event.key === "Enter" && (event.metaKey || event.ctrlKey) && draft.trim()) {
                onSubmit(draft.trim());
                setDraft("");
              }
            }}
            className="w-full resize-y rounded-control border border-[var(--glass-border)] bg-[rgba(16,16,18,0.72)] px-2 py-1.5 text-[length:var(--text-meta)] text-[var(--text-primary)] outline-none focus:border-[var(--glass-border-hi)]"
          />
          <div className="mt-1.5 flex items-center gap-2">
            <button
              type="button"
              data-diff-comment-submit="true"
              disabled={!draft.trim()}
              onClick={() => {
                onSubmit(draft.trim());
                setDraft("");
              }}
              className="rounded-control border border-[rgba(var(--mode-accent-rgb),0.4)] bg-[rgba(var(--mode-accent-rgb),0.14)] px-2 py-0.5 text-[length:var(--text-meta)] text-[var(--mode-accent)] transition hover:border-[var(--glass-border-hi)] disabled:opacity-40"
            >
              Comment
            </button>
            <button
              type="button"
              data-diff-comment-cancel="true"
              onClick={onCancel}
              className="rounded-control px-1.5 py-0.5 text-[length:var(--text-meta)] text-[var(--text-muted)] transition hover:text-[var(--text-primary)]"
            >
              Cancel
            </button>
            <span className="text-[length:var(--text-micro)] text-[var(--text-muted)]">⌘/Ctrl+Enter</span>
          </div>
        </div>
      )}
    </div>
  );
}

function NoEofNote() {
  return (
    <span className="ml-2 select-none text-[length:var(--text-micro)] italic text-[var(--text-muted)]">
      no newline at end of file
    </span>
  );
}

export function DiffRowsView({
  lines,
  dataTag,
  path,
  layout = "unified",
  wrap = false,
  comments,
  onAddComment,
  onRemoveComment,
}: {
  lines: GitDiffLine[];
  dataTag?: string;
  /** Used to pick the syntax grammar; plain text when absent or unknown. */
  path?: string | null;
  layout?: DiffLayout;
  /** Long lines wrap instead of scrolling horizontally. */
  wrap?: boolean;
  /** Notes already attached to this file's lines. */
  comments?: DiffRowComment[];
  /**
   * Enables the gutter's `+`. Unified only: a note is a full-width block under
   * its line, and in split that block would have to straddle two independently
   * scrolling columns.
   */
  onAddComment?: (anchor: DiffCommentAnchor, body: string) => void;
  onRemoveComment?: (id: string) => void;
}) {
  const model: DiffFileModel = useMemo(() => buildDiffFileModel(lines), [lines]);
  const language = useMemo(() => languageFromPath(path), [path]);
  const oldTokens = useSideTokens(model.oldLines, language);
  const newTokens = useSideTokens(model.newLines, language);

  // Two columns of code need room. Rather than let split collapse into
  // unreadable slivers on a narrow panel, measure and fall back to unified.
  const rootRef = useRef<HTMLDivElement | null>(null);
  const [tooNarrowForSplit, setTooNarrowForSplit] = useState(false);
  useEffect(() => {
    const element = rootRef.current;
    if (!element || layout !== "split" || typeof ResizeObserver === "undefined") {
      setTooNarrowForSplit(false);
      return;
    }
    const observer = new ResizeObserver((entries) => {
      const width = entries[0]?.contentRect.width ?? 0;
      setTooNarrowForSplit(width > 0 && width < MIN_SPLIT_WIDTH);
    });
    observer.observe(element);
    return () => observer.disconnect();
  }, [layout]);

  const effectiveLayout: DiffLayout = layout === "split" && !tooNarrowForSplit ? "split" : "unified";
  const [composerAt, setComposerAt] = useState<DiffCommentAnchor | null>(null);
  const commentsByAnchor = useMemo(() => {
    const map = new Map<string, DiffRowComment[]>();
    for (const comment of comments ?? []) {
      const key = anchorKey(comment.side, comment.line);
      map.set(key, [...(map.get(key) ?? []), comment]);
    }
    return map;
  }, [comments]);
  const commentsEnabled = Boolean(onAddComment) && effectiveLayout === "unified";
  const unified = useMemo(
    () => (effectiveLayout === "unified" ? unifiedDiffRows(model) : []),
    [effectiveLayout, model],
  );
  const split = useMemo(
    () => (effectiveLayout === "split" ? splitDiffRows(model) : []),
    [effectiveLayout, model],
  );

  const codeCell = wrap
    ? "whitespace-pre-wrap break-words min-w-0"
    : "whitespace-pre";
  // Wrapping lays the grid out inside the panel width; otherwise the grid is
  // as wide as its widest line and the container scrolls.
  const gridWidth = wrap ? "w-full" : "w-max min-w-full";
  // The code column's *minimum* decides whether text can wrap at all. At
  // `max-content` the column can never be narrower than the longest line, so
  // the grid stays wider than the panel and `overflow-x-hidden` simply clips
  // it — wrapping appeared to do nothing but cut lines off. `minmax(0,1fr)`
  // lets the column shrink, which is what gives the text somewhere to wrap.
  const unifiedColumns = wrap
    ? "grid-cols-[max-content_max-content_max-content_minmax(0,1fr)]"
    : "grid-cols-[max-content_max-content_max-content_minmax(max-content,1fr)]";

  function sideCell(cell: DiffSideCell | null, side: "left" | "right", tint: string) {
    if (!cell) {
      // A gap still occupies a row. An empty span has no line box, so the two
      // independently scrolling panes would drift apart by one line for every
      // unpaired addition or deletion.
      return (
        <>
          <span className={`${NUMBER_CELL} ${tint}`}>{" "}</span>
          <span className={`${codeCell} pr-4 ${tint}`}>{" "}</span>
        </>
      );
    }
    const tokens = cell.kind === "deletion" ? oldTokens : newTokens;
    const ranges =
      cell.pairText === null
        ? []
        : changedRanges(
            cell.kind === "deletion"
              ? wordDiff(cell.text, cell.pairText).old
              : wordDiff(cell.pairText, cell.text).new,
          );
    const bar =
      side === "left"
        ? cell.kind === "deletion"
          ? "border-l-2 border-l-[var(--status-red)]"
          : "border-l-2 border-l-transparent"
        : cell.kind === "addition"
          ? "border-l-2 border-l-[var(--status-green)]"
          : "border-l-2 border-l-transparent";
    return (
      <>
        <span data-git-diff-line-type={cell.kind} className={`${NUMBER_CELL} ${bar} ${tint}`}>
          {cell.number}
        </span>
        <span
          data-git-diff-line-type={cell.kind}
          className={`${codeCell} pr-4 text-[var(--text-primary)] ${tint}`}
        >
          <LineText
            text={cell.text}
            tokens={tokens?.[cell.lineIndex] ?? null}
            ranges={ranges}
            emphasis={cell.kind === "addition" ? EMPHASIS_ADDITION : EMPHASIS_DELETION}
          />
          {cell.noEof && <NoEofNote />}
        </span>
      </>
    );
  }

  return (
    <div
      ref={rootRef}
      data-git-diff-file-content={dataTag ? "true" : undefined}
      data-git-diff-view={dataTag}
      data-git-diff-layout={effectiveLayout}
      data-git-diff-wrap={wrap ? "true" : "false"}
      className={`min-w-full py-1 font-mono text-[length:var(--text-ui)] leading-[1.6] [tab-size:2] ${
        wrap ? "overflow-x-hidden" : "overflow-x-auto"
      }`}
    >
      {effectiveLayout === "split" && wrap ? (
        // Wrapping makes a row's height depend on its content, so the two
        // sides must share real grid rows to stay level with each other.
        <div className="grid w-full grid-cols-[max-content_minmax(0,1fr)_max-content_minmax(0,1fr)]">
          {split.map((row) =>
            row.kind === "hunk" ? (
              <HunkSeparator key={row.key} label={row.label} hiddenBefore={row.hiddenBefore} span="col-span-4" />
            ) : (
              <Fragment key={row.key}>
                {sideCell(row.left, "left", row.left ? rowTint(row.left.kind) : EMPTY_SIDE_TINT)}
                {sideCell(row.right, "right", row.right ? rowTint(row.right.kind) : EMPTY_SIDE_TINT)}
              </Fragment>
            ),
          )}
        </div>
      ) : effectiveLayout === "split" ? (
        // Without wrapping each side is as wide as its own longest line, so a
        // single shared grid pushes the new side off the right edge: the
        // reader has to scroll past the whole old file to reach it. Each side
        // gets its own scroller instead, and every row is exactly one line
        // tall, which is what keeps the two columns aligned.
        <div className="grid w-full grid-cols-2">
          {(["left", "right"] as const).map((side) => (
            <div
              key={side}
              data-git-diff-side={side}
              className={`overflow-x-auto ${side === "left" ? "border-r border-[var(--glass-border)]" : ""}`}
            >
              <div className="grid w-max min-w-full grid-cols-[max-content_minmax(max-content,1fr)]">
                {split.map((row) =>
                  row.kind === "hunk" ? (
                    <HunkSeparator
                      key={row.key}
                      label={side === "left" ? row.label : ""}
                      hiddenBefore={side === "left" ? row.hiddenBefore : null}
                      span="col-span-2"
                    />
                  ) : (
                    <Fragment key={row.key}>
                      {(() => {
                        const cell = side === "left" ? row.left : row.right;
                        return sideCell(cell, side, cell ? rowTint(cell.kind) : EMPTY_SIDE_TINT);
                      })()}
                    </Fragment>
                  ),
                )}
              </div>
            </div>
          ))}
        </div>
      ) : (
        <div
          className={`grid ${gridWidth} ${unifiedColumns}`}
        >
          {unified.map((row) => {
            if (row.kind === "hunk") {
              return (
                <HunkSeparator
                  key={row.key}
                  label={row.label}
                  hiddenBefore={row.hiddenBefore}
                  span="col-span-4"
                />
              );
            }

            const tint = rowTint(row.kind);
            const tokens = row.kind === "deletion" ? oldTokens : newTokens;
            const ranges =
              row.pairText === null
                ? []
                : changedRanges(
                    row.kind === "deletion"
                      ? wordDiff(row.text, row.pairText).old
                      : wordDiff(row.pairText, row.text).new,
                  );
            const bar =
              row.kind === "addition"
                ? "border-l-2 border-l-[var(--status-green)]"
                : row.kind === "deletion"
                  ? "border-l-2 border-l-[var(--status-red)]"
                  : "border-l-2 border-l-transparent";

            // A deletion is a line of the old file, everything else a line of
            // the new one, so a note hangs on the number the row actually has.
            const anchor: DiffCommentAnchor | null =
              row.kind === "deletion"
                ? row.oldNumber !== null
                  ? { side: "old", line: row.oldNumber }
                  : null
                : row.newNumber !== null
                  ? { side: "new", line: row.newNumber }
                  : null;
            const rowComments = anchor ? (commentsByAnchor.get(anchorKey(anchor.side, anchor.line)) ?? []) : [];
            const composing =
              anchor !== null &&
              composerAt !== null &&
              composerAt.side === anchor.side &&
              composerAt.line === anchor.line;
            const affordance = commentsEnabled && anchor ? (
              <CommentAffordance onClick={() => setComposerAt(anchor)} />
            ) : null;

            return (
              <Fragment key={row.key}>
                <span
                  data-git-diff-line-type={row.kind}
                  className={`${NUMBER_CELL} ${bar} ${tint} ${row.kind === "deletion" ? "group/line relative" : ""}`}
                >
                  {row.oldNumber ?? ""}
                  {row.kind === "deletion" && affordance}
                </span>
                <span
                  data-git-diff-line-type={row.kind}
                  className={`${NUMBER_CELL} ${tint} ${row.kind !== "deletion" ? "group/line relative" : ""}`}
                >
                  {row.newNumber ?? ""}
                  {row.kind !== "deletion" && affordance}
                </span>
                <span
                  data-git-diff-line-type={row.kind}
                  className={`select-none px-1 text-center ${tint} ${
                    row.kind === "addition"
                      ? "text-[var(--status-green)]"
                      : row.kind === "deletion"
                        ? "text-[var(--status-red)]"
                        : "text-transparent"
                  }`}
                >
                  {row.kind === "addition" ? "+" : row.kind === "deletion" ? "-" : " "}
                </span>
                <span
                  data-git-diff-line-type={row.kind}
                  className={`${codeCell} pr-4 text-[var(--text-primary)] ${tint}`}
                >
                  <LineText
                    text={row.text}
                    tokens={tokens?.[row.lineIndex] ?? null}
                    ranges={ranges}
                    emphasis={row.kind === "addition" ? EMPHASIS_ADDITION : EMPHASIS_DELETION}
                  />
                  {row.noEof && <NoEofNote />}
                </span>
                {anchor && (rowComments.length > 0 || composing) && (
                  <CommentLane
                    anchor={anchor}
                    comments={rowComments}
                    composing={composing}
                    onSubmit={(bodyText) => {
                      onAddComment?.(anchor, bodyText);
                      setComposerAt(null);
                    }}
                    onCancel={() => setComposerAt(null)}
                    onRemove={onRemoveComment}
                  />
                )}
              </Fragment>
            );
          })}
        </div>
      )}
    </div>
  );
}
