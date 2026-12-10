import { citationSelectionMarkdown } from "../../lib/citationSelectionClipboard";
import { parseSourceReference } from "../../lib/sourceReference";
import type { ContextMenuOpenOptions, ContextMenuTarget } from "./types";

const explicitTargets = new WeakMap<Element, ContextMenuTarget>();

export function registerContextMenuTarget(element: Element, target: ContextMenuTarget): () => void {
  explicitTargets.set(element, target);
  return () => { if (explicitTargets.get(element) === target) explicitTargets.delete(element); };
}

export function contextMenuTargetKey(target: ContextMenuTarget): string {
  switch (target.kind) {
    case "workspace-file": return `${target.kind}:${target.source}:${target.writableRoot ? `${target.sessionId ?? ""}:${target.writableRoot}` : "workspace"}:${target.path}`;
    case "workspace-folder": return `${target.kind}:${target.writableRoot ? `${target.sessionId ?? ""}:${target.writableRoot}` : "workspace"}:${target.path}`;
    case "chat-message": return `${target.kind}:${target.messageId}`;
    case "selected-text": return `${target.kind}:${target.copyText}`;
    case "editable": return `${target.kind}:${target.editorKind}:${target.sessionId ?? ""}`;
    case "url": return `${target.kind}:${target.href}`;
    case "code-editor": return `${target.kind}:${target.path ?? ""}`;
    case "diff": return `${target.kind}:${target.state}:${target.path}`;
    case "panel-tab": return `${target.kind}:${target.source ?? "artifact"}:${target.tabId}`;
    case "panel": return `${target.kind}:${target.panelId}:${target.mode ?? ""}`;
    case "empty-panel": return `${target.kind}:${target.panelId ?? ""}`;
    case "local-model": return `${target.kind}:${target.modelId}`;
  }
}

function asElement(target: EventTarget | Node | null): HTMLElement | null {
  if (!target) return null;
  if (typeof (target as Element).closest === "function") return target as HTMLElement;
  return (target as Node).parentElement as HTMLElement | null;
}

function sessionIdFor(element: HTMLElement): string | null {
  const owner = element.closest<HTMLElement>("[data-context-session-id], [data-session-id]");
  const value = owner?.dataset.contextSessionId ?? owner?.dataset.sessionId;
  return value?.trim() || null;
}

function selectionOnPoint(selection: Selection | null | undefined, point?: { x: number; y: number }) {
  if (!selection || selection.isCollapsed || !selection.toString()) return false;
  if (!point || selection.rangeCount === 0) return true;
  try {
    return [...selection.getRangeAt(0).getClientRects()].some((rect) =>
      point.x >= rect.left && point.x <= rect.right && point.y >= rect.top && point.y <= rect.bottom,
    );
  } catch {
    return false;
  }
}

function selectionInside(selection: Selection | null | undefined, element: HTMLElement, point?: { x: number; y: number }) {
  if (!selectionOnPoint(selection, point)) return false;
  if (point) return true;
  const anchor = asElement(selection?.anchorNode ?? null);
  return Boolean(anchor && (anchor === element || element.contains(anchor)));
}

function selectedText(selection: Selection | null | undefined, element: HTMLElement, point?: { x: number; y: number }) {
  return selectionInside(selection, element, point) ? selection?.toString() ?? "" : "";
}

function selectedCopyText(selection: Selection | null | undefined, text: string) {
  return selection ? citationSelectionMarkdown(selection) ?? text : text;
}

export function shouldPreserveNativeContextMenu(target: EventTarget | Node | null): boolean {
  const element = asElement(target);
  if (!element) return true;
  // Lexical's composer must keep WebView2's complete native editing menu.
  // Replacing it with our menu drops spelling suggestions, emoji, paste as
  // plain text, writing direction, and WebView2's other built-in actions.
  // This also covers nested styled text inside the contenteditable surface.
  const input = element.closest<HTMLInputElement>("input");
  if (input && ["password", "file", "color", "date", "time", "datetime-local", "month", "week"].includes(input.getAttribute("type") ?? input.type)) return true;
  return Boolean(element.closest(
    "[data-chat-composer='true'], [data-browser-pane], [data-context-menu-exempt], [data-context-menu], select, iframe, webview",
  ));
}

export function resolveContextMenuTarget(
  rawTarget: EventTarget | Node | null,
  options: { x?: number; y?: number; selection?: Selection | null } = {},
): ContextMenuTarget | null {
  const element = asElement(rawTarget);
  if (!element || shouldPreserveNativeContextMenu(element)) return null;
  const registered = explicitTargets.get(element) ?? (() => {
    for (let parent = element.parentElement; parent; parent = parent.parentElement) {
      const target = explicitTargets.get(parent);
      if (target) return target;
    }
    return undefined;
  })();
  if (registered) return registered;

  const point = options.x === undefined || options.y === undefined ? undefined : { x: options.x, y: options.y };
  const selection = options.selection ?? (typeof window === "undefined" ? null : window.getSelection());
  const sessionId = sessionIdFor(element);
  const workspaceTab = element.closest<HTMLElement>("[data-workspace-tab]");
  const workspaceGroup = workspaceTab?.closest<HTMLElement>("[data-workspace-tab-group]");
  if (workspaceTab && workspaceGroup?.dataset.workspaceTabGroup) {
    const tabId = workspaceTab.dataset.workspaceTab;
    if (tabId) {
      const closeableTabs = [...workspaceGroup.querySelectorAll<HTMLElement>("[data-workspace-tab]")]
        .flatMap((tab) => {
          const id = tab.dataset.workspaceTab;
          const control = tab.querySelector<HTMLElement>("button[aria-label^='Close ']");
          return id && control ? [{ id, control }] : [];
        });
      return { kind: "panel-tab", source: "workspace", element, sessionId, tabId,
        tabElement: workspaceTab, tabContainer: workspaceGroup, closeableTabs };
    }
  }
  const tab = element.closest<HTMLElement>("[data-testid^='artifact-tab-']");
  if (tab) {
    const testId = tab.dataset.testid ?? "";
    const tabElement = testId === "artifact-tab-close" ? tab.parentElement?.closest<HTMLElement>("[data-testid^='artifact-tab-']") : tab;
    const tabId = tabElement?.dataset.testid?.replace(/^artifact-tab-/, "") ?? "";
    const container = tabElement?.closest<HTMLElement>("[data-testid='artifacts-tab']");
    if (tabElement && tabId && container) {
      const closeableTabs = [...container.querySelectorAll<HTMLElement>("button[data-testid='artifact-tab-close']")]
        .flatMap((control) => {
          const owner = control.closest<HTMLElement>("[data-testid^='artifact-tab-']");
          const id = owner?.dataset.testid?.replace(/^artifact-tab-/, "");
          return owner && id ? [{ id, control }] : [];
        });
      return { kind: "panel-tab", element, sessionId, tabId, tabElement, tabContainer: container, closeableTabs };
    }
  }

  const codePanel = element.closest<HTMLElement>("[data-code-panel='true']");
  if (codePanel) {
    const text = selectedText(selection, codePanel, point);
    return {
      kind: "code-editor", element: codePanel, sessionId: sessionIdFor(codePanel),
      path: codePanel.dataset.codeModeFile || null, selectedText: text,
      selectedCopyText: selectedCopyText(selection, text),
    };
  }

  const modelRow = element.closest<HTMLElement>("[data-model-library-row]");
  if (modelRow?.dataset.modelLibraryRow) return {
    kind: "local-model", element: modelRow, sessionId,
    modelId: modelRow.dataset.modelLibraryRow,
  };

  const diffRow = element.closest<HTMLElement>("[data-live-diff-pending-file], [data-live-diff-applied-file], [data-live-diff-git-file]");
  if (diffRow) {
    const path = diffRow.dataset.liveDiffPendingFile ?? diffRow.dataset.liveDiffAppliedFile ?? diffRow.dataset.liveDiffGitFile;
    if (path) {
      const state = diffRow.dataset.liveDiffPendingFile ? "pending" : diffRow.dataset.liveDiffAppliedFile ? "applied" : "git";
      const text = selectedText(selection, diffRow, point);
      return { kind: "diff", element: diffRow, sessionId, path, state, selectedText: text, selectedCopyText: selectedCopyText(selection, text) };
    }
  }

  const file = element.closest<HTMLElement>("[data-code-mode-file]");
  if (file && !file.closest("[data-code-panel='true']")) {
    const path = file.dataset.codeModeFile;
    if (path) return {
      kind: "workspace-file", element: file, sessionId, path, source: "tree",
      openElement: /^(BUTTON|A)$/.test(file.tagName) ? file : null,
    };
  }

  const folder = element.closest<HTMLElement>("[data-code-mode-folder]");
  if (folder) {
    const path = folder.dataset.codeModeFolder;
    if (path) return {
      kind: "workspace-folder", element: folder, sessionId, path,
      name: folder.querySelector<HTMLElement>("span")?.textContent?.trim() || path.split(/[\\/]/).pop() || path,
      collapsed: folder.dataset.folderCollapsed === "true",
    };
  }

  // Write Folders are separate session-scoped grants, NOT project roots.
  // Route them through the same context-menu renderer without ever resolving
  // their relative paths against the primary workspace.
  const writeRow = element.closest<HTMLElement>("[data-write-folder-file], [data-write-folder-root]");
  if (writeRow) {
    const owner = writeRow.closest<HTMLElement>("[data-writable-folder-path]");
    const writableRoot = owner?.dataset.writableFolderPath;
    const ownerSessionId = sessionIdFor(writeRow);
    if (writableRoot && ownerSessionId) {
      const relative = writeRow.dataset.writeFolderRoot === "true" ? "" : writeRow.dataset.writeFolderFile;
      if (relative !== undefined) {
        const isFolder = writeRow.dataset.writeFolderRoot === "true" || writeRow.dataset.writeFolderKind === "folder";
        if (isFolder) return {
          kind: "workspace-folder", element: writeRow, sessionId: ownerSessionId,
          path: relative, writableRoot,
          name: writeRow.dataset.writeFolderName || writeRow.querySelector<HTMLElement>("span")?.textContent?.trim()
            || relative.split(/[\\/]/).pop() || writableRoot.split(/[\\/]/).pop() || writableRoot,
          collapsed: writeRow.dataset.folderCollapsed === "true",
        };
        return {
          kind: "workspace-file", element: writeRow, sessionId: ownerSessionId,
          path: relative, writableRoot, source: "writable-folder",
          openElement: /^(BUTTON|A)$/.test(writeRow.tagName) ? writeRow : null,
        };
      }
    }
  }

  const editable = element.closest<HTMLElement>("input, textarea, [contenteditable='true'], [contenteditable='plaintext-only']");
  if (editable) {
    const tag = editable.tagName.toLowerCase();
    const inputType = tag === "input" ? (editable as HTMLInputElement).type : "";
    if (["button", "submit", "reset", "checkbox", "radio", "file", "password", "date", "time", "datetime-local", "month", "week", "color", "range"].includes(inputType)) return null;
    const isTextControl = tag === "input" || tag === "textarea";
    const input = editable as HTMLInputElement | HTMLTextAreaElement;
    const range = selection && !selection.isCollapsed && selectionInside(selection, editable) && selection.rangeCount
      ? selection.getRangeAt(0).cloneRange()
      : null;
    const start = isTextControl ? input.selectionStart : null;
    const end = isTextControl ? input.selectionEnd : null;
    const value = isTextControl ? input.value : editable.textContent ?? "";
    return {
      kind: "editable", element, sessionId, editElement: editable,
      editorKind: isTextControl ? (tag === "textarea" ? "textarea" : "input") : "lexical",
      isComposer: Boolean(editable.closest("[data-chat-composer='true']")),
      selectionStart: start, selectionEnd: end,
      selectedText: isTextControl && start !== null && end !== null ? value.slice(start, end) : range ? selection?.toString() ?? "" : "",
      selectionRange: range,
      textLength: value.length,
    };
  }

  const message = element.closest<HTMLElement>("[data-chat-message-id]");
  if (message && selectionInside(selection, message, point)) {
    const text = selectedText(selection, message, point);
    return {
      kind: "chat-message", element: message, sessionId, messageId: message.dataset.chatMessageId ?? "",
      selectedText: text, selectedCopyText: text ? selectedCopyText(selection, text) : "",
    };
  }

  if (selectionInside(selection, element, point)) {
    const text = selection?.toString() ?? "";
    return { kind: "selected-text", element, sessionId, selectedText: text, copyText: selectedCopyText(selection, text) };
  }

  const link = element.closest<HTMLAnchorElement>("a[href]");
  if (link) {
    const inlineReference = link.dataset.sourceReferencePath
      || link.dataset.sourceMarkdown?.replace(/^`|`$/g, "") || link.getAttribute("title");
    const source = parseSourceReference(link.getAttribute("href"), true) ?? parseSourceReference(inlineReference, true);
    if (source?.path) return {
      kind: "workspace-file", element: link, sessionId: sessionIdFor(link), path: source.path,
      source: "reference", openElement: link,
    };
    if (source?.url && /^https?:$/i.test(new URL(source.url).protocol)) {
      return { kind: "url", element: link, sessionId, href: source.url };
    }
  }

  if (message) return {
    kind: "chat-message", element: message, sessionId, messageId: message.dataset.chatMessageId ?? "",
    selectedText: "", selectedCopyText: "",
  };

  const panel = element.closest<HTMLElement>("[data-panel-id]");
  if (panel) {
    const panelId = panel.dataset.panelId;
    if (panelId) return {
      kind: "panel", element: panel, sessionId: sessionIdFor(panel), panelId,
      mode: panel.dataset.panelMode === "docked" || panel.dataset.panelMode === "detached" ? panel.dataset.panelMode : null,
    };
  }

  if (element.closest("#root")) return { kind: "empty-panel", element, sessionId, panelId: null };
  return null;
}

export function contextMenuIntentFromPointer(event: Pick<MouseEvent, "target" | "clientX" | "clientY">): {
  target: ContextMenuTarget;
  options: ContextMenuOpenOptions;
} | null {
  if (shouldPreserveNativeContextMenu(event.target)) return null;
  const target = resolveContextMenuTarget(event.target, { x: event.clientX, y: event.clientY });
  if (!target) return null;
  return {
    target,
    options: { x: event.clientX, y: event.clientY, targetElement: target.element, focusFirst: false },
  };
}

export function contextMenuIntentFromKeyboard(event: Pick<KeyboardEvent, "target" | "key" | "shiftKey">): {
  target: ContextMenuTarget;
  options: ContextMenuOpenOptions;
} | null {
  if (event.key !== "ContextMenu" && !(event.key === "F10" && event.shiftKey)) return null;
  if (shouldPreserveNativeContextMenu(event.target)) return null;
  const target = resolveContextMenuTarget(event.target);
  if (!target) return null;
  const bounds = target.element.getBoundingClientRect();
  return {
    target,
    options: { x: bounds.left, y: bounds.bottom, targetElement: target.element, focusFirst: true },
  };
}
