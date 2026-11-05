import { FileDiff } from "lucide-react";
import type { HTMLAttributes, ReactNode } from "react";
import { cn } from "../../lib/cn";
import { hasDistinctPhysicalPath, logicalWorkspacePath } from "../../lib/workspaceDisplayPath";

export function ChangeCounts({ added, removed }: { added: number; removed: number }) {
  return (
    <span className="mono shrink-0 tabular-nums text-meta">
      {added > 0 && <span className="text-[var(--status-green)]">+{added.toLocaleString()}</span>}
      {added > 0 && removed > 0 && " "}
      {removed > 0 && <span className="text-[var(--status-red)]">-{removed.toLocaleString()}</span>}
      {added === 0 && removed === 0 && <span className="text-[var(--text-muted)]">no change</span>}
    </span>
  );
}

export function ChangePathLabel({ path }: { path: string }) {
  const logical = logicalWorkspacePath(path);
  const cut = logical.lastIndexOf("/");
  const directory = cut === -1 ? "" : logical.slice(0, cut + 1);
  const name = cut === -1 ? logical : logical.slice(cut + 1);
  return (
    <span
      className="mono min-w-0 flex-1 truncate text-meta"
      title={hasDistinctPhysicalPath(path) ? path : undefined}
    >
      <span className="text-[var(--text-muted)]">{directory}</span>
      <span className="text-[var(--text-primary)]">{name}</span>
    </span>
  );
}

export function ChangeSummaryCard({
  totalFiles,
  added,
  removed,
  meta,
  actions,
  children,
  className,
  ...rest
}: HTMLAttributes<HTMLDivElement> & {
  totalFiles: number;
  added: number;
  removed: number;
  meta?: ReactNode;
  actions?: ReactNode;
}) {
  return (
    <div
      {...rest}
      className={cn(
        "change-summary-card w-full max-w-[min(988px,96%)] overflow-hidden rounded-overlay border border-[var(--glass-border)]",
        className,
      )}
    >
      <header className="flex items-center gap-3 px-3 py-2.5">
        <span className="flex h-8 w-8 shrink-0 items-center justify-center rounded-surface border border-[var(--glass-border)] bg-[rgba(231,229,224,0.05)] text-[var(--text-secondary)]">
          <FileDiff size={15} />
        </span>
        <span className="min-w-0 flex-1">
          <span className="block truncate text-ui font-semibold text-[var(--text-primary)]">
            Edited {totalFiles} {totalFiles === 1 ? "file" : "files"}
          </span>
          <span className="mt-0.5 flex items-center gap-2 text-meta">
            <ChangeCounts added={added} removed={removed} />
            {meta}
          </span>
        </span>
        {actions}
      </header>
      {children}
    </div>
  );
}
