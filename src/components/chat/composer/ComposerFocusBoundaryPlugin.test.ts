import { expect, test } from "bun:test";
import {
  $createParagraphNode,
  $createTextNode,
  $getRoot,
  $getSelection,
  BLUR_COMMAND,
  createEditor,
} from "lexical";
import {
  registerComposerBlurSelectionReset,
  registerComposerOutsidePointerSelectionReset,
} from "./ComposerFocusBoundaryPlugin";

test("switching from a populated right composer to left retires right's selection, not its text", async () => {
  const right = createEditor();
  const left = createEditor();
  const unlistenRight = registerComposerBlurSelectionReset(right);
  const unlistenLeft = registerComposerBlurSelectionReset(left);
  right.update(
    () => {
      const root = $getRoot();
      const paragraph = $createParagraphNode();
      paragraph.append($createTextNode("hello"));
      root.append(paragraph);
      root.selectEnd();
    },
    { discrete: true },
  );
  right.getEditorState().read(() => {
    expect($getRoot().getTextContent()).toBe("hello");
    expect($getSelection()).not.toBeNull();
  });

  // This is the former failure path: the right side kept a stale selection
  // after its DOM focus moved to the left side.
  right.dispatchCommand(BLUR_COMMAND, { type: "blur" } as FocusEvent);
  await new Promise<void>((resolve) => queueMicrotask(resolve));
  right.getEditorState().read(() => {
    expect($getRoot().getTextContent()).toBe("hello");
    expect($getSelection()).toBeNull();
  });

  left.update(
    () => {
      const root = $getRoot();
      const paragraph = $createParagraphNode();
      paragraph.append($createTextNode("test"));
      root.append(paragraph);
      root.selectEnd();
    },
    { discrete: true },
  );
  left.getEditorState().read(() => {
    expect($getRoot().getTextContent()).toBe("test");
    expect($getSelection()).not.toBeNull();
  });
  right.getEditorState().read(() => expect($getSelection()).toBeNull());
  unlistenRight();
  unlistenLeft();
});

test("selecting chat text after typing an unsent draft retires composer selection without erasing the draft", async () => {
  const editor = createEditor();
  editor.update(() => {
    const root = $getRoot();
    const paragraph = $createParagraphNode();
    paragraph.append($createTextNode("unsent draft"));
    root.append(paragraph);
    root.selectEnd();
  }, { discrete: true });

  let pointerListener: ((event: { target: EventTarget }) => void) | null = null;
  const document = {
    addEventListener(_name: string, listener: EventListenerOrEventListenerObject) {
      pointerListener = listener as typeof pointerListener;
    },
    removeEventListener() { pointerListener = null; },
  };
  const composerTarget = { nodeType: 1 } as unknown as Node;
  const transcriptTarget = { nodeType: 1 } as unknown as Node;
  const form = { contains: (target: Node) => target === composerTarget };
  const root = {
    ownerDocument: document,
    closest: () => form,
  } as unknown as HTMLElement;
  const listenerEditor = {
    update: editor.update.bind(editor),
    registerRootListener(callback: (root: HTMLElement | null, old: HTMLElement | null) => void) {
      callback(root, null);
      return () => callback(null, root);
    },
  } as unknown as typeof editor;

  const stopListening = registerComposerOutsidePointerSelectionReset(listenerEditor);
  expect(pointerListener).not.toBeNull();
  // Clicking the editor's own background/controls must leave its selection alone.
  pointerListener!({ target: composerTarget as EventTarget });
  editor.getEditorState().read(() => expect($getSelection()).not.toBeNull());

  // A plain text message does not necessarily focus anything, so BLUR_COMMAND
  // isn't guaranteed; document pointerdown must retire the stale caret.
  pointerListener!({ target: transcriptTarget as EventTarget });
  await new Promise<void>((resolve) => queueMicrotask(resolve));
  editor.getEditorState().read(() => {
    expect($getSelection()).toBeNull();
    expect($getRoot().getTextContent()).toBe("unsent draft");
  });
  stopListening();
  expect(pointerListener).toBeNull();
});
