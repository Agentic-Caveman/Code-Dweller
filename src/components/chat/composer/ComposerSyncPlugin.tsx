import { useEffect, useRef } from "react";
import { useLexicalComposerContext } from "@lexical/react/LexicalComposerContext";
import {
  $getRoot,
  $createParagraphNode,
  $createTextNode,
  $createLineBreakNode,
} from "lexical";
import { setPlainTextCaret } from "./composerSelection";

export interface ComposerSyncPluginProps {
  value: string;
  targetCaret?: number | null;
  onClearTargetCaret?: () => void;
}

/**
 * Synchronizes the Lexical editor with canonical external `draft: string` state.
 * Reconstructs multiline drafts using `$createLineBreakNode()` so line breaks (`\n`)
 * are preserved exactly across history recall, failed-send restoration, voice transcription,
 * slash staging, and @-mention insertion.
 */
export function ComposerSyncPlugin({
  value,
  targetCaret,
  onClearTargetCaret,
}: ComposerSyncPluginProps) {
  const [editor] = useLexicalComposerContext();
  const isUpdatingRef = useRef(false);

  useEffect(() => {
    if (isUpdatingRef.current) return;

    editor.getEditorState().read(() => {
      const currentText = $getRoot().getTextContent();
      if (currentText === value && targetCaret == null) {
        return;
      }

      editor.update(
        () => {
          isUpdatingRef.current = true;
          const root = $getRoot();

          if (currentText !== value) {
            root.clear();
            const paragraph = $createParagraphNode();
            if (value.length > 0) {
              const lines = value.split("\n");
              lines.forEach((line, index) => {
                if (line.length > 0) {
                  paragraph.append($createTextNode(line));
                }
                if (index < lines.length - 1) {
                  paragraph.append($createLineBreakNode());
                }
              });
            }
            root.append(paragraph);
          }

          if (targetCaret != null) {
            setPlainTextCaret(root, targetCaret);
            onClearTargetCaret?.();
          }
        },
        {
          onUpdate() {
            isUpdatingRef.current = false;
          },
        },
      );
    });
  }, [editor, value, targetCaret, onClearTargetCaret]);

  return null;
}
