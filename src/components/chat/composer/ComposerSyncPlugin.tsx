import { useEffect, useRef } from "react";
import { useLexicalComposerContext } from "@lexical/react/LexicalComposerContext";
import {
  $getRoot,
  $createParagraphNode,
  $createTextNode,
  $createLineBreakNode,
  $isElementNode,
  $isLineBreakNode,
  $isTextNode,
  type LexicalNode,
} from "lexical";
import { setPlainTextCaret } from "./composerSelection";
import { composerDraftSyncTag } from "./composerFocusPolicy";
import { ExtensionInvocationNode } from "./ExtensionInvocationNode";
import type { StagedExtensionReference } from "../../../stores/extensionsStore";

export interface ComposerSyncPluginProps {
  value: string;
  stagedInvocations?: StagedExtensionReference[];
  targetCaret?: number | null;
  onClearTargetCaret?: () => void;
}

function collectInvocations(): StagedExtensionReference[] {
  const references: StagedExtensionReference[] = [];
  let offset = 0;
  const visit = (node: LexicalNode) => {
    if (node instanceof ExtensionInvocationNode) {
      references.push(node.referenceAt(offset));
      offset += node.getTextContent().length;
    } else if ($isTextNode(node)) {
      offset += node.getTextContent().length;
    } else if ($isLineBreakNode(node)) {
      offset += 1;
    } else if ($isElementNode(node)) {
      for (const child of node.getChildren()) visit(child);
    }
  };
  visit($getRoot());
  return references;
}

function sameInvocations(left: StagedExtensionReference[], right: StagedExtensionReference[]) {
  return left.length === right.length && left.every((entry, index) => {
    const other = right[index];
    return other && entry.id === other.id && entry.kind === other.kind &&
      entry.tokenText === other.tokenText && entry.digest === other.digest &&
      entry.registryRevision === other.registryRevision && entry.invocationId === other.invocationId &&
      entry.start === other.start && entry.end === other.end;
  });
}

function appendLine(
  paragraph: ReturnType<typeof $createParagraphNode>,
  line: string,
  lineStart: number,
  staged: StagedExtensionReference[],
) {
  let cursor = 0;
  for (const reference of staged) {
    const localStart = reference.start - lineStart;
    const localEnd = reference.end - lineStart;
    if (localStart < cursor || localStart < 0 || localEnd > line.length ||
      line.slice(localStart, localEnd) !== reference.tokenText) continue;
    if (localStart > cursor) paragraph.append($createTextNode(line.slice(cursor, localStart)));
    const { start: _start, end: _end, ...identity } = reference;
    paragraph.append(new ExtensionInvocationNode(identity));
    cursor = localEnd;
  }
  if (cursor < line.length) paragraph.append($createTextNode(line.slice(cursor)));
}

/**
 * Synchronizes the Lexical editor with canonical external `draft: string` state.
 * Reconstructs multiline drafts using `$createLineBreakNode()` so line breaks (`\n`)
 * are preserved exactly across history recall, failed-send restoration, voice transcription,
 * slash staging, and @-mention insertion.
 */
export function ComposerSyncPlugin({
  value,
  stagedInvocations = [],
  targetCaret,
  onClearTargetCaret,
}: ComposerSyncPluginProps) {
  const [editor] = useLexicalComposerContext();
  const isUpdatingRef = useRef(false);

  useEffect(() => {
    if (isUpdatingRef.current) return;

    editor.getEditorState().read(() => {
      const currentText = $getRoot().getTextContent();
      const currentInvocations = collectInvocations();
      if (currentText === value && sameInvocations(currentInvocations, stagedInvocations) && targetCaret == null) {
        return;
      }

      editor.update(
        () => {
          isUpdatingRef.current = true;
          const root = $getRoot();

          if (currentText !== value || !sameInvocations(currentInvocations, stagedInvocations)) {
            root.clear();
            const paragraph = $createParagraphNode();
            const lines = value.split("\n");
            let offset = 0;
            lines.forEach((line, index) => {
              appendLine(paragraph, line, offset, stagedInvocations);
              offset += line.length;
              if (index < lines.length - 1) {
                paragraph.append($createLineBreakNode());
                offset += 1;
              }
            });
            root.append(paragraph);
          }

          if (targetCaret != null) {
            setPlainTextCaret(root, targetCaret);
            onClearTargetCaret?.();
          }
        },
        {
          // Two chat panes have independent Lexical editors. A background
          // draft reconciliation must never restore browser selection or
          // steal focus from the composer the user just clicked.
          tag: composerDraftSyncTag(editor.getRootElement(), targetCaret),
          onUpdate() {
            isUpdatingRef.current = false;
          },
        },
      );
    });
  }, [editor, value, stagedInvocations, targetCaret, onClearTargetCaret]);

  return null;
}
