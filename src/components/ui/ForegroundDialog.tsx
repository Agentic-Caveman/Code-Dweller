import { useLayoutEffect, useRef, type ReactNode } from "react";
import { createPortal } from "react-dom";

/** This browser API, not a z-index, makes a dialog win over adjacent panes. */
export function openForegroundDialog(dialog: Pick<HTMLDialogElement, "open" | "showModal" | "close">): () => void {
  dialog.showModal();
  return () => {
    if (dialog.open) dialog.close();
  };
}

/**
 * Blocking, window-centered modal. Browser top-layer placement beats every
 * chat pane's stacking context, native popup, and composer z-index. A plain
 * fixed div (even with a huge z-index) cannot provide that guarantee.
 */
export function ForegroundDialog({
  children,
  onClose,
  className,
  dismissOnBackdrop = true,
  ariaLabel,
}: {
  children: ReactNode;
  onClose: () => void;
  className: string;
  dismissOnBackdrop?: boolean;
  ariaLabel: string;
}) {
  const dialogRef = useRef<HTMLDialogElement>(null);
  useLayoutEffect(() => {
    const dialog = dialogRef.current;
    if (!dialog) return;
    return openForegroundDialog(dialog);
  }, []);

  if (typeof document === "undefined") return null;
  return createPortal(
    <dialog
      ref={dialogRef}
      aria-label={ariaLabel}
      aria-modal="true"
      onCancel={(event) => {
        event.preventDefault();
        onClose();
      }}
      onClick={(event) => {
        if (dismissOnBackdrop && event.target === event.currentTarget) onClose();
      }}
      className={`fixed inset-0 m-auto max-h-[calc(100dvh-32px)] max-w-[calc(100vw-32px)] overflow-hidden border border-[var(--glass-border-hi)] bg-[rgba(16,16,18,0.98)] text-[var(--text-primary)] shadow-[0_24px_64px_rgba(0,0,0,0.55)] backdrop:bg-[rgba(11,11,13,0.72)] backdrop:backdrop-blur-[6px] ${className}`}
    >
      {children}
    </dialog>,
    document.body,
  );
}
