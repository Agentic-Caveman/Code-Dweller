import type { LucideIcon } from "lucide-react";

export interface ContextMenuTargetBase {
  element: HTMLElement;
  sessionId: string | null;
}

export interface WorkspaceFileTarget extends ContextMenuTargetBase {
  kind: "workspace-file";
  path: string;
  source: "tree" | "reference" | "code-panel" | "writable-folder";
  /** Session-owned additional write grant; path is relative to this root. */
  writableRoot?: string;
  openElement: HTMLElement | null;
}

export interface WorkspaceFolderTarget extends ContextMenuTargetBase {
  kind: "workspace-folder";
  path: string;
  /** Session-owned additional write grant; path is relative to this root. */
  writableRoot?: string;
  name: string;
  collapsed: boolean;
}

export interface ChatMessageTarget extends ContextMenuTargetBase {
  kind: "chat-message";
  messageId: string;
  selectedText: string;
  selectedCopyText: string;
}

export interface SelectedTextTarget extends ContextMenuTargetBase {
  kind: "selected-text";
  selectedText: string;
  copyText: string;
}

export interface EditableTarget extends ContextMenuTargetBase {
  kind: "editable";
  editElement: HTMLElement;
  editorKind: "input" | "textarea" | "lexical";
  isComposer: boolean;
  selectionStart: number | null;
  selectionEnd: number | null;
  selectedText: string;
  selectionRange: Range | null;
  textLength: number;
}

export interface UrlTarget extends ContextMenuTargetBase {
  kind: "url";
  href: string;
}

export interface CodeEditorTarget extends ContextMenuTargetBase {
  kind: "code-editor";
  path: string | null;
  selectedText: string;
  selectedCopyText: string;
}

export interface DiffTarget extends ContextMenuTargetBase {
  kind: "diff";
  path: string;
  state: "pending" | "applied" | "git";
  selectedText: string;
  selectedCopyText: string;
}

export interface PanelTabTarget extends ContextMenuTargetBase {
  kind: "panel-tab";
  source?: "workspace";
  tabId: string;
  tabElement: HTMLElement;
  tabContainer: HTMLElement;
  closeableTabs: Array<{ id: string; control: HTMLElement }>;
}

export interface PanelTarget extends ContextMenuTargetBase {
  kind: "panel";
  panelId: string;
  mode: "docked" | "detached" | null;
}

export interface EmptyPanelTarget extends ContextMenuTargetBase {
  kind: "empty-panel";
  panelId: string | null;
}

export interface LocalModelTarget extends ContextMenuTargetBase {
  kind: "local-model";
  modelId: string;
}

export type ContextMenuTarget =
  | WorkspaceFileTarget
  | WorkspaceFolderTarget
  | ChatMessageTarget
  | SelectedTextTarget
  | EditableTarget
  | UrlTarget
  | CodeEditorTarget
  | DiffTarget
  | PanelTabTarget
  | PanelTarget
  | EmptyPanelTarget
  | LocalModelTarget;

export type ContextMenuAuthority =
  | "workspace.read"
  | "workspace.shell"
  | "clipboard.read"
  | "clipboard.write"
  | "browser.open"
  | "chat.edit"
  | "diff.review"
  | "panel.close";

export interface ContextMenuActionDescriptor {
  id: string;
  label: string;
  icon: LucideIcon;
  targetKind: ContextMenuTarget["kind"];
  targetPredicate: (target: ContextMenuTarget) => boolean;
  category: "clipboard" | "workspace" | "chat" | "editor" | "navigation" | "panel";
  order: number;
  requiredAuthority?: ContextMenuAuthority;
  shortcut?: string;
  enabled: boolean;
  disabledReason?: string;
  run: () => void | Promise<void>;
}

export interface ContextMenuOpenOptions {
  x: number;
  y: number;
  targetElement?: HTMLElement | null;
  focusFirst?: boolean;
  onClose?: () => void;
}
