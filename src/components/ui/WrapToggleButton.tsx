/** One wrap toggle across Files, expanded code, chat code and diff views. */
export function WrapToggleButton({ wrap, onToggle, disabled = false, disabledReason, codePanel = false, dataKey }: {
  wrap: boolean;
  onToggle: () => void;
  disabled?: boolean;
  disabledReason?: string;
  codePanel?: boolean;
  dataKey?: string;
}) {
  return (
    <button
      type="button"
      data-code-panel-wrap={codePanel ? (wrap ? "on" : "off") : undefined}
      data-live-diff-control={dataKey?.startsWith("diff-") ? dataKey : undefined}
      data-view-control={dataKey ?? "wrap"}
      data-control-option="wrap"
      data-control-active={wrap}
      aria-pressed={wrap}
      disabled={disabled}
      title={disabled ? disabledReason : wrap ? "Stop wrapping long lines" : "Wrap long lines"}
      onClick={onToggle}
      className={`shrink-0 rounded-control border px-1.5 py-0.5 text-micro uppercase tracking-[0.4px] transition ${
        wrap
          ? "border-[rgba(var(--mode-accent-rgb),0.38)] bg-[rgba(var(--mode-accent-rgb),0.16)] text-[var(--mode-accent)]"
          : "border-[var(--glass-border)] text-[var(--text-muted)] hover:text-[var(--text-primary)]"
      } disabled:cursor-not-allowed disabled:opacity-50`}
    >
      Wrap
    </button>
  );
}
