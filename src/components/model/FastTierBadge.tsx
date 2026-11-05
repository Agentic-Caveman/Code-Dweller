import { Zap } from "lucide-react";

/** Marks a model row whose route offers fast mode — the provider's premium
 *  speed tier. Passive: it states that the option exists. The composer's model
 *  picker uses `FastModeToggle` instead, which also switches it. */
export function FastTierBadge() {
  return (
    <span
      data-model-fast-tier="true"
      title="Fast mode available — faster output at a higher per-token price"
      aria-label="Fast mode available"
      className="flex shrink-0 items-center text-[var(--accent-gold)]"
    >
      <Zap size={11} strokeWidth={2.25} />
    </span>
  );
}

/** The ⚡ on a fast-capable model row: that model's fast-mode switch. It works
 *  and is drawn exactly like the favourite star beside it — per model, an
 *  empty muted outline while off, filled gold while on. */
export function FastModeToggle({
  enabled,
  onToggle,
}: {
  enabled: boolean;
  onToggle: () => void;
}) {
  const label = enabled
    ? "Fast mode on for this model — click to turn off"
    : "Fast mode off — click to run this model faster at a higher per-token price";
  return (
    <button
      type="button"
      data-model-fast-tier="true"
      data-model-fast-mode={enabled ? "on" : "off"}
      aria-pressed={enabled}
      aria-label={label}
      title={label}
      onClick={(event) => {
        event.stopPropagation();
        onToggle();
      }}
      className="flex h-6 w-5 shrink-0 items-center justify-center rounded-control"
    >
      <Zap
        size={11}
        fill={enabled ? "var(--accent-gold)" : "none"}
        stroke={enabled ? "var(--accent-gold)" : "var(--text-muted)"}
      />
    </button>
  );
}
