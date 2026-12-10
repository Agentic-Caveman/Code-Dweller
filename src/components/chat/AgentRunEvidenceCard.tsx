import { ChevronDown, ChevronUp, FileDiff } from "lucide-react";
import { useState } from "react";
import { parseGitDiffLines } from "../../lib/gitDiffModel";
import { openLiveDiffSurface } from "../../lib/openWorkspaceSurface";
import { logicalWorkspacePath } from "../../lib/workspaceDisplayPath";
import { useOptionalChatHistoryStore } from "../../stores/chatHistoryContext";
import { DiffRowsView, type DiffLayout } from "../diff/DiffRowsView";
import type { DetailLevel } from "../../lib/interactionModePolicy";
import { cn } from "../../lib/cn";
import { ChangeCounts, ChangePathLabel, ChangeSummaryCard } from "./ChangeSummaryCard";

/**
 * B2/E1: the parent thread's evidence card for a delegated run. Rendered from
 * the run's evidence artifact — the EXACT diffs the executor computed at
 * tool-execution time, attributed per tool call to this run (never a
 * whole-repository git diff, so sibling-worker or user edits on shared paths
 * cannot masquerade as this run's work).
 *
 * This is the human consumer. The model-facing handoff carries only the
 * bounded projection (see run_evidence.rs); the exact diffs live here and in
 * the durable evidence the references resolve to.
 *
 * Shaped as a summary first: what changed, by how much, and where. The run's
 * name, its correction round and the word "evidence" are provenance, not the
 * headline — they belong in the second line, and the diffs stay folded until
 * asked for.
 */

export interface AgentRunEvidenceFile {
  path: string;
  op: string;
  added: number;
  removed: number;
  diff?: string | null;
  truncated?: boolean;
  toolCallId: string;
  recordedAt?: string | null;
}

export interface AgentRunEvidenceArtifact {
  kind: "agentRunEvidence";
  runSessionId: string;
  runDisplayName: string;
  correctionRound: number;
  totalFiles?: number;
  files: AgentRunEvidenceFile[];
}

/** Files shown before the list folds. */
const COLLAPSED_FILES = 3;

/**
 * Where the run's changes are now, from the backend run projection — not from
 * the evidence, which records what was edited and knows nothing of review.
 * Unknown is a real answer: the card then claims nothing about landing.
 */
export type RunEvidenceDisposition = "pending_review" | "applied" | "conflict" | null;

const DISPOSITION_LABEL: Record<Exclude<RunEvidenceDisposition, null>, string> = {
  pending_review: "ready to review",
  applied: "applied",
  conflict: "conflict",
};

export function AgentRunEvidenceCard({
  artifact,
  initiallyExpandedPaths = [],
  variant = "full",
  disposition = null,
  review = false,
  layout,
  wrap,
}: {
  artifact: AgentRunEvidenceArtifact;
  /** Paths whose exact diff renders expanded (also used by tests to render
   *  the diff rows deterministically). */
  initiallyExpandedPaths?: string[];
  /**
   * How much of the same durable evidence to show. `summary` is the human
   * outcome (Caveman), `compact` the worker and its change metrics (Agentic),
   * `full` every file with its exact diff (Code). The artifact is identical
   * in all three — switching modes reveals more of it, never recomputes it.
   */
  variant?: DetailLevel;
  /** Whether these changes await review, landed, or conflict. */
  disposition?: RunEvidenceDisposition;
  review?: boolean;
  layout?: DiffLayout;
  wrap?: boolean;
}) {
  const [expandedPaths, setExpandedPaths] = useState<Set<string>>(
    () => new Set(initiallyExpandedPaths),
  );
  const [showAllFiles, setShowAllFiles] = useState(review);
  // The card renders wherever evidence is shown, including outside a surface;
  // the Review action simply is not offered when no session owns it.
  const chatStore = useOptionalChatHistoryStore();
  const sessionId = chatStore?.getState().sessionId ?? null;
  const files = artifact.files ?? [];
  const visible = showAllFiles ? files : files.slice(0, COLLAPSED_FILES);
  const folded = files.length - visible.length;
  const totalAdded = files.reduce((sum, file) => sum + (file.added || 0), 0);
  const totalRemoved = files.reduce((sum, file) => sum + (file.removed || 0), 0);
  // `totalFiles` counts the run's whole edit set; `files` is what fits in the
  // artifact. Report the real number and say so when some are not carried.
  const totalFiles = artifact.totalFiles ?? files.length;
  const beyondArtifact = Math.max(totalFiles - files.length, 0);

  const toggle = (path: string) => {
    setExpandedPaths((current) => {
      const next = new Set(current);
      if (next.has(path)) next.delete(path);
      else next.add(path);
      return next;
    });
  };

  const reviewButton = sessionId && !review ? (
    <button
      type="button"
      data-agent-evidence-review="true"
      onClick={() => openLiveDiffSurface(sessionId, { kind: "run", artifact, disposition })}
      className="shrink-0 rounded-control border border-[var(--glass-border)] px-2 py-1 text-meta text-[var(--text-secondary)] transition hover:border-[var(--glass-border-hi)] hover:text-[var(--mode-accent)]"
    >
      {variant === "full" ? "Review" : "Review changes"}
    </button>
  ) : null;

  const dispositionBadge = disposition ? (
    <span
      data-agent-evidence-disposition={disposition}
      className={cn(
        "shrink-0 rounded-control border px-1.5 py-0.5 text-micro font-semibold",
        disposition === "conflict"
          ? "border-[rgba(217,85,85,0.4)] text-[var(--status-red)]"
          : disposition === "pending_review"
            ? "border-[rgba(224,130,48,0.4)] text-[var(--status-amber)]"
            : "border-[var(--glass-border)] text-[var(--text-muted)]",
      )}
    >
      {DISPOSITION_LABEL[disposition]}
    </span>
  ) : null;

  if (variant !== "full") {
    const fileWord = totalFiles === 1 ? "file" : "files";
    // The outcome in a person's words — and only the outcome that is true.
    // Edits awaiting review have not landed; a conflict has not resolved.
    const summaryLine =
      disposition === "conflict"
        ? <>Changes need conflict resolution</>
        : disposition === "pending_review"
          ? <>{totalFiles} {fileWord} changed<span className="text-[var(--text-muted)]"> · ready to review</span></>
          : disposition === "applied"
            ? <>Changed {totalFiles} {fileWord}<span className="text-[var(--text-muted)]"> · Delegated work completed</span></>
            : <>{totalFiles} {fileWord} changed<span className="text-[var(--text-muted)]"> · by delegated work</span></>;
    return (
      <div
        data-agent-run-evidence="true"
        data-agent-run-evidence-session={artifact.runSessionId}
        data-agent-run-evidence-variant={variant}
        className="flex w-full max-w-[min(988px,96%)] items-center gap-3 rounded-overlay border border-[var(--glass-border)] bg-[rgba(16,16,18,0.5)] px-3 py-2"
      >
        <FileDiff size={14} className="shrink-0 text-[var(--text-secondary)]" />
        <span className="min-w-0 flex-1">
          {variant === "summary" ? (
            // No worker name, no round number, no paths.
            <span className={cn("block truncate text-ui", disposition === "conflict" ? "text-[var(--status-red)]" : "text-[var(--text-primary)]")}>
              {summaryLine}
            </span>
          ) : (
            <span className="flex min-w-0 items-center gap-2 text-ui">
              <span className="shrink-0 font-semibold text-[var(--text-primary)]">{artifact.runDisplayName}</span>
              <span className="min-w-0 truncate text-[var(--text-secondary)]">
                {totalFiles} {fileWord} changed
              </span>
              <ChangeCounts added={totalAdded} removed={totalRemoved} />
              {dispositionBadge}
            </span>
          )}
        </span>
        {reviewButton}
      </div>
    );
  }

  return (
    <ChangeSummaryCard
      className={review ? "!max-w-full" : undefined}
      totalFiles={totalFiles}
      added={totalAdded}
      removed={totalRemoved}
      meta={(
        <>
          <span className="min-w-0 truncate text-[var(--text-muted)]">
            {artifact.runDisplayName}
            {artifact.correctionRound > 0 ? ` · round ${artifact.correctionRound}` : ""}
          </span>
          {dispositionBadge}
        </>
      )}
      actions={reviewButton}
      data-agent-run-evidence="true"
      data-agent-run-evidence-session={artifact.runSessionId}
    >
      <div className="border-t border-[var(--glass-border)]">
        {visible.map((file) => {
          // The physical worker checkout is provenance, not the file's
          // identity. Show the path the reader knows and keep the physical one
          // available on hover.
            const expanded = expandedPaths.has(file.path);
          return (
            <div key={file.toolCallId} data-agent-evidence-file={file.path}>
              <button
                type="button"
                data-agent-evidence-toggle={file.path}
                data-agent-evidence-display-path={logicalWorkspacePath(file.path)}
                data-agent-evidence-expanded={expanded}
                disabled={!file.diff}
                onClick={() => toggle(file.path)}
                className="change-summary-file-row flex w-full items-center gap-2 px-3 py-1.5 text-left transition disabled:cursor-default disabled:hover:bg-transparent"
              >
                <ChangePathLabel path={file.path} />
                {file.truncated && (
                  <span className="shrink-0 text-micro text-[var(--text-muted)]">truncated</span>
                )}
                <ChangeCounts added={file.added} removed={file.removed} />
              </button>
              {expanded && file.diff && (
                <div
                  data-agent-evidence-diff="true"
                  className="max-h-96 overflow-auto border-y border-[var(--glass-border)] bg-[rgba(0,0,0,0.28)]"
                >
                  <DiffRowsView lines={parseGitDiffLines(file.diff)} path={logicalWorkspacePath(file.path)} layout={layout} wrap={wrap} />
                </div>
              )}
            </div>
          );
        })}
      </div>

      {(folded > 0 || showAllFiles) && files.length > COLLAPSED_FILES && (
        <button
          type="button"
          data-agent-evidence-overflow="true"
          onClick={() => setShowAllFiles((value) => !value)}
          className="change-summary-card-overflow flex w-full items-center gap-1.5 border-t border-[var(--glass-border)] px-3 py-2 text-left text-meta text-[var(--text-secondary)] transition hover:text-[var(--text-primary)]"
        >
          {showAllFiles ? (
            <>
              Show fewer files <ChevronUp size={13} />
            </>
          ) : (
            <>
              Show {folded} more {folded === 1 ? "file" : "files"} <ChevronDown size={13} />
            </>
          )}
        </button>
      )}

      {beyondArtifact > 0 && (
        <div
          data-agent-evidence-beyond="true"
          className="border-t border-[var(--glass-border)] px-3 py-2 text-meta text-[var(--text-muted)]"
        >
          {beyondArtifact} more {beyondArtifact === 1 ? "file" : "files"} in this run's evidence.
        </div>
      )}
    </ChangeSummaryCard>
  );
}

export function isAgentRunEvidenceArtifact(value: unknown): value is AgentRunEvidenceArtifact {
  if (!value || typeof value !== "object") return false;
  const record = value as Record<string, unknown>;
  return (
    record.kind === "agentRunEvidence" &&
    typeof record.runSessionId === "string" &&
    typeof record.runDisplayName === "string" &&
    Array.isArray(record.files)
  );
}
