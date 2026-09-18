import { useMemo, type ReactNode } from "react";
import { buildGitDiffRows, type GitDiffRow } from "../../lib/gitDiffModel";

/**
 * Shared diff renderer, inspired from Pierre's diff viewer: two real
 * file line-number gutters (old / new), the +/-/space marker in its own
 * column, faint per-line tints, and word-level highlighting of exactly what
 * changed inside a replaced line pair. Ours renders the same rows everywhere
 * (Live Diff, chat cards, tool timeline) so all surfaces look identical.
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

// Pair each removed line with the added line that replaced it so word-level
// highlighting marks exactly the changed text, not whole lines.
type RowPair = { rem: GitDiffRow | null; add: GitDiffRow | null };

function pairReplacements(rows: GitDiffRow[]): (GitDiffRow | RowPair)[] {
  const out: (GitDiffRow | RowPair)[] = [];
  for (let index = 0; index < rows.length; index++) {
    const row = rows[index];
    if (row.kind === "rem") {
      // Consecutive removals followed by consecutive additions pair in order.
      const adds: GitDiffRow[] = [];
      let cursor = index + 1;
      while (cursor < rows.length && rows[cursor].kind === "rem") cursor++;
      while (cursor < rows.length && rows[cursor].kind === "add") adds.push(rows[cursor++]);
      if (adds.length > 0) {
        for (let k = 0; k < Math.max(cursor - index - 1, adds.length); k++) {
          out.push({ rem: k < cursor - index - 1 ? rows[index + 1 + k] : null, add: adds[k] ?? null });
        }
        index = cursor - 1;
        continue;
      }
    }
    out.push(row);
  }
  return out;
}

const ROW_GRID = "grid w-max min-w-full grid-cols-[44px_44px_14px_max-content] items-start";

function lineNumberClass(kind: GitDiffRow["kind"]): string {
  return kind === "add" || kind === "rem" || kind === "ctx" || kind === "meta"
    ? "select-none pr-2 text-right tabular-nums text-[var(--text-muted)] opacity-60"
    : "select-none pr-2 text-right tabular-nums text-[var(--text-muted)] opacity-60";
}

function markerSpan(row: GitDiffRow): ReactNode {
  if (row.kind === "hunk" || row.kind === "meta") return null;
  if (row.marker === "+") return <span className="select-none font-semibold text-[rgba(97,201,138,0.95)]">+</span>;
  if (row.marker === "-") return <span className="select-none font-semibold text-[rgba(232,120,120,0.95)]">-</span>;
  return <span className="select-none"> </span>;
}

function LineCode({ row, counterpart }: { row: GitDiffRow; counterpart: GitDiffRow | null }) {
  if (row.kind === "hunk") return null;
  // Word-level highlight only for a true replace pair (one - and one +).
  const segments = useMemo(() => {
    if (row.kind !== "add" && row.kind !== "rem") return null;
    if (!counterpart || (counterpart.kind !== "add" && counterpart.kind !== "rem")) return null;
    if (row.kind === counterpart.kind) return null;
    const [oldRow, newRow] = row.kind === "rem" ? [row, counterpart] : [counterpart, row];
    const diff = wordDiff(oldRow.text, newRow.text);
    return row.kind === "rem" ? diff.old : diff.new;
  }, [row, counterpart]);
  if (!segments) {
    return <span className="whitespace-pre">{row.text}</span>;
  }
  return (
    <span className="whitespace-pre">
      {segments.map((segment, index) =>
        segment.changed ? (
          <span
            key={index}
            className={
              row.kind === "add"
                ? "rounded-[3px] bg-[rgba(61,186,110,0.24)] text-[rgba(190,240,210,1)]"
                : "rounded-[3px] bg-[rgba(217,85,85,0.26)] text-[rgba(245,190,190,1)]"
            }
          >
            {segment.text}
          </span>
        ) : (
          <span key={index}>{segment.text}</span>
        ),
      )}
    </span>
  );
}

function DiffRowView({ row, counterpart }: { row: GitDiffRow; counterpart: GitDiffRow | null }) {
  if (row.kind === "hunk") {
    return (
      <div
        data-git-diff-line-type="hunk"
        className="flex items-center gap-2 border-y border-[var(--glass-border)] bg-[rgba(231,229,224,0.04)] px-3 py-0.5 text-[var(--text-muted)]"
      >
        <span className="select-none opacity-55">⋯</span>
        {row.context && <span className="truncate italic opacity-80">{row.context}</span>}
      </div>
    );
  }
  const tint =
    row.kind === "add"
      ? "bg-[rgba(61,186,110,0.09)]"
      : row.kind === "rem"
        ? "bg-[rgba(217,85,85,0.09)]"
        : "";
  const isMeta = row.kind === "meta";
  return (
    <div
      data-git-diff-line-type={row.kind}
      className={`${ROW_GRID} px-0 pr-3 ${tint} ${isMeta ? "text-[var(--text-muted)]" : "text-[var(--text-secondary)]"}`}
    >
      <span className={lineNumberClass(row.kind)}>{row.oldNumber ?? ""}</span>
      <span className={lineNumberClass(row.kind)}>{row.newNumber ?? ""}</span>
      <span className="select-none text-center">{markerSpan(row)}</span>
      <span className="text-[var(--text-primary)]">
        <LineCode row={row} counterpart={counterpart} />
      </span>
    </div>
  );
}

/**
 * The Pierre-style body. Give it already-parsed `GitDiffLine[]` (the shared
 * parser output every call site already holds) and it produces the full
 * rendered diff: gutters, markers, tints, hunk dividers, word highlight.
 */
export function DiffRowsView({ lines, dataTag }: { lines: ReturnType<typeof buildGitDiffRows> extends never ? never : Parameters<typeof buildGitDiffRows>[0]; dataTag?: string }) {
  const rows = useMemo(() => buildGitDiffRows(lines), [lines]);
  const paired = useMemo(() => pairReplacements(rows), [rows]);
  return (
    <div data-git-diff-file-content={dataTag ? "true" : undefined} data-git-diff-view={dataTag} className="min-w-full overflow-x-auto py-1 font-mono text-[12.5px] leading-[20px]">
      {paired.map((entry, index) =>
        "kind" in entry ? (
          <DiffRowView key={`row-${index}`} row={entry} counterpart={null} />
        ) : (
          <div key={`pair-${index}`} className="contents">
            {entry.rem && <DiffRowView row={entry.rem} counterpart={entry.add} />}
            {entry.add && <DiffRowView row={entry.add} counterpart={entry.rem} />}
          </div>
        ),
      )}
    </div>
  );
}
