import { Diff, type LucideIcon } from "lucide-react";
import type { ReactNode } from "react";

/**
 * The header above one file's diff.
 *
 * It states what changed about the *file* in the reader's terms — renamed from
 * where, mode changed to what, how many lines moved — rather than exposing the
 * raw git header lines that carry that information. `new file mode 100644`,
 * `index 0000000..3b18e51` and the `---`/`+++` path echoes are plumbing: the
 * status badge and the rename arrow here already say everything a reader can
 * act on, so those lines stay parsed-and-discarded instead of being offered as
 * a disclosure to open.
 */
export function LiveDiffFileHeader({
  path,
  oldPath,
  added,
  removed,
  status,
  mode,
  icon: Icon = Diff,
  actions,
}: {
  path: string;
  /** Previous path, rendered as `old → new` when the file moved. */
  oldPath?: string | null;
  added: number;
  removed: number;
  status?: string;
  /** Present only when the file's mode actually changed. */
  mode?: { from: string; to: string } | null;
  icon?: LucideIcon;
  actions?: ReactNode;
}) {
  const renamedFrom = oldPath && oldPath !== path ? oldPath : null;
  return (
    <header
      data-live-diff-file-header={path}
      className="sticky top-0 z-10 flex min-h-7 items-center gap-2 border-b border-[rgba(201,168,76,0.24)] bg-[rgb(25,25,29)] px-3 py-1 text-label uppercase tracking-[0.8px] text-[var(--text-muted)] shadow-[0_2px_8px_rgba(0,0,0,0.26)]"
    >
      <Icon size={10} className="shrink-0 text-[var(--accent-gold)]" />
      <span
        className="min-w-0 flex-1 truncate normal-case"
        title={renamedFrom ? `${renamedFrom} → ${path}` : path}
      >
        {renamedFrom && (
          <>
            <span className="text-[var(--text-muted)] opacity-75">{renamedFrom}</span>
            <span className="px-1 opacity-55">→</span>
          </>
        )}
        <span className="text-[var(--text-secondary)]">{path}</span>
      </span>
      {mode && (
        <span
          data-live-diff-mode-change="true"
          title={`File mode changed from ${mode.from} to ${mode.to}`}
          className="shrink-0 rounded-control border border-[var(--glass-border)] px-1 py-0.5 text-micro tabular-nums text-[var(--text-secondary)]"
        >
          {mode.from} → {mode.to}
        </span>
      )}
      {status && status !== "modified" && (
        <span className="rounded-control border border-[var(--glass-border)] px-1 py-0.5 text-micro uppercase text-[var(--text-secondary)]">
          {status}
        </span>
      )}
      <span className="shrink-0 text-[var(--status-green)]">+{added}</span>
      <span className="shrink-0 text-[var(--status-red)]">-{removed}</span>
      {actions}
    </header>
  );
}
