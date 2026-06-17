import type { ReactNode } from "react";

export function PanelHeader({
  label,
  right,
}: {
  label: ReactNode;
  right?: ReactNode;
}) {
  return (
    <div className="mb-3 flex items-center gap-2">
      <span className="text-[var(--font-label)] font-semibold uppercase tracking-[1.5px] text-[var(--text-secondary)]">
        {label}
      </span>
      <div className="h-px flex-1 bg-[var(--glass-border)]" />
      {right}
    </div>
  );
}
