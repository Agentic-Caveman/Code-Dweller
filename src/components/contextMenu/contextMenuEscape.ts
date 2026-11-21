/** The topmost context menu owns Escape. Don't let the same key also dismiss
 * an underlying code modal, permission dialog, or other overlay. */
export function consumeContextMenuEscape(event: Pick<KeyboardEvent, "key" | "preventDefault" | "stopImmediatePropagation">): boolean {
  if (event.key !== "Escape") return false;
  event.preventDefault();
  event.stopImmediatePropagation();
  return true;
}
