import { Diff, type LucideIcon } from "lucide-react";
import type { ReactNode } from "react";

export function LiveDiffFileHeader({
  path,
  added,
  removed,
  status,
  icon: Icon = Diff,
  actions,
}: {
  path: string;
  added: number;
  removed: number;
  status?: string;
  icon?: LucideIcon;
  actions?: ReactNode;
}) {
  return (
    <header
      data-live-diff-file-header={path}
      className="sticky top-0 z-10 flex min-h-7 items-center gap-2 border-b border-[rgba(201,168,76,0.24)] bg-[rgb(25,25,29)] px-3 py-1 text-label uppercase tracking-[0.8px] text-[var(--text-muted)] shadow-[0_2px_8px_rgba(0,0,0,0.26)]"
    >
      <Icon size={10} className="shrink-0 text-[var(--accent-gold)]" />
      <span className="min-w-0 flex-1 truncate normal-case" title={path}>{path}</span>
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
