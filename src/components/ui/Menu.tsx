import type { HTMLAttributes, ReactNode } from "react";

export function Menu({
  children,
  className = "",
  ...props
}: {
  children: ReactNode;
} & HTMLAttributes<HTMLDivElement>) {
  return (
    <div
      {...props}
      className={[
        "rounded-[var(--r-md)] border border-[var(--glass-border-hi)] bg-[var(--glass-bg-strong)] shadow-[0_18px_42px_rgba(0,0,0,0.42)] backdrop-blur-[24px]",
        className,
      ]
        .filter(Boolean)
        .join(" ")}
    >
      {children}
    </div>
  );
}
