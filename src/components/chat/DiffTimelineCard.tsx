import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import type { PendingDiff, TurnEditDiffPage } from "../../ipc/codeMode";
import { codeModeTurnEditDiffPage } from "../../ipc/codeMode";
import { pendingDiffLines } from "../../lib/diffRowsModel";
import { parseGitDiffLines, type GitDiffLine } from "../../lib/gitDiffModel";
import {
  applyEvidencePage,
  beginEvidencePage,
  diffCardBodySource,
  EVIDENCE_DIFF_PAGE_BYTES,
  emptyEvidenceBody,
  failEvidencePage,
  hasMoreEvidence,
  matchLiveStagedDiff,
  type DiffCardItem,
  type EvidenceBodyState,
} from "../../lib/turnEditEvidence";
import { DiffRowsView, type DiffLayout } from "../diff/DiffRowsView";
import { useCodeModeStoreForSurface } from "../../stores/codeModeContext";
import { useChatHistoryStoreForSurface } from "../../stores/chatHistoryContext";
import { describeError } from "../../lib/describeError";
import { ChangeCounts, ChangePathLabel } from "./ChangeSummaryCard";

/**
 * The staged-edit preview, rendered by the one diff body.
 *
 * It used to be a fourth hand-rolled renderer — one line-number column, its
 * own colour table, no syntax or word-level highlighting — which is how the
 * chat preview and the Live Diff panel drifted into looking like two different
 * products showing the same change.
 */
function InlineDiffPreview({ diff, layout, wrap }: { diff: PendingDiff; layout?: DiffLayout; wrap?: boolean }) {
  return <DiffRowsView lines={pendingDiffLines(diff)} path={diff.path} layout={layout} wrap={wrap} />;
}

// Bounded unified-diff body rendered by the shared row renderer (real file
// line numbers, separated +/- marker, word-level highlighting).
// Used by the applied/ledger preview here and by the tool timeline's
// file-edit rows.
export function GitDiffBody({ lines }: { lines: GitDiffLine[] }) {
  return <DiffRowsView lines={lines} />;
}

const TERMINAL_META: Record<
  Exclude<DiffCardItem["lifecycle"], "pending" | "applied">,
  { label: string; className: string }
> = {
  undone: { label: "Undone", className: "text-[var(--text-muted)]" },
  rejected: { label: "Rejected", className: "text-[var(--status-red)]" },
};

export function DiffTimelineCard({
  item,
  turnId = null,
  defaultOpen = false,
  initialEvidencePage = null,
  review = false,
  layout,
  wrap,
}: {
  item: DiffCardItem;
  /** Durable assistant-turn id. Lets a later turn's staging on the same path
   *  never be read as this card's own pending edit. */
  turnId?: string | null;
  /** Render seam: open the body without a click (harnesses). */
  defaultOpen?: boolean;
  review?: boolean;
  layout?: DiffLayout;
  wrap?: boolean;
  /** Render seam: seed the evidence body so a render-only harness can assert
   *  the historical diff without running the lazy load. */
  initialEvidencePage?: TurnEditDiffPage | null;
}) {
  // This card lives in a session transcript, so its diff state is that
  // session's — not whichever workspace the app last opened.
  const codeMode = useCodeModeStoreForSurface();
  const pendingDiffs = codeMode((state) => state.pendingDiffs);
  const chatStore = useChatHistoryStoreForSurface();
  const sessionId = chatStore((state) => state.sessionId);
  const [open, setOpen] = useState(defaultOpen);
  const [body, setBody] = useState<EvidenceBodyState>(() =>
    initialEvidencePage ? applyEvidencePage(emptyEvidenceBody(), initialEvidencePage) : emptyEvidenceBody(),
  );

  // The one live diff this card is still allowed to read. Path equality is
  // deliberately not enough: once the card has left the `pending` lifecycle it
  // is history, and anything now staged under the same path is a later edit.
  const staged = matchLiveStagedDiff(item.path, item.lifecycle, turnId,
    review ? pendingDiffs.filter(diff => Boolean(turnId) && diff.turnId === turnId) : pendingDiffs);
  const bodySource = diffCardBodySource({
    lifecycle: item.lifecycle,
    evidenceId: item.evidenceId,
    liveStaged: staged,
  });
  const evidenceId = bodySource === "evidence" ? (item.evidenceId ?? null) : null;
  // The evidence page is session-scoped, so without a session there is nothing
  // honest to fetch and the card says so rather than substituting a live diff.
  // The evidence page is session-scoped, so without a session there is nothing
  // honest to go and fetch — unless a page was already handed to the card, in
  // which case the body is in hand and this is not a question.
  const evidenceUnscoped = Boolean(evidenceId) && !sessionId && body.pages === 0;

  // One request in flight at a time. A ref rather than a `loading` read in the
  // effect's own guard: writing `loading` from inside the effect re-arms the
  // effect, which tears down the request it just started and leaves the body
  // loading forever.
  const inFlight = useRef(false);
  const loadPage = useCallback(
    async (cursor: string | null, reset: boolean) => {
      if (!evidenceId || !sessionId || inFlight.current) return;
      inFlight.current = true;
      setBody((state) => beginEvidencePage(state, reset));
      try {
        const result = await codeModeTurnEditDiffPage(evidenceId, item.path, sessionId, {
          ...(cursor ? { cursor } : {}),
          maxBytes: EVIDENCE_DIFF_PAGE_BYTES,
        });
        setBody((state) => applyEvidencePage(state, result));
      } catch (error: unknown) {
        setBody((state) => failEvidencePage(state, describeError(error)));
      } finally {
        inFlight.current = false;
      }
    },
    [evidenceId, item.path, sessionId],
  );

  // Lazy: nothing is fetched until the reader opens the card. The first page
  // is the whole story for a normal file; the rest arrive only on request, so
  // opening a transcript does not pull every large diff in it. A body that
  // already holds a page, or that failed and is waiting on Retry, is left
  // alone — `pages` and `error` are the only things that re-arm this.
  useEffect(() => {
    if (!open) return;
    if (body.pages > 0 || body.error) return;
    void loadPage(null, true);
  }, [open, loadPage, body.pages, body.error]);

  const loadMore = () => {
    if (!hasMoreEvidence(body)) return;
    void loadPage(body.nextCursor, false);
  };

  const retry = () => {
    inFlight.current = false;
    setBody(emptyEvidenceBody());
  };

  // The pages are byte slices of one diff, so they join as text and are parsed
  // once at the end rather than page by page.
  const lines = useMemo(() => parseGitDiffLines(body.text), [body.text]);

  // Header counts come from the card's own record. Reading them off the live
  // stores was the same borrow-the-present mistake as the body.
  const added = staged?.added ?? item.added;
  const removed = staged?.removed ?? item.removed;
  // The transcript row is inspection-only. Mutating review actions live in the
  // Live Diff surface, so the chat card stays a compact "what changed?" view.
  function onKeyDown(event: React.KeyboardEvent<HTMLElement>) {
    if (event.key.toLowerCase() === "e") {
      event.preventDefault();
      setOpen((v) => !v);
    }
  }

  const shortcutHint = "E preview";

  return (
    <article
      data-diff-timeline-card={item.path}
      data-diff-card-state={bodySource}
      data-diff-card-lifecycle={item.lifecycle}
      data-diff-card-coverage={item.coverage ?? "unknown"}
      tabIndex={0}
      role="group"
      aria-label={`Diff for ${item.path} — ${shortcutHint}`}
      aria-keyshortcuts="E"
      onKeyDown={onKeyDown}
      className="w-full min-w-0 outline-none focus-visible:ring-1 focus-visible:ring-inset focus-visible:ring-[var(--mode-accent)]"
    >
      <div className="change-summary-file-row flex min-w-0 items-center gap-2 px-3 py-1.5 transition">
        <button
          type="button"
          onClick={() => setOpen((v) => !v)}
          className="flex min-w-0 flex-1 items-center text-left"
          title={shortcutHint}
        >
          <ChangePathLabel path={item.path} />
        </button>
        <ChangeCounts added={added} removed={removed} />
        {item.lifecycle !== "pending" && item.lifecycle !== "applied" && (
          <span
            className={`mono shrink-0 text-label font-semibold uppercase tracking-[0.4px] ${TERMINAL_META[item.lifecycle].className}`}
          >
            {TERMINAL_META[item.lifecycle].label}
          </span>
        )}
      </div>
      {open && bodySource === "staged" && staged && (
        <div className={`${review ? "" : "max-h-96 overflow-auto "}border-y border-[var(--glass-border)] bg-[rgba(0,0,0,0.28)]`}>
          <InlineDiffPreview diff={staged} layout={layout} wrap={wrap} />
        </div>
      )}
      {open && bodySource === "evidence" && (
        <div
          data-diff-card-evidence-body="true"
          className={`${review ? "" : "max-h-96 overflow-auto "}border-y border-[var(--glass-border)] bg-[rgba(0,0,0,0.28)]`}
        >
          {evidenceUnscoped ? (
            <div className="px-3 py-2 text-meta text-[var(--text-muted)]">
              Historical evidence unavailable — no session is open to scope the evidence read to.
            </div>
          ) : body.error ? (
            <div className="flex flex-wrap items-center gap-2 px-3 py-2 text-meta text-[var(--status-red)]">
              <span>Historical evidence unavailable: {body.error}</span>
              <button
                type="button"
                data-diff-card-evidence-retry="true"
                onClick={retry}
                className="underline underline-offset-2"
              >
                Retry
              </button>
            </div>
          ) : body.pages === 0 ? (
            // Also the tick before the lazy fetch arms itself, so the card
            // never flashes "no changes" for a body it has not asked for.
            <div className="px-3 py-2 text-meta text-[var(--text-muted)]">Loading historical evidence…</div>
          ) : lines.length === 0 ? (
            <div className="px-3 py-2 text-meta text-[var(--text-muted)]">
              No recorded line-level changes for this file.
            </div>
          ) : (
            <DiffRowsView lines={lines} path={item.path} layout={layout} wrap={wrap} />
          )}
          {body.capped && (
            <div className="px-3 py-2 text-meta text-[var(--text-muted)]">
              This diff is larger than the recorded evidence page limit — showing the recorded prefix.
            </div>
          )}
          {hasMoreEvidence(body) && (
            <button
              type="button"
              data-diff-card-evidence-more="true"
              disabled={body.loading}
              onClick={loadMore}
              className="w-full border-t border-[var(--glass-border)] px-3 py-1.5 text-left text-meta text-[var(--text-secondary)] transition hover:text-[var(--text-primary)] disabled:opacity-50"
            >
              {body.loading ? "Loading…" : "Load more of this diff"}
            </button>
          )}
        </div>
      )}
      {open && bodySource === "unavailable" && (
        <div
          data-diff-card-evidence-unavailable="true"
          className="px-3 py-2 text-meta text-[var(--text-muted)]"
        >
          Historical diff unavailable — this change has no exact recorded diff body.
        </div>
      )}
    </article>
  );
}
