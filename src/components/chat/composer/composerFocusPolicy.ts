import { SKIP_DOM_SELECTION_TAG, SKIP_SELECTION_FOCUS_TAG } from "lexical";

/**
 * Lexical's DOM-selection reconciliation can call root.focus(). An external
 * draft synchronization is never an instruction to claim keyboard focus:
 * only a user click or an explicit editor.focus() may do that.
 *
 * On a focused editor, an explicit caret operation may update the DOM
 * selection, but must not call focus() again. A background editor must leave
 * the page-wide DOM selection entirely untouched, regardless of its text.
 */
export function composerDraftSyncTag(
  rootElement: HTMLElement | null,
  explicitCaret: number | null | undefined,
): typeof SKIP_DOM_SELECTION_TAG | typeof SKIP_SELECTION_FOCUS_TAG {
  const isFocused = Boolean(
    rootElement && rootElement.contains(rootElement.ownerDocument.activeElement),
  );
  return isFocused && explicitCaret != null
    ? SKIP_SELECTION_FOCUS_TAG
    : SKIP_DOM_SELECTION_TAG;
}

/** Clicking the composer's padding/background should move the caret into
 * that composer. Interactive descendants retain their own native focus and
 * click behavior. This is especially important when another pane has text. */
export function isComposerBackgroundTarget(target: Element): boolean {
  return !target.closest(
    'button, input, textarea, select, a, [contenteditable], [role="button"], [role="menuitem"]',
  );
}
