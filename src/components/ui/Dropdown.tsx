import { useEffect, useRef, useState } from "react";
import { AnimatePresence } from "framer-motion";
import { Check, ChevronDown } from "lucide-react";
import { cx as cxShared } from "../../lib/cn";
import { PopMotion } from "./PopMotion";

const cn = cxShared;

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
          "flex w-full min-w-[120px] items-center justify-between gap-2 rounded-panel border border-[var(--border)] bg-[rgba(16,16,18,0.55)] px-2.5 py-1.5 text-ui font-semibold text-[var(--text-primary)] outline-none transition focus:border-[rgba(var(--mode-accent-rgb),0.34)] disabled:opacity-50",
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
              "absolute left-0 top-[calc(100%+6px)] z-50 max-h-[320px] min-w-full w-max overflow-auto rounded-overlay border border-[var(--glass-border-hi)] bg-[rgba(16,16,18,0.92)] p-1.5 shadow-[0_18px_46px_rgba(0,0,0,0.48),0_0_0_1px_rgba(231,229,224,0.06)] backdrop-blur-[28px]",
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
                  "mono block w-full truncate rounded-surface px-3 py-2 text-left text-ui font-semibold text-[var(--text-primary)] transition hover:bg-[rgba(255,255,255,0.04)] disabled:opacity-50",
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

/** Multi-select sibling of Dropdown.
 *
 *  Deliberately a separate component rather than a `multiple` flag on Dropdown:
 *  Dropdown is used across the whole app and its value/onChange types are
 *  single-valued, so widening them would either weaken every existing call site
 *  or need a discriminated union at each one. The markup is copied so the two
 *  read identically; only the item role, the check mark, and staying open on
 *  click differ.
 *
 *  The menu does NOT close on selection -- the entire point is picking more than
 *  one, and closing after each pick would make a two-item selection take two
 *  trips through the trigger. */
export function MultiDropdown<T extends string = string>({
  values,
  options,
  onChange,
  className,
  triggerClassName,
  menuClassName,
  disabled,
  placeholder,
}: {
  values: T[];
  options: DropdownOption<T>[];
  onChange: (values: T[]) => void;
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

  // Label order follows `options`, not click order, so the trigger text is
  // stable for a given set rather than depending on how it was assembled.
  const summary = options.filter((opt) => values.includes(opt.value)).map((opt) => opt.label).join(", ");

  return (
    <div ref={rootRef} className={cn("relative inline-block", className)}>
      <button
        type="button"
        disabled={disabled}
        onClick={() => setOpen((v) => !v)}
        className={cn(
          "flex w-full min-w-[120px] items-center justify-between gap-2 rounded-panel border border-[var(--border)] bg-[rgba(16,16,18,0.55)] px-2.5 py-1.5 text-ui font-semibold text-[var(--text-primary)] outline-none transition focus:border-[rgba(var(--mode-accent-rgb),0.34)] disabled:opacity-50",
          open && "border-[rgba(var(--mode-accent-rgb),0.34)]",
          triggerClassName,
        )}
      >
        <span className="mono truncate">{summary || placeholder || "None"}</span>
        <ChevronDown size={12} className="shrink-0 text-[var(--text-muted)]" />
      </button>
      <AnimatePresence>
        {open && (
          <PopMotion
            className={cn(
              "absolute left-0 top-[calc(100%+6px)] z-50 max-h-[320px] min-w-full w-max overflow-auto rounded-overlay border border-[var(--glass-border-hi)] bg-[rgba(16,16,18,0.92)] p-1.5 shadow-[0_18px_46px_rgba(0,0,0,0.48),0_0_0_1px_rgba(231,229,224,0.06)] backdrop-blur-[28px]",
              menuClassName,
            )}
          >
            {options.map((opt) => {
              const checked = values.includes(opt.value);
              return (
                <button
                  key={opt.value}
                  type="button"
                  role="menuitemcheckbox"
                  aria-checked={checked}
                  disabled={opt.disabled}
                  onClick={() =>
                    onChange(checked ? values.filter((v) => v !== opt.value) : [...values, opt.value])
                  }
                  className={cn(
                    "mono flex w-full items-center gap-2 truncate rounded-surface px-3 py-2 text-left text-ui font-semibold text-[var(--text-primary)] transition hover:bg-[rgba(255,255,255,0.04)] disabled:opacity-50",
                    checked && "bg-[rgba(255,255,255,0.045)]",
                  )}
                >
                  <Check
                    size={12}
                    className={cn("shrink-0", checked ? "text-[var(--mode-accent)]" : "opacity-0")}
                  />
                  <span className="truncate">{opt.label}</span>
                </button>
              );
            })}
          </PopMotion>
        )}
      </AnimatePresence>
    </div>
  );
}
