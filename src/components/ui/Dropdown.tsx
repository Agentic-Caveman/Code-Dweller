import { useEffect, useRef, useState } from "react";
import { AnimatePresence } from "framer-motion";
import { ChevronDown } from "lucide-react";
import clsx, { type ClassValue } from "clsx";
import { twMerge } from "tailwind-merge";
import { PopMotion } from "./PopMotion";

const cn = (...inputs: ClassValue[]) => twMerge(clsx(inputs));

export interface DropdownOption<T extends string = string> {
  value: T;
  label: string;
  disabled?: boolean;
}

export function Dropdown<T extends string = string>({
  value,
  options,
  onChange,
  className,
  triggerClassName,
  menuClassName,
  disabled,
  placeholder,
}: {
  value: T;
  options: DropdownOption<T>[];
  onChange: (value: T) => void;
  className?: string;
  triggerClassName?: string;
  menuClassName?: string;
  disabled?: boolean;
  placeholder?: string;
}) {
  const [open, setOpen] = useState(false);
  const rootRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    if (!open) return;
    const onDocDown = (event: MouseEvent) => {
      if (rootRef.current && !rootRef.current.contains(event.target as Node)) setOpen(false);
    };
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") setOpen(false);
    };
    document.addEventListener("mousedown", onDocDown);
    document.addEventListener("keydown", onKeyDown);
    return () => {
      document.removeEventListener("mousedown", onDocDown);
      document.removeEventListener("keydown", onKeyDown);
    };
  }, [open]);

  const selected = options.find((opt) => opt.value === value);

  return (
    <div ref={rootRef} className={cn("relative inline-block", className)}>
      <button
        type="button"
        disabled={disabled}
        onClick={() => setOpen((v) => !v)}
        className={cn(
          "flex w-full min-w-[120px] items-center justify-between gap-2 rounded-[7px] border border-[var(--border)] bg-[rgba(16,16,18,0.55)] px-2.5 py-1.5 text-[11px] font-semibold text-[var(--text-primary)] outline-none transition focus:border-[rgba(var(--mode-accent-rgb),0.34)] disabled:opacity-50",
          open && "border-[rgba(var(--mode-accent-rgb),0.34)]",
          triggerClassName,
        )}
      >
        <span className="mono truncate">{selected?.label ?? placeholder ?? value}</span>
        <ChevronDown size={12} className="shrink-0 text-[var(--text-muted)]" />
      </button>
      <AnimatePresence>
        {open && (
          <PopMotion
            className={cn(
              "absolute left-0 top-[calc(100%+6px)] z-50 max-h-[320px] min-w-full w-max overflow-auto rounded-[14px] border border-[var(--glass-border-hi)] bg-[rgba(16,16,18,0.92)] p-1.5 shadow-[0_18px_46px_rgba(0,0,0,0.48),0_0_0_1px_rgba(231,229,224,0.06)] backdrop-blur-[28px]",
              menuClassName,
            )}
          >
            {options.map((opt) => (
              <button
                key={opt.value}
                type="button"
                role="menuitemradio"
                aria-checked={opt.value === value}
                disabled={opt.disabled}
                onClick={() => {
                  onChange(opt.value);
                  setOpen(false);
                }}
                className={cn(
                  "mono block w-full truncate rounded-[10px] px-3 py-2 text-left text-[11px] font-semibold text-[var(--text-primary)] transition hover:bg-[rgba(255,255,255,0.04)] disabled:opacity-50",
                  opt.value === value && "bg-[rgba(255,255,255,0.045)]",
                )}
              >
                {opt.label}
              </button>
            ))}
          </PopMotion>
        )}
      </AnimatePresence>
    </div>
  );
}
