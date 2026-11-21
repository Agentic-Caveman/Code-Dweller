import { describe, expect, test, vi } from "vitest";
import { contextMenuIntentFromKeyboard, contextMenuIntentFromPointer, contextMenuTargetKey, resolveContextMenuTarget, shouldPreserveNativeContextMenu } from "./targets";

vi.mock("../../lib/citationSelectionClipboard", () => ({
  citationSelectionMarkdown: (selection: Selection) => `markdown:${selection.toString()}`,
}));

class FakeElement {
  parentElement: FakeElement | null = null;
  children: FakeElement[] = [];
  isConnected = true;
  textContent = "";
  value = "";
  selectionStart: number | null = null;
  selectionEnd: number | null = null;
  constructor(readonly tagName: string, readonly attributes: Record<string, string> = {}) {}
  get dataset() {
    return Object.fromEntries(Object.entries(this.attributes)
      .filter(([name]) => name.startsWith("data-"))
      .map(([name, value]) => [name.slice(5).replace(/-([a-z])/g, (_match, letter: string) => letter.toUpperCase()), value]));
  }
  append(child: FakeElement) { child.parentElement = this; this.children.push(child); return child; }
  getAttribute(name: string) { return this.attributes[name] ?? null; }
  matches(selector: string) {
    return selector.split(",").some((part) => {
      const trimmed = part.trim();
      const tag = trimmed.match(/^[a-z][a-z0-9-]*/i)?.[0];
      if (tag && this.tagName.toLowerCase() !== tag.toLowerCase()) return false;
      for (const [, name, operator, value] of trimmed.matchAll(/\[([\w-]+)(\^=|=)?["']?([^\]"']+)?["']?\]/g)) {
        if (!(name in this.attributes)) return false;
        if (operator === "=" && value && this.attributes[name] !== value) return false;
        if (operator === "^=" && value && !this.attributes[name].startsWith(value)) return false;
      }
      const id = trimmed.match(/#([\w-]+)/)?.[1];
      return !id || this.attributes.id === id;
    });
  }
  closest(selector: string): FakeElement | null {
    for (let current: FakeElement | null = this; current; current = current.parentElement) {
      if (current.matches(selector)) return current;
    }
    return null;
  }
  contains(node: FakeElement) {
    for (let current: FakeElement | null = node; current; current = current.parentElement) if (current === this) return true;
    return false;
  }
  querySelector(selector: string): FakeElement | null {
    return this.querySelectorAll(selector)[0] ?? null;
  }
  querySelectorAll(selector: string): FakeElement[] {
    return this.children.flatMap((child) => [
      ...(child.matches(selector) ? [child] : []),
      ...child.querySelectorAll(selector),
    ]);
  }
  getBoundingClientRect() { return { left: 10, top: 10, right: 50, bottom: 30, width: 40, height: 20 }; }
  getClientRects() { return [this.getBoundingClientRect()]; }
}

function ownedRoot() {
  const root = new FakeElement("main", { id: "root" });
  const document = new FakeElement("body");
  document.append(root);
  return root;
}

function fakeSelection(message: FakeElement, text: string) {
  const textNode = { parentElement: message } as unknown as Node;
  const range = {
    commonAncestorContainer: textNode,
    intersectsNode: (node: Node) => node === (message as unknown as Node) || message.contains(node as unknown as FakeElement),
    getClientRects: () => [{ left: 10, top: 10, right: 50, bottom: 30, width: 40, height: 20 }],
    cloneRange: () => range,
  };
  return { isCollapsed: false, anchorNode: textNode, rangeCount: 1, getRangeAt: () => range, toString: () => text } as unknown as Selection;
}

describe("generic context target resolution", () => {
  test("mouse and keyboard intents resolve the same target and place keyboard menus at its bounds", () => {
    const root = ownedRoot();
    const file = root.append(new FakeElement("button", { "data-code-mode-file": "src/App.tsx" }));
    const mouse = contextMenuIntentFromPointer({ target: file as unknown as EventTarget, clientX: 44, clientY: 62 });
    const keyboard = contextMenuIntentFromKeyboard({ target: file as unknown as EventTarget, key: "F10", shiftKey: true });
    const menuKey = contextMenuIntentFromKeyboard({ target: file as unknown as EventTarget, key: "ContextMenu", shiftKey: false });

    expect(mouse).toMatchObject({ target: { kind: "workspace-file", path: "src/App.tsx" }, options: { x: 44, y: 62, focusFirst: false } });
    expect(keyboard).toMatchObject({ target: { kind: "workspace-file", path: "src/App.tsx" }, options: { x: 10, y: 30, focusFirst: true } });
    expect(menuKey?.options.focusFirst).toBe(true);
    expect(contextMenuIntentFromKeyboard({ target: file as unknown as EventTarget, key: "Enter", shiftKey: false })).toBeNull();
  });

  test("panel mode changes invalidate an open target during cross-panel navigation", () => {
    const element = new FakeElement("section", { "data-panel-id": "files", "data-panel-mode": "docked" }) as unknown as HTMLElement;
    const docked = { kind: "panel", element, panelId: "files", mode: "docked", sessionId: "s1" } as const;
    const detached = { ...docked, mode: "detached" } as const;
    expect(contextMenuTargetKey(docked as never)).not.toBe(contextMenuTargetKey(detached as never));
  });

  test("recognizes workspace file and folder descriptors before generic text", () => {
    const root = ownedRoot();
    const file = root.append(new FakeElement("button", { "data-code-mode-file": "src/App.tsx" }));
    const folder = root.append(new FakeElement("button", { "data-code-mode-folder": "src", "data-folder-collapsed": "true" }));

    expect(resolveContextMenuTarget(file as unknown as Element)?.kind).toBe("workspace-file");
    expect(resolveContextMenuTarget(file as unknown as Element)?.path).toBe("src/App.tsx");
    expect(resolveContextMenuTarget(folder as unknown as Element)?.kind).toBe("workspace-folder");
    expect(resolveContextMenuTarget(folder as unknown as Element)?.path).toBe("src");
  });

  test("write-folder root and children resolve to file/folder menus, never Close panel", () => {
    const root = ownedRoot();
    const panel = root.append(new FakeElement("section", { "data-panel-id": "projectRoot" }));
    const grantA = panel.append(new FakeElement("li", {
      "data-context-session-id": "sess-main", "data-writable-folder-path": "E:\\outside\\grant-a",
    }));
    const rootToggle = grantA.append(new FakeElement("button", {
      "data-write-folder-root": "true", "data-write-folder-name": "grant-a", "data-folder-collapsed": "true",
    }));
    const file = grantA.append(new FakeElement("button", {
      "data-write-folder-file": "src/file.ts", "data-write-folder-kind": "file",
    }));
    const nestedFolder = grantA.append(new FakeElement("button", {
      "data-write-folder-file": "src", "data-write-folder-kind": "folder", "data-folder-collapsed": "false",
    }));
    expect(resolveContextMenuTarget(rootToggle as unknown as Element)).toMatchObject({
      kind: "workspace-folder", path: "", writableRoot: "E:\\outside\\grant-a",
      name: "grant-a", collapsed: true, sessionId: "sess-main",
    });
    expect(resolveContextMenuTarget(file as unknown as Element)).toMatchObject({
      kind: "workspace-file", path: "src/file.ts", writableRoot: "E:\\outside\\grant-a",
      source: "writable-folder", sessionId: "sess-main",
    });
    expect(resolveContextMenuTarget(nestedFolder as unknown as Element)).toMatchObject({
      kind: "workspace-folder", path: "src", writableRoot: "E:\\outside\\grant-a",
      collapsed: false, sessionId: "sess-main",
    });
    expect(contextMenuIntentFromKeyboard({ target: rootToggle as unknown as EventTarget, key: "ContextMenu", shiftKey: false })?.target.kind).toBe("workspace-folder");
    expect(contextMenuIntentFromPointer({ target: file as unknown as EventTarget, clientX: 10, clientY: 20 })?.target.kind).toBe("workspace-file");
    const grantB = panel.append(new FakeElement("li", {
      "data-context-session-id": "sess-main", "data-writable-folder-path": "E:\\outside\\grant-b",
    }));
    const sameName = grantB.append(new FakeElement("button", {
      "data-write-folder-file": "src/file.ts", "data-write-folder-kind": "file",
    }));
    expect(contextMenuTargetKey(resolveContextMenuTarget(file as unknown as Element)!))
      .not.toBe(contextMenuTargetKey(resolveContextMenuTarget(sameName as unknown as Element)!));
    const unowned = panel.append(new FakeElement("button", {
      "data-write-folder-file": "src/file.ts", "data-write-folder-kind": "file",
    }));
    expect(resolveContextMenuTarget(unowned as unknown as Element)?.kind).toBe("panel");
  });

  test("selected message text retains message actions and citation-aware copy text", () => {
    const root = ownedRoot();
    const message = root.append(new FakeElement("article", { "data-chat-message-id": "m-1", "data-chat-message-role": "assistant" }));
    const link = message.append(new FakeElement("a", { href: "https://example.test/docs" }));
    const target = resolveContextMenuTarget(link as unknown as Element, { x: 24, y: 20, selection: fakeSelection(message, "chosen words") });

    expect(target?.kind).toBe("chat-message");
    expect(target?.selectedText).toBe("chosen words");
    expect(target?.messageId).toBe("m-1");
  });

  test("citation anchors retain their owning session and resolve as authorized file references", () => {
    const root = ownedRoot();
    const owner = root.append(new FakeElement("div", { "data-context-session-id": "parent-session" }));
    const link = owner.append(new FakeElement("a", { href: "http://citation.invalid/src%2FApp.tsx" }));
    const target = resolveContextMenuTarget(link as unknown as Element);

    expect(target).toMatchObject({
      kind: "workspace-file", source: "reference", path: "src/App.tsx", sessionId: "parent-session",
    });
  });

  test("inline code references with a placeholder href resolve through their visible file title", () => {
    const root = ownedRoot();
    const owner = root.append(new FakeElement("div", { "data-context-session-id": "parent-session" }));
    const link = owner.append(new FakeElement("a", { href: "#", title: "src/App.tsx", "data-source-markdown": "`src/App.tsx`" }));
    const target = resolveContextMenuTarget(link as unknown as Element);

    expect(target).toMatchObject({ kind: "workspace-file", source: "reference", path: "src/App.tsx", sessionId: "parent-session" });
  });

  test("selected text wins over a link target when the pointer is on the selection", () => {
    const root = ownedRoot();
    const link = root.append(new FakeElement("a", { href: "https://example.test/docs" }));
    const target = resolveContextMenuTarget(link as unknown as Element, {
      x: 24, y: 20, selection: fakeSelection(root, "selected link words"),
    });

    expect(target?.kind).toBe("selected-text");
    expect(target?.selectedText).toBe("selected link words");
  });

  test("resolves URL links, diffs, and artifact tabs without replacing the composer menu", () => {
    const root = ownedRoot();
    const link = root.append(new FakeElement("a", { href: "https://example.test/docs" }));
    const composer = root.append(new FakeElement("div", { contenteditable: "true", "data-chat-composer": "true" }));
    const diff = root.append(new FakeElement("div", { "data-live-diff-pending-file": "src/a.ts" }));
    const artifactsContainer = root.append(new FakeElement("div", { "data-testid": "artifacts-tab" }));
    const artifacts = artifactsContainer.append(new FakeElement("div", { "data-testid": "artifact-tab-plan-1" }));
    const panel = root.append(new FakeElement("section", { "data-panel-id": "files" }));

    expect(resolveContextMenuTarget(link as unknown as Element)?.kind).toBe("url");
    expect(resolveContextMenuTarget(composer as unknown as Element)).toBeNull();
    expect(resolveContextMenuTarget(diff as unknown as Element)?.kind).toBe("diff");
    expect(resolveContextMenuTarget(artifacts as unknown as Element)?.kind).toBe("panel-tab");
    expect(resolveContextMenuTarget(panel as unknown as Element)?.kind).toBe("panel");
  });

  test.each([
    ["Browser Pane", new FakeElement("div", { "data-browser-pane": "true" })],
    ["native select", new FakeElement("select")],
    ["file picker", new FakeElement("input", { type: "file" })],
    ["password input", new FakeElement("input", { type: "password" })],
    ["embedded document", new FakeElement("iframe")],
  ])("preserves %s context behavior", (_label, excluded) => {
    const root = ownedRoot();
    root.append(excluded);
    expect(shouldPreserveNativeContextMenu(excluded as unknown as Element)).toBe(true);
    expect(resolveContextMenuTarget(excluded as unknown as Element)).toBeNull();
    expect(contextMenuIntentFromPointer({ target: excluded as unknown as EventTarget, clientX: 25, clientY: 25 })).toBeNull();
    expect(contextMenuIntentFromKeyboard({ target: excluded as unknown as EventTarget, key: "ContextMenu", shiftKey: false })).toBeNull();
  });

  test("composer and nested formatted text retain native spelling and editing actions", () => {
    const root = ownedRoot();
    const editor = root.append(new FakeElement("div", { contenteditable: "true", "data-chat-composer": "true" }));
    const misspelled = editor.append(new FakeElement("span"));
    for (const element of [editor, misspelled]) {
      expect(shouldPreserveNativeContextMenu(element as unknown as Element)).toBe(true);
      expect(resolveContextMenuTarget(element as unknown as Element)).toBeNull();
      expect(contextMenuIntentFromPointer({ target: element as unknown as EventTarget, clientX: 20, clientY: 20 })).toBeNull();
      expect(contextMenuIntentFromKeyboard({ target: element as unknown as EventTarget, key: "ContextMenu", shiftKey: false })).toBeNull();
      expect(contextMenuIntentFromKeyboard({ target: element as unknown as EventTarget, key: "F10", shiftKey: true })).toBeNull();
    }
  });

  test("ordinary text inputs, textareas and local model cards share the Code Dweller menu", () => {
    const root = ownedRoot();
    const input = root.append(new FakeElement("input", { type: "text" }));
    const textarea = root.append(new FakeElement("textarea"));
    const card = root.append(new FakeElement("div", { "data-model-library-row": "models/hello.gguf" }));
    const child = card.append(new FakeElement("button"));
    expect(resolveContextMenuTarget(input as unknown as Element)).toMatchObject({ kind: "editable", editorKind: "input" });
    expect(resolveContextMenuTarget(textarea as unknown as Element)).toMatchObject({ kind: "editable", editorKind: "textarea" });
    expect(resolveContextMenuTarget(child as unknown as Element)).toMatchObject({ kind: "local-model", modelId: "models/hello.gguf" });
    expect(contextMenuIntentFromKeyboard({ target: child as unknown as EventTarget, key: "ContextMenu", shiftKey: false })?.target.kind).toBe("local-model");
  });
});
