/**
 * A pointer outside the sessions drawer dismisses it, except for the Chat rail
 * button: that button already toggles the drawer itself. Handling it twice
 * would close on pointerdown and reopen on click.
 */
export function shouldDismissSessionsDrawerPointer(
  target: Element,
  drawer: Element | null,
): boolean {
  return drawer !== null
    && !drawer.contains(target)
    && target.closest("[data-chat-drawer-toggle]") === null;
}
