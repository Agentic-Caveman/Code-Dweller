import { useEffect } from "react";
import { useLexicalComposerContext } from "@lexical/react/LexicalComposerContext";
import {
  $getSelection,
  $setSelection,
  BLUR_COMMAND,
  COMMAND_PRIORITY_LOW,
  SKIP_DOM_SELECTION_TAG,
  type LexicalEditor,
} from "lexical";

/**
 * Lexical keeps its selection after focus moves away. That stale selection
 * lets subsequent draft/transform updates reclaim focus and overwrite the
 * selection someone is making in the chat transcript. A plain text click may
 * not fire BLUR_COMMAND at all: clear the selection on outside pointerdown too.
 * The draft's text is untouched; a real composer click creates a new selection.
 */
function retireComposerSelection(editor: LexicalEditor) {
  editor.update(
    () => {
      if ($getSelection() !== null) $setSelection(null);
    },
    { tag: SKIP_DOM_SELECTION_TAG },
  );
}

export function registerComposerBlurSelectionReset(editor: LexicalEditor): () => void {
  return editor.registerCommand(
    BLUR_COMMAND,
    () => {
      retireComposerSelection(editor);
      return false;
    },
    COMMAND_PRIORITY_LOW,
  );
}

/** Ignore pointer presses inside this composer's form, including its controls. */
export function pointerIsOutsideComposer(root: HTMLElement | null, target: EventTarget | null): boolean {
  if (!root || !target || typeof (target as Node).nodeType !== "number") return false;
  const composer = root.closest("[data-chat-bubble]") ?? root;
  return !composer.contains(target as Node);
}

export function registerComposerOutsidePointerSelectionReset(editor: LexicalEditor): () => void {
  let root: HTMLElement | null = null;
  const onPointerDown = (event: PointerEvent) => {
    if (pointerIsOutsideComposer(root, event.target)) retireComposerSelection(editor);
  };
  return editor.registerRootListener((nextRoot, previousRoot) => {
    previousRoot?.ownerDocument.removeEventListener("pointerdown", onPointerDown, true);
    root = nextRoot;
    nextRoot?.ownerDocument.addEventListener("pointerdown", onPointerDown, true);
  });
}

export function ComposerFocusBoundaryPlugin() {
  const [editor] = useLexicalComposerContext();
  useEffect(() => {
    const unsubscribeBlur = registerComposerBlurSelectionReset(editor);
    const unsubscribePointer = registerComposerOutsidePointerSelectionReset(editor);
    return () => {
      unsubscribePointer();
      unsubscribeBlur();
    };
  }, [editor]);
  return null;
}
