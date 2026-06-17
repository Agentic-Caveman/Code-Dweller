export function PlaceholderBadge() {
  return (
    <span
      data-placeholder="true"
      className="mono inline-flex items-center rounded-[7px] border border-[var(--status-amber)] px-1.5 py-0.5 text-[9px] font-semibold uppercase tracking-[1px] text-[var(--status-amber)]"
    >
      PLACEHOLDER
    </span>
  );
}

export function placeholderText(label: string) {
  return `${label} · PLACEHOLDER`;
}
