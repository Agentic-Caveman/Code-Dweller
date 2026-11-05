import type { ButtonHTMLAttributes, ReactNode } from "react";

/**
 * The Model Control Center's shared vocabulary.
 *
 * These lived inside ModelControlCenter.tsx, which meant a second panel in the
 * same tab strip could not use them without importing the file that imports it.
 * Nothing here knows anything about models — it is tone, badge, button, meter.
 */

export type Tone = "accent" | "blue" | "gold" | "green" | "red" | "amber" | "muted";

export const toneVar: Record<Tone, string> = {
  accent: "var(--mode-accent)",
  blue: "var(--accent-blue)",
  gold: "var(--accent-gold)",
  green: "var(--status-green)",
  red: "var(--status-red)",
  amber: "var(--status-amber)",
  muted: "var(--text-muted)",
};

export const toneRgb: Record<Tone, string> = {
  accent: "var(--mode-accent-rgb)",
  blue: "79, 157, 217",
  gold: "201, 168, 76",
  green: "61, 186, 110",
  red: "217, 85, 85",
  amber: "217, 144, 58",
  muted: "61, 90, 122",
};

export const toneAlpha = (tone: Tone, alpha: number) => `rgba(${toneRgb[tone]}, ${alpha})`;

export function formatBytes(bytes: number) {
  if (bytes >= 1_073_741_824) return `${(bytes / 1_073_741_824).toFixed(1)} GB`;
  if (bytes >= 1_048_576) return `${(bytes / 1_048_576).toFixed(1)} MB`;
  return `${bytes.toLocaleString()} B`;
}

export function formatMb(mb: number) {
  if (mb >= 1024) return `${(mb / 1024).toFixed(1)} GB`;
  return `${Math.round(mb).toLocaleString()} MB`;
}

export function Badge({ children, tone = "accent" }: { children: ReactNode; tone?: Tone }) {
  return (
    <span className="mono inline-flex h-5 items-center rounded-control border px-2 text-label font-semibold uppercase tracking-[0.8px]" style={{ borderColor: toneAlpha(tone, 0.34), color: toneVar[tone], background: toneAlpha(tone, 0.08) }}>
      {children}
    </span>
  );
}

export type SmallButtonProps = {
  children: ReactNode;
  tone?: Tone;
  filled?: boolean;
} & Omit<ButtonHTMLAttributes<HTMLButtonElement>, "children" | "type">;

export function SmallButton({ children, tone = "accent", filled = false, disabled = false, onClick, ...buttonProps }: SmallButtonProps) {
  return (
    <button
      {...buttonProps}
      type="button"
      disabled={disabled}
      onClick={onClick}
      className="rounded-panel border px-3 py-1.5 text-ui font-semibold transition disabled:cursor-not-allowed disabled:opacity-50"
      style={{
        borderColor: toneAlpha(tone, 0.34),
        color: filled ? "var(--bg-base)" : toneVar[tone],
        background: filled ? toneVar[tone] : toneAlpha(tone, 0.08),
      }}
    >
      {children}
    </button>
  );
}

export function StatusDot({ tone = "green", pulse = false }: { tone?: Tone; pulse?: boolean }) {
  return <span className={`inline-block h-1.5 w-1.5 shrink-0 rounded-full ${pulse ? "animate-pulse" : ""}`} style={{ background: toneVar[tone], boxShadow: pulse ? `0 0 8px ${toneVar[tone]}` : undefined }} />;
}

export function SectionLabel({ children, tone = "accent" }: { children: ReactNode; tone?: Tone }) {
  return <span className="mono text-meta font-semibold uppercase tracking-[1.3px]" style={{ color: toneVar[tone] }}>{children}</span>;
}

export function Meter({ label, value, pct, tone = "gold" }: { label: string; value: string; pct: number; tone?: "gold" | "amber" | "red" | "muted" }) {
  return (
    <div>
      <div className="mono mb-1.5 flex items-center justify-between text-meta text-[var(--text-secondary)]">
        <span>{label}</span>
        <span>{value}</span>
      </div>
      <div className="h-1.5 rounded-full bg-[rgba(255,255,255,0.06)]">
        <div className="h-full rounded-full shadow-[0_0_8px_rgba(201,168,76,0.38)]" style={{ width: `${Math.max(0, Math.min(100, pct))}%`, background: toneVar[tone] }} />
      </div>
    </div>
  );
}

export function IconButton({ title, onClick, children }: { title: string; onClick: () => void; children: ReactNode }) {
  return (
    <button
      type="button"
      title={title}
      aria-label={title}
      onClick={onClick}
      className="flex h-6 w-6 items-center justify-center rounded-control border border-[var(--border)] bg-[rgba(28,28,32,0.6)] text-[var(--text-secondary)] hover:text-[var(--text-primary)]"
    >
      {children}
    </button>
  );
}
