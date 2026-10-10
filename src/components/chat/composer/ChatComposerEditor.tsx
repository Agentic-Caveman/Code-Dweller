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
  type EditorState,
  type LexicalEditor,
  type PasteCommandType,
} from "lexical";
import { SlashCommandNode } from "./SlashCommandNode";
import { AgentMentionNode } from "./AgentMentionNode";
import type { MentionAgent } from "../../../lib/agentMentions";
import { ComposerSyncPlugin } from "./ComposerSyncPlugin";
import { ComposerSlashEntityPlugin } from "./ComposerSlashEntityPlugin";
import { getPlainTextSelectionInfo } from "./composerSelection";
import type { SlashCommandDefinition } from "../../../lib/slashCommands";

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
  slashCommands: SlashCommandDefinition[];
  mentionAgents?: MentionAgent[];
  onChange(
    text: string,
    selection: {
      caret: number;
      collapsed: boolean;
    },
  ): void;
  onKeyDown(event: React.KeyboardEvent<HTMLDivElement>): void;
  onPaste?(event: ClipboardEvent): boolean;
  onDrop(event: React.DragEvent<HTMLDivElement>): void;
  onDragOver(event: React.DragEvent<HTMLDivElement>): void;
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
    slashCommands,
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
        onChange(text, info);
      });
    },
    [onChange],
  );

  const initialConfig = useMemo(() => ({
    namespace: "ChatComposerEditor",
    nodes: [SlashCommandNode, AgentMentionNode],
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
        <PlainTextPlugin
          contentEditable={
            <ContentEditable
              data-chat-composer="true"
              style={{ maxHeight: COMPOSER_MAX_HEIGHT }}
              className="relative block min-h-[46px] w-full resize-none overflow-y-auto border-0 bg-transparent text-title font-normal leading-[1.45] text-[var(--text-primary)] outline-none"
            />
          }
          placeholder={
            <div className="pointer-events-none absolute inset-0 text-title font-normal leading-[1.45] text-[var(--text-secondary)] opacity-70">
              {placeholder}
            </div>
          }
          ErrorBoundary={LexicalErrorBoundary}
        />
        <HistoryPlugin />
        <OnChangePlugin onChange={handleLexicalChange} />
        <ComposerPastePlugin onPaste={onPaste} />
        <ComposerSyncPlugin
          value={value}
          targetCaret={targetCaret}
          onClearTargetCaret={clearTargetCaret}
        />
        <ComposerSlashEntityPlugin commands={slashCommands} agents={mentionAgents} />
        <ImperativeBridgePlugin onMount={handleMountEditor} />
      </div>
    </LexicalComposer>
  );
});
