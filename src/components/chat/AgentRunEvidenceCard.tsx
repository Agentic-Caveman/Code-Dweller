import { useState } from "react";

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

const MAX_VISIBLE_FILES = 4;

function DiffRow({ diff }: { diff: string }) {
  return (
    <pre
      data-agent-evidence-diff="true"
      className="mono max-h-64 overflow-auto rounded-surface bg-[rgba(0,0,0,0.35)] p-2 text-micro leading-[1.5]"
    >
      {diff.split("\n").map((line, index) => (
        <span
          key={index}
          className={
            line.startsWith("+")
              ? "block text-[var(--status-green)]"
              : line.startsWith("-")
                ? "block text-[var(--status-red)]"
                : "block text-[var(--text-muted)]"
          }
        >
          {line || " "}
        </span>
      ))}
    </pre>
  );
}

export function AgentRunEvidenceCard({
  artifact,
  initiallyExpandedPaths = [],
}: {
  artifact: AgentRunEvidenceArtifact;
  /** Paths whose exact diff renders expanded (also used by tests to render
   *  the diff rows deterministically). */
  initiallyExpandedPaths?: string[];
}) {
  const [expandedPaths, setExpandedPaths] = useState<Set<string>>(
    () => new Set(initiallyExpandedPaths),
  );
  const files = artifact.files ?? [];
  const visible = files.slice(0, MAX_VISIBLE_FILES);
  const hidden = files.length - visible.length;
  const totalAdded = files.reduce((sum, file) => sum + (file.added || 0), 0);
  const totalRemoved = files.reduce((sum, file) => sum + (file.removed || 0), 0);

  const toggle = (path: string) => {
    setExpandedPaths((current) => {
      const next = new Set(current);
      if (next.has(path)) next.delete(path);
      else next.add(path);
      return next;
    });
  };

  return (
    <div
      data-agent-run-evidence="true"
      data-agent-run-evidence-session={artifact.runSessionId}
      className="w-full max-w-[min(720px,92%)] rounded-overlay border border-[var(--glass-border)] bg-[rgba(16,16,18,0.45)] px-4 py-3"
    >
      <div className="mb-2 flex items-center gap-2">
        <span className="mono text-label font-semibold uppercase tracking-[1px] text-[var(--text-secondary)]">
          {artifact.runDisplayName} — edited files
        </span>
        <span className="mono text-label text-[var(--text-muted)]">
          round {artifact.correctionRound} · {files.length} file{files.length === 1 ? "" : "s"}{" "}
          <span className="text-[var(--status-green)]">+{totalAdded}</span>{" "}
          <span className="text-[var(--status-red)]">-{totalRemoved}</span>
        </span>
      </div>
      <div className="flex flex-col gap-1">
        {visible.map((file) => (
          <div key={file.toolCallId} data-agent-evidence-file={file.path}>
            <button
              type="button"
              data-agent-evidence-toggle={file.path}
              onClick={() => toggle(file.path)}
              className="flex w-full items-center gap-2 rounded-control px-1 py-0.5 text-left hover:bg-[rgba(255,255,255,0.04)]"
            >
              <span className="min-w-0 flex-1 truncate text-ui text-[var(--text-primary)]">
                {file.path}
              </span>
              <span className="mono shrink-0 text-label">
                <span className="text-[var(--status-green)]">+{file.added}</span>{" "}
                <span className="text-[var(--status-red)]">-{file.removed}</span>
              </span>
              {file.diff ? (
                <span className="shrink-0 text-micro text-[var(--text-muted)]">
                  {expandedPaths.has(file.path) ? "hide diff" : "show diff"}
                </span>
              ) : null}
              {file.truncated && (
                <span className="shrink-0 text-micro text-[var(--text-muted)]">(truncated)</span>
              )}
            </button>
            {expandedPaths.has(file.path) && file.diff && <DiffRow diff={file.diff} />}
          </div>
        ))}
      </div>
      {hidden > 0 && (
        <div
          data-agent-evidence-overflow="true"
          className="mt-1 px-1 text-micro text-[var(--text-muted)]"
        >
          …and {hidden} more file{hidden === 1 ? "" : "s"} in this run's evidence.
        </div>
      )}
    </div>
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
