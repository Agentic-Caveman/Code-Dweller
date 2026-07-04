import { Check, ChevronDown, ChevronRight, Diff, Maximize2, RotateCcw, X } from "lucide-react";
import { useEffect, useState } from "react";
import type { DiffCardLifecycle } from "../../lib/toolTimeline";
import { buildDiffRows } from "../../lib/diffRowsModel";
import { parseGitDiffLines, type GitDiffLine, type GitDiffLineType } from "../../lib/gitDiffModel";
import { codeModeAppliedDiffPreview, type PendingDiff } from "../../ipc/codeMode";
import { useCodeModeStore } from "../../stores/codeModeStore";
import { useCenterStageStore } from "../../stores/centerStageStore";

// Inline diff rows for the staged-edit preview. Mirrors the Live Diff tab's
// pending renderer (same buildDiffRows source), scaled down for chat.
function InlineDiffPreview({ diff }: { diff: PendingDiff }) {
  const rows = buildDiffRows(diff);
  return (
    <div className="mono min-w-full overflow-x-auto py-1 text-[10px] leading-[1.55]">
      {rows.map((row) => (
        <div
          key={row.key}
          data-diff-row-type={row.type}
          className={`grid w-max min-w-full grid-cols-[40px_14px_max-content] px-0 pr-3 ${
            row.type === "add"
              ? "bg-[rgba(61,186,110,0.1)] text-[rgba(155,220,182,0.9)]"
              : row.type === "rem"
                ? "bg-[rgba(217,85,85,0.1)] text-[rgba(232,165,165,0.9)]"
                : "text-[var(--text-secondary)]"
          }`}
        >
          <span className="select-none pr-2 text-right text-[var(--text-muted)] opacity-65">{row.lineNumber}</span>
          <span
            className={`select-none ${
              row.type === "add"
                ? "text-[var(--status-green)]"
                : row.type === "rem"
                  ? "text-[var(--status-red)]"
                  : "text-[var(--text-muted)]"
            }`}
          >
            {row.prefix}
          </span>
          <span className="whitespace-pre">{row.code}</span>
        </div>
      ))}
    </div>
  );
}

function gitLineClass(type: GitDiffLineType): string {
  if (type === "add") return "bg-[rgba(61,186,110,0.1)] text-[rgba(155,220,182,0.9)]";
  if (type === "rem") return "bg-[rgba(217,85,85,0.1)] text-[rgba(232,165,165,0.9)]";
  if (type === "hunk") return "bg-[rgba(77,184,200,0.08)] text-[var(--accent-cyan)]";
  if (type === "meta") return "text-[var(--text-muted)]";
  return "text-[var(--text-secondary)]";
}

// Applied/ledger preview: a bounded unified diff reconstructed by the backend
// from snapshot + current file, rendered with the shared git-diff parser.
function AppliedDiffPreviewBody({ lines }: { lines: GitDiffLine[] }) {
  return (
    <div className="mono min-w-full overflow-x-auto py-1 text-[10px] leading-[1.55]">
      {lines.map((line, index) => (
        <div key={`${index}-${line.text}`} className={`w-max min-w-full whitespace-pre px-3 ${gitLineClass(line.type)}`}>
          {line.text}
        </div>
      ))}
    </div>
  );
}

// "Keep" is a UI acknowledgment of an applied ledger edit — the edit stays on
// disk (Undo is the real backend action). Remembered at module scope so the
// acknowledgment survives the remount that finalizing a streaming turn causes.
const keptCards = new Set<string>();

const TERMINAL_META: Record<
  Exclude<DiffCardLifecycle, "pending" | "applied">,
  { label: string; className: string }
> = {
  undone: { label: "Undone", className: "text-[var(--text-muted)]" },
  rejected: { label: "Rejected", className: "text-[var(--status-red)]" },
};

export function DiffTimelineCard({
  item,
}: {
  item: { id: string; path: string; added: number; removed: number; lifecycle: DiffCardLifecycle };
}) {
  const pendingDiffs = useCodeModeStore((state) => state.pendingDiffs);
  const appliedDiffs = useCodeModeStore((state) => state.appliedDiffs);
  const acceptDiff = useCodeModeStore((state) => state.acceptDiff);
  const rejectDiff = useCodeModeStore((state) => state.rejectDiff);
  const undoAppliedDiff = useCodeModeStore((state) => state.undoAppliedDiff);
  const [open, setOpen] = useState(false);
  const [busy, setBusy] = useState(false);
  const [kept, setKept] = useState(() => keptCards.has(item.id));
  const [appliedPreview, setAppliedPreview] = useState<GitDiffLine[] | null>(null);
  const [previewError, setPreviewError] = useState<string | null>(null);

  // The Code Mode store is the single source of truth for the diff lifecycle:
  // a live pending diff means the edit is staged (Accept/Reject); a live applied
  // diff means it landed with undo tracking (Keep/Undo). Neither present means
  // the card reached a terminal state (undone/rejected/accepted-and-cleared).
  const pending = pendingDiffs.find((diff) => diff.path === item.path) ?? null;
  const applied = [...appliedDiffs].reverse().find((diff) => diff.path === item.path) ?? null;
  const state: "staged" | "applied" | "terminal" = pending ? "staged" : applied ? "applied" : "terminal";
  const expandable = state === "staged" || state === "applied";

  const added = pending?.added ?? applied?.added ?? item.added;
  const removed = pending?.removed ?? applied?.removed ?? item.removed;
  const Chevron = open ? ChevronDown : ChevronRight;

  // Lazy-load the applied preview the first time an applied card is expanded.
  useEffect(() => {
    if (!open || state !== "applied" || appliedPreview !== null || previewError !== null) return;
    let cancelled = false;
    void codeModeAppliedDiffPreview(item.path)
      .then((preview) => {
        if (cancelled) return;
        setAppliedPreview(parseGitDiffLines(preview.diff));
      })
      .catch((error) => {
        if (!cancelled) setPreviewError(error instanceof Error ? error.message : String(error));
      });
    return () => {
      cancelled = true;
    };
  }, [open, state, appliedPreview, previewError, item.path]);

  async function run(action: () => Promise<void>) {
    setBusy(true);
    try {
      await action();
    } finally {
      setBusy(false);
    }
  }

  function keep() {
    keptCards.add(item.id);
    setKept(true);
  }

  // Keyboard review for the focused card: A accept / R reject on staged edits,
  // K keep / U undo on applied edits, E toggles the preview. Handled on the card
  // element so the bindings only fire while it is focused (never global).
  function onKeyDown(event: React.KeyboardEvent<HTMLElement>) {
    if (busy) return;
    const key = event.key.toLowerCase();
    if (key === "e" && expandable) {
      event.preventDefault();
      setOpen((v) => !v);
      return;
    }
    if (state === "staged") {
      if (key === "a") {
        event.preventDefault();
        void run(() => acceptDiff(item.path));
      } else if (key === "r") {
        event.preventDefault();
        void run(() => rejectDiff(item.path));
      }
    } else if (state === "applied" && !kept) {
      if (key === "k") {
        event.preventDefault();
        keep();
      } else if (key === "u") {
        event.preventDefault();
        void run(() => undoAppliedDiff(item.path));
      }
    }
  }

  const shortcutHint =
    state === "staged"
      ? "A accept · R reject · E preview"
      : state === "applied" && !kept
        ? "K keep · U undo · E preview"
        : undefined;

  return (
    <article
      data-diff-timeline-card={item.path}
      data-diff-card-state={state}
      tabIndex={expandable ? 0 : -1}
      role="group"
      aria-label={`Diff for ${item.path}${shortcutHint ? ` — ${shortcutHint}` : ""}`}
      aria-keyshortcuts={
        state === "staged" ? "A R E" : state === "applied" && !kept ? "K U E" : undefined
      }
      onKeyDown={onKeyDown}
      className="overflow-hidden rounded-[8px] border border-[rgba(201,168,76,0.28)] bg-[rgba(201,168,76,0.05)] outline-none focus-visible:border-[var(--accent-cyan)] focus-visible:ring-1 focus-visible:ring-[var(--accent-cyan)]"
    >
      <div className="flex min-w-0 items-center gap-2 px-3 py-2">
        <button
          type="button"
          onClick={() => setOpen((v) => !v)}
          disabled={!expandable}
          className="flex min-w-0 flex-1 items-center gap-2 text-left disabled:cursor-default"
          title={expandable ? shortcutHint ?? "Toggle diff preview" : undefined}
        >
          <Chevron size={11} className={`shrink-0 text-[var(--text-muted)] ${expandable ? "" : "opacity-0"}`} />
          <Diff size={12} className="shrink-0 text-[var(--accent-gold)]" />
          <span className="mono min-w-0 flex-1 truncate text-[11px] font-semibold text-[var(--text-primary)]">
            {item.path}
          </span>
        </button>
        <span className="mono shrink-0 text-[10px] text-[var(--status-green)]">+{added}</span>
        <span className="mono shrink-0 text-[10px] text-[var(--status-red)]">-{removed}</span>
        {state === "staged" && (
          <div className="flex shrink-0 items-center gap-1">
            <button
              type="button"
              data-center-stage-expand="diff"
              title="Expand"
              onClick={() =>
                pending &&
                useCenterStageStore.getState().openCenterStage({
                  kind: "diff",
                  path: item.path,
                  diff: buildDiffRows(pending)
                    .map((row) => `${row.prefix}${row.code}`)
                    .join("\n"),
                })
              }
              className="flex h-5 w-5 shrink-0 items-center justify-center rounded-[5px] border border-transparent text-[var(--text-secondary)] transition hover:border-[var(--glass-border-hi)] hover:text-[var(--accent-cyan)]"
            >
              <Maximize2 size={9} />
            </button>
            <button
              type="button"
              data-diff-card-action="accept"
              disabled={busy}
              onClick={() => void run(() => acceptDiff(item.path))}
              className="mono inline-flex items-center gap-1 rounded-[6px] border border-[rgba(78,201,139,0.34)] bg-[rgba(78,201,139,0.08)] px-2 py-0.5 text-[9px] font-semibold uppercase tracking-[0.3px] text-[var(--status-green)] transition hover:border-[rgba(78,201,139,0.6)] disabled:opacity-45"
            >
              <Check size={10} /> Accept
            </button>
            <button
              type="button"
              data-diff-card-action="reject"
              disabled={busy}
              onClick={() => void run(() => rejectDiff(item.path))}
              className="mono inline-flex items-center gap-1 rounded-[6px] border border-[rgba(217,85,85,0.36)] bg-[rgba(217,85,85,0.08)] px-2 py-0.5 text-[9px] font-semibold uppercase tracking-[0.3px] text-[var(--status-red)] transition hover:border-[rgba(217,85,85,0.6)] disabled:opacity-45"
            >
              <X size={10} /> Reject
            </button>
          </div>
        )}
        {state === "applied" && !kept && (
          <div className="flex shrink-0 items-center gap-1">
            <button
              type="button"
              data-diff-card-action="keep"
              disabled={busy}
              onClick={keep}
              className="mono inline-flex items-center gap-1 rounded-[6px] border border-[rgba(78,201,139,0.34)] bg-[rgba(78,201,139,0.08)] px-2 py-0.5 text-[9px] font-semibold uppercase tracking-[0.3px] text-[var(--status-green)] transition hover:border-[rgba(78,201,139,0.6)] disabled:opacity-45"
            >
              <Check size={10} /> Keep
            </button>
            <button
              type="button"
              data-diff-card-action="undo"
              disabled={busy}
              onClick={() => void run(() => undoAppliedDiff(item.path))}
              className="mono inline-flex items-center gap-1 rounded-[6px] border border-[rgba(224,130,48,0.38)] bg-[rgba(224,130,48,0.1)] px-2 py-0.5 text-[9px] font-semibold uppercase tracking-[0.3px] text-[var(--status-amber)] transition hover:border-[rgba(224,130,48,0.6)] disabled:opacity-45"
            >
              <RotateCcw size={10} /> Undo
            </button>
          </div>
        )}
        {state === "applied" && kept && (
          <span className="mono shrink-0 text-[9px] font-semibold uppercase tracking-[0.4px] text-[var(--status-green)]">
            Kept
          </span>
        )}
        {state === "terminal" && item.lifecycle !== "pending" && item.lifecycle !== "applied" && (
          <span
            className={`mono shrink-0 text-[9px] font-semibold uppercase tracking-[0.4px] ${TERMINAL_META[item.lifecycle].className}`}
          >
            {TERMINAL_META[item.lifecycle].label}
          </span>
        )}
      </div>
      {open && state === "staged" && pending && (
        <div className="border-t border-[rgba(201,168,76,0.2)]">
          <InlineDiffPreview diff={pending} />
        </div>
      )}
      {open && state === "applied" && (
        <div data-diff-card-applied-preview="true" className="border-t border-[rgba(201,168,76,0.2)]">
          {previewError ? (
            <div className="px-3 py-2 text-[10px] text-[var(--status-red)]">Preview unavailable: {previewError}</div>
          ) : appliedPreview === null ? (
            <div className="px-3 py-2 text-[10px] text-[var(--text-muted)]">Loading preview…</div>
          ) : appliedPreview.length === 0 ? (
            <div className="px-3 py-2 text-[10px] text-[var(--text-muted)]">No line-level changes to preview.</div>
          ) : (
            <AppliedDiffPreviewBody lines={appliedPreview} />
          )}
        </div>
      )}
    </article>
  );
}
