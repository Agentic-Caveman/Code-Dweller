import React, {
  forwardRef,
  useImperativeHandle,
  useRef,
  useState,
  useCallback,
  useMemo,
} from "react";
import { LexicalComposer } from "@lexical/react/LexicalComposer";
import { PlainTextPlugin } from "@lexical/react/LexicalPlainTextPlugin";
import { ContentEditable } from "@lexical/react/LexicalContentEditable";
import { HistoryPlugin } from "@lexical/react/LexicalHistoryPlugin";
import { OnChangePlugin } from "@lexical/react/LexicalOnChangePlugin";
import { LexicalErrorBoundary } from "@lexical/react/LexicalErrorBoundary";
import { useLexicalComposerContext } from "@lexical/react/LexicalComposerContext";
import {
  $getRoot,
  COMMAND_PRIORITY_HIGH,
  PASTE_COMMAND,
  $isElementNode,
  $isLineBreakNode,
  $isTextNode,
  type EditorState,
  type LexicalEditor,
  type LexicalNode,
  type PasteCommandType,
} from "lexical";
import { SlashCommandNode } from "./SlashCommandNode";
import { AgentMentionNode } from "./AgentMentionNode";
import type { MentionAgent } from "../../../lib/agentMentions";
import { ComposerSyncPlugin } from "./ComposerSyncPlugin";
import { ComposerFocusBoundaryPlugin } from "./ComposerFocusBoundaryPlugin";
import { ComposerSlashEntityPlugin } from "./ComposerSlashEntityPlugin";
import { getPlainTextSelectionInfo } from "./composerSelection";
import type { SlashCommandDefinition } from "../../../lib/slashCommands";
import type { ExtensionEntry } from "../../../ipc/extensions";
import { ExtensionInvocationNode } from "./ExtensionInvocationNode";
import type { StagedExtensionReference } from "../../../stores/extensionsStore";

/**
 * The composer grows with its content up to this many lines, then scrolls.
 *
 * The Lexical rewrite dropped the old textarea's height cap, so a long paste
 * grew the editor without limit and pushed the send controls off-screen.
 *
 * Measured in `em`, which resolves against the editor's own font-size, so the
 * cap is exactly ten rendered line boxes whatever that size turns out to be —
 * including after the type scale moves, or when the user changes density. An
 * absolute pixel ceiling would silently stop being ten lines the moment either
 * of those changed.
 */
export const COMPOSER_MAX_VISIBLE_LINES = 10;
const COMPOSER_LINE_HEIGHT = 1.45;
const COMPOSER_MAX_HEIGHT = `${COMPOSER_LINE_HEIGHT * COMPOSER_MAX_VISIBLE_LINES}em`;

/**
 * A suggestion is not Lexical content and must never become an editable or
 * sendable draft without explicit acceptance. Unlike Lexical's placeholder,
 * this stays mounted whenever the canonical draft is empty, including after
 * the user types something and then deletes it again.
 *
 * Keep this element in normal flow: an absolutely positioned placeholder
 * cannot give a long, wrapped suggestion the same height as typed text.
 */
export function ComposerGhostSuggestion({ text }: { text: string }) {
  return (
    <div
      data-composer-ghost-suggestion="true"
      aria-hidden="true"
      style={{ maxHeight: COMPOSER_MAX_HEIGHT }}
      className="pointer-events-none min-h-[46px] w-full overflow-hidden whitespace-pre-wrap break-words text-title font-normal leading-[1.45] text-[var(--text-secondary)] opacity-40"
    >
      {text}
    </div>
  );
}

export interface ChatComposerEditorHandle {
  focus(): void;
  getCaretOffset(): number;
  setPlainText(
    text: string,
    options?: {
      caret?: number;
    },
  ): void;
}

export interface ChatComposerEditorProps {
  value: string;
  placeholder: string;
  suggestion?: string | null;
  slashCommands: SlashCommandDefinition[];
  extensionEntries: ExtensionEntry[];
  stagedInvocations: StagedExtensionReference[];
  mentionAgents?: MentionAgent[];
  onChange(
    text: string,
    selection: {
      caret: number;
      collapsed: boolean;
    },
    stagedInvocations: StagedExtensionReference[],
  ): void;
  onKeyDown(event: React.KeyboardEvent<HTMLDivElement>): void;
  onPaste?(event: ClipboardEvent): boolean;
  onDrop(event: React.DragEvent<HTMLDivElement>): void;
  onDragOver(event: React.DragEvent<HTMLDivElement>): void;
}

function collectStagedInvocations(): StagedExtensionReference[] {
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

function ImperativeBridgePlugin({
  onMount,
}: {
  onMount: (editor: LexicalEditor) => void;
}) {
  const [editor] = useLexicalComposerContext();
  React.useEffect(() => {
    onMount(editor);
  }, [editor, onMount]);
  return null;
}

function ComposerPastePlugin({
  onPaste,
}: {
  onPaste?: (event: ClipboardEvent) => boolean;
}) {
  const [editor] = useLexicalComposerContext();

  React.useEffect(() => {
    if (!onPaste) return undefined;
    return editor.registerCommand(
      PASTE_COMMAND,
      (event: PasteCommandType) => {
        if ("clipboardData" in event && event.clipboardData) {
          return onPaste(event as ClipboardEvent);
        }
        return false;
      },
      COMMAND_PRIORITY_HIGH,
    );
  }, [editor, onPaste]);

  return null;
}

export const ChatComposerEditor = forwardRef<
  ChatComposerEditorHandle,
  ChatComposerEditorProps
>(function ChatComposerEditor(
  {
    value,
    placeholder,
    suggestion,
    slashCommands,
    extensionEntries,
    stagedInvocations,
    mentionAgents,
    onChange,
    onKeyDown,
    onPaste,
    onDrop,
    onDragOver,
  },
  ref,
) {
  const editorRef = useRef<LexicalEditor | null>(null);
  const [targetCaret, setTargetCaret] = useState<number | null>(null);
  const ghostSuggestion = value === "" && suggestion ? suggestion : null;

  const handleMountEditor = useCallback((editor: LexicalEditor) => {
    editorRef.current = editor;
  }, []);
  const clearTargetCaret = useCallback(() => setTargetCaret(null), []);

  useImperativeHandle(
    ref,
    () => ({
      focus() {
        editorRef.current?.focus();
      },
      getCaretOffset() {
        let caret = value.length;
        editorRef.current?.getEditorState().read(() => {
          const info = getPlainTextSelectionInfo();
          if (info) {
            caret = info.caret;
          }
        });
        return caret;
      },
      setPlainText(_text: string, options?: { caret?: number }) {
        if (options?.caret != null) {
          setTargetCaret(options.caret);
        }
      },
    }),
    [value],
  );

  const handleLexicalChange = useCallback(
    (_editorState: EditorState, editor: LexicalEditor) => {
      editor.getEditorState().read(() => {
        const text = $getRoot().getTextContent();
        const info = getPlainTextSelectionInfo() ?? {
          caret: text.length,
          collapsed: true,
        };
        onChange(text, info, collectStagedInvocations());
      });
    },
    [onChange],
  );

  const initialConfig = useMemo(() => ({
    namespace: "ChatComposerEditor",
    nodes: [SlashCommandNode, AgentMentionNode, ExtensionInvocationNode],
    onError(error: Error) {
      console.error("Lexical Composer error:", error);
    },
    theme: {
      paragraph: "mb-1 last:mb-0",
    },
  }), []);

  return (
    <LexicalComposer initialConfig={initialConfig}>
      <div
        className="relative min-h-[46px] w-full"
        onKeyDown={onKeyDown}
        onDrop={onDrop}
        onDragOver={onDragOver}
      >
        {ghostSuggestion && <ComposerGhostSuggestion text={ghostSuggestion} />}
        <PlainTextPlugin
          contentEditable={
            <ContentEditable
              data-chat-composer="true"
              spellCheck={true}
              style={{ maxHeight: COMPOSER_MAX_HEIGHT }}
              className={`${ghostSuggestion ? "absolute inset-0 h-full" : "relative block min-h-[46px]"} w-full resize-none overflow-y-auto border-0 bg-transparent text-title font-normal leading-[1.45] text-[var(--text-primary)] outline-none`}
            />
          }
          placeholder={ghostSuggestion ? null : (
            <div className="pointer-events-none absolute inset-0 text-title font-normal leading-[1.45] text-[var(--text-secondary)] opacity-70">
              {placeholder}
            </div>
          )}
          ErrorBoundary={LexicalErrorBoundary}
        />
        <HistoryPlugin />
        <OnChangePlugin onChange={handleLexicalChange} />
        <ComposerPastePlugin onPaste={onPaste} />
        <ComposerSyncPlugin
          value={value}
          stagedInvocations={stagedInvocations}
          targetCaret={targetCaret}
          onClearTargetCaret={clearTargetCaret}
        />
        <ComposerFocusBoundaryPlugin />
        <ComposerSlashEntityPlugin commands={slashCommands} extensionEntries={extensionEntries} agents={mentionAgents} />
        <ImperativeBridgePlugin onMount={handleMountEditor} />
      </div>
    </LexicalComposer>
  );
});
