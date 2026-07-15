import type { ButtonHTMLAttributes, ReactNode } from "react";
import { toneAlpha, toneVar, type Tone } from "./tones";

export type ButtonVariant = "primary" | "ghost" | "danger";
export type ButtonSize = "sm" | "md";

export function Button({
  children,
  variant = "ghost",
  size = "sm",
  tone = "accent",
  className = "",
  style,
  ...props
}: {
  children: ReactNode;
  variant?: ButtonVariant;
  size?: ButtonSize;
  tone?: Tone;
} & ButtonHTMLAttributes<HTMLButtonElement>) {
  const resolvedTone = variant === "danger" ? "red" : tone;
  const filled = variant === "primary";
  const classes = [
    "inline-flex items-center justify-center gap-1.5 rounded-[var(--r-sm)] border font-semibold transition disabled:cursor-not-allowed disabled:opacity-50",
    size === "md" ? "h-9 px-3 text-[var(--font-ui)]" : "px-3 py-1.5 text-[var(--font-ui)]",
    className,
  ]
    .filter(Boolean)
    .join(" ");
  return (
    <button
      {...props}
      className={classes}
      style={{
        borderColor: filled ? toneVar[resolvedTone] : toneAlpha(resolvedTone, 0.33),
        background: filled ? toneVar[resolvedTone] : toneAlpha(resolvedTone, 0.08),
        color: filled ? "var(--bg-base)" : toneVar[resolvedTone],
        ...style,
      }}
    >
      {children}
    </button>
  );
}
