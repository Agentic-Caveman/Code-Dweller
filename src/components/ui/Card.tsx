import type { HTMLAttributes, ReactNode } from "react";

export function Card({
  children,
  className = "",
  danger = false,
  ...props
}: { children: ReactNode; danger?: boolean } & HTMLAttributes<HTMLElement>) {
  return (
    <section
      {...props}
      className={`rounded-[var(--r-md)] border ${className}`}
      style={{
        background: danger ? "rgba(217,85,85,0.03)" : "var(--glass-bg-faint)",
        borderColor: danger ? "rgba(217,85,85,0.19)" : "var(--glass-border)",
        ...props.style,
      }}
    >
      {children}
    </section>
  );
}
