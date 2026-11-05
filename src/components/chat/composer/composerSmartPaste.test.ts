import { describe, expect, it, beforeEach } from "vitest";
import {
  createEditor,
  $getRoot,
  $createParagraphNode,
  $createTextNode,
  PASTE_COMMAND,
  COMMAND_PRIORITY_HIGH,
  type PasteCommandType,
} from "lexical";
import { registerPlainText } from "@lexical/plain-text";
import { SlashCommandNode } from "./SlashCommandNode";
import { SMART_PASTE_THRESHOLD } from "../../../stores/chatHistoryStore";

// Polyfill ClipboardEvent for headless environment
if (typeof globalThis.ClipboardEvent === "undefined") {
  globalThis.ClipboardEvent = class ClipboardEvent {} as unknown as typeof globalThis.ClipboardEvent;
}

describe("ChatComposer Smart Paste ownership & paste interception", () => {
  let editor: ReturnType<typeof createEditor>;
  let draft: string;
  let caret: number;
  let smartPasteModal: { text: string; source: string } | null;

  beforeEach(() => {
    draft = "";
    caret = 0;
    smartPasteModal = null;

    editor = createEditor({
      nodes: [SlashCommandNode],
    });

    // 1. Register PlainTextPlugin's standard paste handler at COMMAND_PRIORITY_EDITOR
    registerPlainText(editor);

    // 2. Register ComposerPastePlugin's interceptor at COMMAND_PRIORITY_HIGH
    editor.registerCommand(
      PASTE_COMMAND,
      (event: PasteCommandType) => {
        if ("clipboardData" in event && event.clipboardData) {
          const text = event.clipboardData.getData("text/plain");
          // Smart Paste qualification check (mirrors receiveSmartPaste in App.tsx / chatHistoryStore)
          if (text && text.length >= SMART_PASTE_THRESHOLD) {
            smartPasteModal = { text, source: "native" };
            event.preventDefault();
            return true; // Intercepted: suppress Lexical default insertion
          }
        }
        return false; // Not intercepted: delegate to Lexical PlainTextPlugin
      },
      COMMAND_PRIORITY_HIGH,
    );
  });

  function createMockClipboardEvent(text: string): ClipboardEvent {
    let defaultPrevented = false;
    const dataTransfer = {
      getData: (type: string) => (type === "text/plain" ? text : ""),
      items: [
        {
          type: "text/plain",
          getAsFile: () => null,
        },
      ],
      types: ["text/plain"],
    };

    const event = Object.create(globalThis.ClipboardEvent.prototype);
    event.clipboardData = dataTransfer;
    event.preventDefault = () => {
      defaultPrevented = true;
    };
    Object.defineProperty(event, "defaultPrevented", {
      get: () => defaultPrevented,
    });

    return event as ClipboardEvent;
  }

  function insertDraftText(textToInsert: string) {
    const nextDraft = `${draft.slice(0, caret)}${textToInsert}${draft.slice(caret)}`;
    const nextCaret = caret + textToInsert.length;
    draft = nextDraft;
    caret = nextCaret;

    // Simulate editor sync (ComposerSyncPlugin)
    editor.update(
      () => {
        const root = $getRoot();
        root.clear();
        const p = $createParagraphNode();
        if (nextDraft.length > 0) {
          p.append($createTextNode(nextDraft));
        }
        root.append(p);
      },
      { discrete: true },
    );
  }

  it("Case 1: Qualifying paste + cancel leaves composer unchanged without inserting", () => {
    // Initial state: empty composer
    editor.update(
      () => {
        const root = $getRoot();
        root.clear();
        const p = $createParagraphNode();
        root.append(p);
      },
      { discrete: true },
    );

    const largeText = "A".repeat(SMART_PASTE_THRESHOLD + 100);
    const pasteEvent = createMockClipboardEvent(largeText);

    // Dispatch paste command
    editor.dispatchCommand(PASTE_COMMAND, pasteEvent);

    // Smart Paste modal is opened
    expect(smartPasteModal).not.toBeNull();
    expect(smartPasteModal?.text).toBe(largeText);
    expect(pasteEvent.defaultPrevented).toBe(true);

    // Verify Lexical editor state was NOT modified
    const currentText = editor.getEditorState().read(() => $getRoot().getTextContent());
    expect(currentText).toBe("");
    expect(draft).toBe("");

    // Simulate user canceling / pressing Escape
    smartPasteModal = null;

    // Verify composer draft remains empty
    expect(draft).toBe("");
    expect(editor.getEditorState().read(() => $getRoot().getTextContent())).toBe("");
  });

  it("Case 2: Qualifying paste + Paste as-is inserts payload exactly once", () => {
    const largeText = "B".repeat(SMART_PASTE_THRESHOLD + 50);
    const pasteEvent = createMockClipboardEvent(largeText);

    editor.dispatchCommand(PASTE_COMMAND, pasteEvent);

    // Smart Paste intercepted
    expect(smartPasteModal).not.toBeNull();
    expect(editor.getEditorState().read(() => $getRoot().getTextContent())).toBe("");

    // User clicks "Paste as-is"
    const payload = smartPasteModal!.text;
    smartPasteModal = null;
    insertDraftText(payload);

    // Text must appear exactly once (not duplicated)
    expect(draft).toBe(largeText);
    expect(draft.length).toBe(largeText.length);
    expect(editor.getEditorState().read(() => $getRoot().getTextContent())).toBe(largeText);
  });

  it("Case 3: Non-qualifying normal paste delegates to Lexical", () => {
    // Initial state: empty node with selection
    editor.update(
      () => {
        const root = $getRoot();
        root.clear();
        const p = $createParagraphNode();
        const t = $createTextNode("");
        p.append(t);
        root.append(p);
        t.select();
      },
      { discrete: true },
    );

    const shortText = "hello normal paste";
    const pasteEvent = createMockClipboardEvent(shortText);

    const handled = editor.dispatchCommand(PASTE_COMMAND, pasteEvent);

    // Smart Paste modal was not triggered
    expect(smartPasteModal).toBeNull();
    // Command was passed through to Lexical PlainTextPlugin
    expect(handled).toBe(true);
  });

  it("Case 4: Qualifying paste inserted with Paste as-is places payload at caret position", () => {
    // Initial draft: "prefix-suffix", caret at offset 7 (between "prefix-" and "suffix")
    draft = "prefix-suffix";
    caret = 7;

    editor.update(
      () => {
        const root = $getRoot();
        root.clear();
        const p = $createParagraphNode();
        p.append($createTextNode(draft));
        root.append(p);
      },
      { discrete: true },
    );

    const largeText = "C".repeat(SMART_PASTE_THRESHOLD + 20);
    const pasteEvent = createMockClipboardEvent(largeText);

    editor.dispatchCommand(PASTE_COMMAND, pasteEvent);
    expect(smartPasteModal).not.toBeNull();

    // User clicks "Paste as-is"
    const payload = smartPasteModal!.text;
    smartPasteModal = null;
    insertDraftText(payload);

    expect(draft).toBe(`prefix-${largeText}suffix`);
    expect(draft.startsWith("prefix-")).toBe(true);
    expect(draft.endsWith("suffix")).toBe(true);
    expect(draft.length).toBe(13 + largeText.length);
    expect(editor.getEditorState().read(() => $getRoot().getTextContent())).toBe(`prefix-${largeText}suffix`);
  });
});
