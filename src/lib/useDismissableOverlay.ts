import { useEffect, useRef } from "react";

/**
 * Dismiss a centered modal overlay by clicking its backdrop or pressing Escape.
 *
 * The returned ref must go on the full-screen overlay element — the
 * `fixed inset-0` layer, not the modal panel inside it. A click counts as "on
 * the backdrop" only when it lands exactly on that overlay element, so clicks on
 * the panel and anything inside it never dismiss. That one check replaces the
 * two hand-rolled patterns this codebase used to carry per modal: a backdrop
 * `onClick` plus an inner `stopPropagation`, or a backdrop `onClick` comparing
 * `event.target === event.currentTarget`.
 *
 * `onDismiss` is whatever "close" means for the caller — `onClose`, `onCancel`,
 * or for a confirmation whose safe default is to refuse, the deny path. A
 * dismissal is therefore always the safe, non-destructive action, never the
 * destructive one.
 *
 * Options:
 * - `dismissOnOutsideClick` / `dismissOnEscape` (both default true): flip one
 *   off to require an explicit button instead. Decision gates that must be
 *   answered by a conscious choice — the model-change gate, and the FAFO and
 *   permission allow/deny prompts — set both false and are deliberately left
 *   button-only; a dismissal there would be a guess, and these hooks are the
 *   one place that policy is spelled out.
 * - `disabled` (default false): suspend all dismissal while a guarded action is
 *   in flight (a pending save, a running delete) so a stray click or Escape
 *   cannot tear the modal down mid-operation.
 */
export function useDismissableOverlay<T extends HTMLElement>(
  isOpen: boolean,
  onDismiss: () => void,
  options?: {
    dismissOnOutsideClick?: boolean;
    dismissOnEscape?: boolean;
    disabled?: boolean;
  },
) {
  const dismissOnOutsideClick = options?.dismissOnOutsideClick ?? true;
  const dismissOnEscape = options?.dismissOnEscape ?? true;
  const disabled = options?.disabled ?? false;
  const ref = useRef<T | null>(null);
  useEffect(() => {
    if (!isOpen || disabled) return;
    const onClick = (event: MouseEvent) => {
      if (!dismissOnOutsideClick) return;
      const target = event.target as T | null;
      if (target && ref.current && target === ref.current) onDismiss();
    };
    const onKey = (event: globalThis.KeyboardEvent) => {
      if (!dismissOnEscape) return;
      if (event.key === "Escape") onDismiss();
    };
    document.addEventListener("click", onClick, true);
    document.addEventListener("keydown", onKey);
    return () => {
      document.removeEventListener("click", onClick, true);
      document.removeEventListener("keydown", onKey);
    };
  }, [isOpen, disabled, dismissOnOutsideClick, dismissOnEscape, onDismiss]);
  return ref;
}
