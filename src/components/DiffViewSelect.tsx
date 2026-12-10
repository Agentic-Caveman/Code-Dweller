import { ChevronDown } from "lucide-react";
import { DIFF_VIEWS, type DiffView } from "../lib/diffView";

export function DiffViewSelect({
  value, onChange, compact = false,
}: {
  value: DiffView;
  onChange: (value: DiffView) => void;
  compact?: boolean;
}) {
  return (
    <span className="relative inline-flex min-w-0 items-center" data-diff-view-selector={compact ? "panel" : "workspace"}>
      <select
        aria-label="Diff view"
        value={value}
        onChange={(event) => onChange(event.currentTarget.value as DiffView)}
        className={compact
          ? "max-w-full appearance-none rounded-control bg-transparent py-0.5 pl-1 pr-5 text-label uppercase tracking-[0.8px] text-[var(--text-muted)] outline-none hover:text-[var(--text-primary)] focus-visible:ring-1 focus-visible:ring-[var(--mode-accent)]"
          : "w-full appearance-none rounded-lg bg-transparent py-2 pl-9 pr-8 text-body text-[var(--text-secondary)] outline-none hover:bg-white/5 focus-visible:ring-1 focus-visible:ring-[var(--mode-accent)]"}
      >
        {value === "review" && <option value="review">Reviewed Changes</option>}
        {DIFF_VIEWS.map(({ value: option, label }) => (
          <option key={option} value={option}>{label}</option>
        ))}
      </select>
      <ChevronDown size={compact ? 12 : 14} aria-hidden className="pointer-events-none absolute right-1 text-[var(--text-muted)]" />
    </span>
  );
}
