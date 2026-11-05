import { useEffect, useRef } from "react";

/// Close a floating menu/popover when the user clicks outside it or presses
/// Escape. The returned ref must wrap a container that includes BOTH the trigger
/// and the menu so toggling the trigger is treated as "inside". `ignoreSelector`
/// lets an external trigger (rendered outside the ref) be excluded from the
/// outside-click test. Deliberately NOT used for permission allow/deny prompts
/// or the FAFO confirmation, which must only close via an explicit choice.
export function useDismissableMenu<T extends HTMLElement>(
  isOpen: boolean,
  onClose: () => void,
  ignoreSelector?: string,
) {
  const ref = useRef<T | null>(null);
  useEffect(() => {
    if (!isOpen) return;
    const onPointerDown = (event: PointerEvent) => {
      const target = event.target as HTMLElement | null;
      if (!target) return;
      if (ignoreSelector && target.closest(ignoreSelector)) return;
      const node = ref.current;
      if (node && !node.contains(target)) onClose();
    };
    const onKey = (event: globalThis.KeyboardEvent) => {
      if (event.key === "Escape") onClose();
    };
    document.addEventListener("pointerdown", onPointerDown, true);
    document.addEventListener("keydown", onKey);
    return () => {
      document.removeEventListener("pointerdown", onPointerDown, true);
      document.removeEventListener("keydown", onKey);
    };
  }, [isOpen, onClose, ignoreSelector]);
  return ref;
}
