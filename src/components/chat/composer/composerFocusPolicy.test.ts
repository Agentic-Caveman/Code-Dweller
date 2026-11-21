import { describe, expect, test } from "bun:test";
import { SKIP_DOM_SELECTION_TAG, SKIP_SELECTION_FOCUS_TAG } from "lexical";
import { composerDraftSyncTag, isComposerBackgroundTarget } from "./composerFocusPolicy";

describe("two-pane composer focus ownership", () => {
  const rightComposer = {} as Element;
  const leftComposer = {} as Element;
  function pane(activeElement: Element | null, ownEditor: Element) {
    return {
      ownerDocument: { activeElement },
      contains: (element: Element | null) => element === ownEditor,
    } as unknown as HTMLElement;
  }

  test("typing in the right pane cannot let left's saved draft reclaim focus", () => {
    expect(composerDraftSyncTag(pane(rightComposer, leftComposer), null))
      .toBe(SKIP_DOM_SELECTION_TAG);
    expect(composerDraftSyncTag(pane(rightComposer, leftComposer), 5))
      .toBe(SKIP_DOM_SELECTION_TAG);
  });

  test("clicking the empty left pane prevents populated right from reclaiming focus", () => {
    expect(composerDraftSyncTag(pane(leftComposer, rightComposer), null))
      .toBe(SKIP_DOM_SELECTION_TAG);
    expect(composerDraftSyncTag(pane(leftComposer, rightComposer), 12))
      .toBe(SKIP_DOM_SELECTION_TAG);
  });

  test("passive sync of even the currently focused editor never forces a refocus", () => {
    expect(composerDraftSyncTag(pane(leftComposer, leftComposer), null))
      .toBe(SKIP_DOM_SELECTION_TAG);
  });

  test("explicit caret placement still works in the currently focused pane", () => {
    expect(composerDraftSyncTag(pane(rightComposer, rightComposer), 0))
      .toBe(SKIP_SELECTION_FOCUS_TAG);
    expect(composerDraftSyncTag(pane(rightComposer, rightComposer), 9))
      .toBe(SKIP_SELECTION_FOCUS_TAG);
  });

  test("initialization and remount never request DOM focus", () => {
    expect(composerDraftSyncTag(null, null)).toBe(SKIP_DOM_SELECTION_TAG);
  });

  test("composer background receives focus, but buttons and editor clicks retain native behavior", () => {
    const background = { closest: () => null } as unknown as Element;
    const button = { closest: () => ({ tagName: "BUTTON" }) } as unknown as Element;
    const contentEditable = { closest: () => ({ contentEditable: "true" }) } as unknown as Element;
    expect(isComposerBackgroundTarget(background)).toBe(true);
    expect(isComposerBackgroundTarget(button)).toBe(false);
    expect(isComposerBackgroundTarget(contentEditable)).toBe(false);
  });
});
