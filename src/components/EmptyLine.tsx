import type { ReactNode } from "react";

/** The shared "nothing here" row every viewport surface falls back to. */
export function EmptyLine({ children }: { children: ReactNode }) {
  return (
    <div className="mono rounded-panel border border-[var(--glass-border)] bg-[rgba(16,16,18,0.36)] px-3 py-2 text-meta text-[var(--text-muted)]">
      {children}
    </div>
  );
}
