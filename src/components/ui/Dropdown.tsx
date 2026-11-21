import { useEffect, useId, useRef, useState, type KeyboardEvent as ReactKeyboardEvent } from "react";
import { AnimatePresence } from "framer-motion";
import { Check, ChevronDown } from "lucide-react";
import { cx as cxShared } from "../../lib/cn";
import { PopMotion } from "./PopMotion";

const cn = cxShared;

function firstEnabledIndex(options: readonly DropdownOption[]): number {
  return options.findIndex((option) => !option.disabled);
}

function lastEnabledIndex(options: readonly DropdownOption[]): number {
  for (let index = options.length - 1; index >= 0; index -= 1) {
    if (!options[index]?.disabled) return index;
  }
  return -1;
}

function adjacentEnabledIndex(options: readonly DropdownOption[], current: number, direction: 1 | -1): number {
  for (let offset = 1; offset <= options.length; offset += 1) {
    const index = current + offset * direction;
    if (index < 0 || index >= options.length) break;
    if (!options[index]?.disabled) return index;
  }
  return current;
}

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
  ariaLabel,
}: {
  value: T;
  options: DropdownOption<T>[];
  onChange: (value: T) => void;
  className?: string;
  triggerClassName?: string;
  menuClassName?: string;
  disabled?: boolean;
  placeholder?: string;
  ariaLabel?: string;
}) {
  const [open, setOpen] = useState(false);
  const rootRef = useRef<HTMLDivElement>(null);
  const triggerRef = useRef<HTMLButtonElement>(null);
  const optionRefs = useRef<Array<HTMLButtonElement | null>>([]);
  const pendingFocusIndex = useRef<number | null>(null);
  const listboxId = useId();

  useEffect(() => {
    if (!open) return;
    const onDocDown = (event: MouseEvent) => {
      if (rootRef.current && !rootRef.current.contains(event.target as Node)) setOpen(false);
    };
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        setOpen(false);
        triggerRef.current?.focus();
      }
    };
    document.addEventListener("mousedown", onDocDown);
    document.addEventListener("keydown", onKeyDown);
    return () => {
      document.removeEventListener("mousedown", onDocDown);
      document.removeEventListener("keydown", onKeyDown);
    };
  }, [open]);

  useEffect(() => {
    if (!open || pendingFocusIndex.current == null) return;
    optionRefs.current[pendingFocusIndex.current]?.focus();
    pendingFocusIndex.current = null;
  }, [open, options]);

  const selected = options.find((opt) => opt.value === value);
  const selectedIndex = options.findIndex((option) => option.value === value && !option.disabled);

  const openAt = (index: number) => {
    if (index < 0) return;
    pendingFocusIndex.current = index;
    setOpen(true);
  };

  const handleTriggerKeyDown = (event: ReactKeyboardEvent<HTMLButtonElement>) => {
    let index = -1;
    if (event.key === "ArrowDown") index = selectedIndex >= 0 ? selectedIndex : firstEnabledIndex(options);
    else if (event.key === "ArrowUp") index = selectedIndex >= 0 ? selectedIndex : lastEnabledIndex(options);
    else if (event.key === "Home") index = firstEnabledIndex(options);
    else if (event.key === "End") index = lastEnabledIndex(options);
    else return;
    event.preventDefault();
    openAt(index);
  };

  const handleOptionKeyDown = (index: number, event: ReactKeyboardEvent<HTMLButtonElement>) => {
    let target = index;
    if (event.key === "ArrowDown") target = adjacentEnabledIndex(options, index, 1);
    else if (event.key === "ArrowUp") target = adjacentEnabledIndex(options, index, -1);
    else if (event.key === "Home") target = firstEnabledIndex(options);
    else if (event.key === "End") target = lastEnabledIndex(options);
    else if (event.key === "Escape") {
      event.preventDefault();
      event.stopPropagation();
      setOpen(false);
      triggerRef.current?.focus();
      return;
    } else return;
    event.preventDefault();
    if (target >= 0) optionRefs.current[target]?.focus();
  };

  return (
    <div ref={rootRef} className={cn("relative inline-block", className)}>
      <button
        ref={triggerRef}
        type="button"
        aria-label={ariaLabel}
        disabled={disabled}
        onClick={() => setOpen((v) => !v)}
        onKeyDown={handleTriggerKeyDown}
        aria-expanded={open}
        aria-haspopup="listbox"
        aria-controls={listboxId}
        className={cn(
          "flex w-full min-w-[120px] items-center justify-between gap-2 rounded-panel border border-[var(--border)] bg-[rgba(16,16,18,0.55)] px-2.5 py-1.5 text-ui font-semibold text-[var(--text-primary)] outline-none transition focus:border-[rgba(var(--mode-accent-rgb),0.34)] focus-visible:ring-2 focus-visible:ring-[rgba(var(--mode-accent-rgb),0.45)] disabled:opacity-50",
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
            id={listboxId}
            role="listbox"
            className={cn(
              "absolute left-0 top-[calc(100%+6px)] z-50 max-h-[320px] min-w-full w-max overflow-auto rounded-overlay border border-[var(--glass-border-hi)] bg-[rgba(16,16,18,0.92)] p-1.5 shadow-[0_18px_46px_rgba(0,0,0,0.48),0_0_0_1px_rgba(231,229,224,0.06)] backdrop-blur-[28px]",
              menuClassName,
            )}
          >
            {options.map((opt, index) => (
              <button
                key={opt.value}
                ref={(node) => { optionRefs.current[index] = node; }}
                type="button"
                role="option"
                aria-selected={opt.value === value}
                disabled={opt.disabled}
                onKeyDown={(event) => handleOptionKeyDown(index, event)}
                onClick={() => {
                  onChange(opt.value);
                  setOpen(false);
                  triggerRef.current?.focus();
                }}
                className={cn(
                  "mono block w-full truncate rounded-surface px-3 py-2 text-left text-ui font-semibold text-[var(--text-primary)] outline-none transition hover:bg-[rgba(255,255,255,0.04)] focus-visible:bg-[rgba(255,255,255,0.06)] focus-visible:ring-1 focus-visible:ring-[rgba(var(--mode-accent-rgb),0.5)] disabled:opacity-50",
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
  const triggerRef = useRef<HTMLButtonElement>(null);
  const optionRefs = useRef<Array<HTMLButtonElement | null>>([]);
  const pendingFocusIndex = useRef<number | null>(null);
  const listboxId = useId();

  useEffect(() => {
    if (!open) return;
    const onDocDown = (event: MouseEvent) => {
      if (rootRef.current && !rootRef.current.contains(event.target as Node)) setOpen(false);
    };
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        setOpen(false);
        triggerRef.current?.focus();
      }
    };
    document.addEventListener("mousedown", onDocDown);
    document.addEventListener("keydown", onKeyDown);
    return () => {
      document.removeEventListener("mousedown", onDocDown);
      document.removeEventListener("keydown", onKeyDown);
    };
  }, [open]);

  useEffect(() => {
    if (!open || pendingFocusIndex.current == null) return;
    optionRefs.current[pendingFocusIndex.current]?.focus();
    pendingFocusIndex.current = null;
  }, [open, options]);

  // Label order follows `options`, not click order, so the trigger text is
  // stable for a given set rather than depending on how it was assembled.
  const summary = options.filter((opt) => values.includes(opt.value)).map((opt) => opt.label).join(", ");
  const selectedIndex = options.findIndex((option) => values.includes(option.value) && !option.disabled);

  const openAt = (index: number) => {
    if (index < 0) return;
    pendingFocusIndex.current = index;
    setOpen(true);
  };

  const handleTriggerKeyDown = (event: ReactKeyboardEvent<HTMLButtonElement>) => {
    let index = -1;
    if (event.key === "ArrowDown") index = selectedIndex >= 0 ? selectedIndex : firstEnabledIndex(options);
    else if (event.key === "ArrowUp") index = selectedIndex >= 0 ? selectedIndex : lastEnabledIndex(options);
    else if (event.key === "Home") index = firstEnabledIndex(options);
    else if (event.key === "End") index = lastEnabledIndex(options);
    else return;
    event.preventDefault();
    openAt(index);
  };

  const handleOptionKeyDown = (index: number, event: ReactKeyboardEvent<HTMLButtonElement>) => {
    let target = index;
    if (event.key === "ArrowDown") target = adjacentEnabledIndex(options, index, 1);
    else if (event.key === "ArrowUp") target = adjacentEnabledIndex(options, index, -1);
    else if (event.key === "Home") target = firstEnabledIndex(options);
    else if (event.key === "End") target = lastEnabledIndex(options);
    else if (event.key === "Escape") {
      event.preventDefault();
      event.stopPropagation();
      setOpen(false);
      triggerRef.current?.focus();
      return;
    } else return;
    event.preventDefault();
    if (target >= 0) optionRefs.current[target]?.focus();
  };

  return (
    <div ref={rootRef} className={cn("relative inline-block", className)}>
      <button
        ref={triggerRef}
        type="button"
        disabled={disabled}
        onClick={() => setOpen((v) => !v)}
        onKeyDown={handleTriggerKeyDown}
        aria-expanded={open}
        aria-haspopup="listbox"
        aria-controls={listboxId}
        className={cn(
          "flex w-full min-w-[120px] items-center justify-between gap-2 rounded-panel border border-[var(--border)] bg-[rgba(16,16,18,0.55)] px-2.5 py-1.5 text-ui font-semibold text-[var(--text-primary)] outline-none transition focus:border-[rgba(var(--mode-accent-rgb),0.34)] focus-visible:ring-2 focus-visible:ring-[rgba(var(--mode-accent-rgb),0.45)] disabled:opacity-50",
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
            id={listboxId}
            role="listbox"
            aria-multiselectable="true"
            className={cn(
              "absolute left-0 top-[calc(100%+6px)] z-50 max-h-[320px] min-w-full w-max overflow-auto rounded-overlay border border-[var(--glass-border-hi)] bg-[rgba(16,16,18,0.92)] p-1.5 shadow-[0_18px_46px_rgba(0,0,0,0.48),0_0_0_1px_rgba(231,229,224,0.06)] backdrop-blur-[28px]",
              menuClassName,
            )}
          >
            {options.map((opt, index) => {
              const checked = values.includes(opt.value);
              return (
                <button
                  key={opt.value}
                  ref={(node) => { optionRefs.current[index] = node; }}
                  type="button"
                  role="option"
                  aria-selected={checked}
                  disabled={opt.disabled}
                  onKeyDown={(event) => handleOptionKeyDown(index, event)}
                  onClick={() =>
                    onChange(checked ? values.filter((v) => v !== opt.value) : [...values, opt.value])
                  }
                  className={cn(
                    "mono flex w-full items-center gap-2 truncate rounded-surface px-3 py-2 text-left text-ui font-semibold text-[var(--text-primary)] outline-none transition hover:bg-[rgba(255,255,255,0.04)] focus-visible:bg-[rgba(255,255,255,0.06)] focus-visible:ring-1 focus-visible:ring-[rgba(var(--mode-accent-rgb),0.5)] disabled:opacity-50",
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
