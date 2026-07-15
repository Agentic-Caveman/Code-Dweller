import type { ReactNode } from "react";
import { toneAlpha, toneVar, type Tone } from "./tones";

export function Chip({
  tone = "accent",
  icon,
  label,
  onClick,
}: {
  tone?: Tone;
  icon?: ReactNode;
  label: ReactNode;
  onClick?: () => void;
}) {
  const Tag = onClick ? "button" : "span";
  return (
    <Tag
      type={onClick ? "button" : undefined}
      onClick={onClick}
      className="mono inline-flex items-center gap-1.5 rounded-[var(--r-sm)] border px-2 py-1 text-[var(--font-label)] font-semibold uppercase tracking-[1px]"
      style={{ borderColor: toneAlpha(tone, 0.32), background: toneAlpha(tone, 0.08), color: toneVar[tone] }}
    >
      {icon}
      {label}
    </Tag>
  );
}
