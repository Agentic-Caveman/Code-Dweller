import { Check, Clipboard, Code2, Copy, Diff, ExternalLink, FileText, FolderOpen, FolderPlus, Link, Redo2, RefreshCw, Scissors, Terminal, Undo2, X } from "lucide-react";
import { openUrl } from "@tauri-apps/plugin-opener";
import { isTauri } from "@tauri-apps/api/core";
import { invoke } from "../../diagnostics/transitionInstrumentation";
import { codeModeActOnUserCitationFile, codeModeOpenWorkspaceFileDefault, codeModeReadUserCitationFile, codeModeReadWorkspaceFile, codeModeRevealWorkspacePath, codeModeWorkspaceAbsolutePath } from "../../ipc/codeMode";
import { authorizedSourcePath } from "../../lib/sourceFileActions";
import { copyableWorkspacePath } from "../../lib/workspacePathIdentity";
import { consoleCdCommand } from "../../lib/consoleCommands";
import { writableFolderFileContent, writableFolderPathAction } from "../../ipc/workspaceLocations";
import { folderSourceLabel, folderSourceText } from "../../lib/folderSource";
import { openLiveDiffSurface } from "../../lib/openWorkspaceSurface";
import { closePanel, detachPanel, openPanelDocked, requestDockFromDetached } from "../../panels/panelController";
import { isPanelId } from "../../panels/types";
import { useSessionUiStore } from "../../stores/sessionUiStore";
import { findChatHistoryStore } from "../../stores/chatHistoryStore";
import { findCodeModeStore } from "../../stores/codeModeStore";
import { usePlanArtifactStore } from "../../stores/planArtifactStore";
import { contextMenuTargetKey, resolveContextMenuTarget } from "./targets";
import type {
  ChatMessageTarget,
  CodeEditorTarget,
  ContextMenuActionDescriptor,
  ContextMenuTarget,
  DiffTarget,
  EditableTarget,
  LocalModelTarget,
  PanelTabTarget,
  PanelTarget,
  SelectedTextTarget,
  UrlTarget,
  WorkspaceFileTarget,
  WorkspaceFolderTarget,
} from "./types";

type TargetKind = ContextMenuTarget["kind"];
type ResolverMap = { [Kind in TargetKind]: (target: Extract<ContextMenuTarget, { kind: Kind }>) => ContextMenuActionDescriptor[] };

function action(
  target: ContextMenuTarget,
  descriptor: Omit<ContextMenuActionDescriptor, "targetKind" | "targetPredicate">,
): ContextMenuActionDescriptor {
  return {
    ...descriptor,
    targetKind: target.kind,
    targetPredicate: (candidate) => candidate.kind === target.kind && candidate.element === target.element,
  };
}

function sessionFor(target: ContextMenuTarget) {
  return target.sessionId ?? useSessionUiStore.getState().activeSessionId;
}

function clickControl(control: HTMLElement, disabledReason = "This action is unavailable in the current state.") {
  if (!control.isConnected) throw new Error("The control for this action is no longer available.");
  if ("disabled" in control && (control as HTMLButtonElement).disabled) throw new Error(disabledReason);
  control.click();
}

function visibleControl(target: HTMLElement, selector: string) {
  return target.querySelector<HTMLElement>(selector);
}

function controlAction(
  target: ContextMenuTarget,
  control: HTMLElement,
  id: string,
  label: string,
  icon: ContextMenuActionDescriptor["icon"],
  category: ContextMenuActionDescriptor["category"],
  order: number,
  disabledReason?: string,
) {
  const disabled = "disabled" in control && (control as HTMLButtonElement).disabled;
  return action(target, {
    id, label, icon, category, order, enabled: !disabled,
    disabledReason: disabled ? disabledReason ?? "This action is unavailable in the current state." : undefined,
    run: () => clickControl(control),
  });
}

function copySelectedText(target: SelectedTextTarget | ChatMessageTarget | CodeEditorTarget | DiffTarget) {
  const text = target.kind === "selected-text" ? target.copyText : target.selectedCopyText;
  return action(target, {
    id: "copy-selection", label: "Copy selected text", icon: Copy, category: "clipboard", order: 0,
    requiredAuthority: "clipboard.write", enabled: Boolean(text), disabledReason: text ? undefined : "There is no selected text.",
    run: async () => { if (!text) throw new Error("There is no selected text."); await navigator.clipboard.writeText(text); },
  });
}

function addSelectionToComposer(target: SelectedTextTarget | ChatMessageTarget) {
  const text = target.selectedText;
  const sessionId = sessionFor(target);
  return action(target, {
    id: "add-to-composer", label: "Add selection to composer", icon: Clipboard, category: "chat", order: 5,
    enabled: Boolean(text && sessionId),
    disabledReason: !text ? "Select some text to add to the composer." : "No active chat is available.",
    run: () => {
      if (!text || !sessionId) throw new Error("Selected text and an active chat are required.");
      window.dispatchEvent(new CustomEvent("code-dweller:add-to-composer", {
        detail: { sessionId, text },
      }));
    },
  });
}

function refreshDisplay(target: ContextMenuTarget) {
  return action(target, {
    id: "refresh-display", label: "Refresh display", icon: RefreshCw, category: "navigation", order: 90,
    enabled: true, run: () => window.location.reload(),
  });
}

function authorizedFileActions(target: WorkspaceFileTarget | CodeEditorTarget, order = 10) {
  const sessionId = sessionFor(target);
  const enabled = Boolean(sessionId);
  const isAbsoluteCitation = /^(?:[a-z]:[\\/]|\\\\|\/)/i.test(target.path ?? "");
  const resolvePath = () => {
    const ownerSessionId = sessionId;
    const path = target.path;
    if (!ownerSessionId || !path) throw new Error("No active session owns this workspace file.");
    return authorizedSourcePath(path, ownerSessionId);
  };
  return [
    action(target, {
      id: "reveal", label: "Reveal in Explorer", icon: FolderOpen, category: "workspace", order,
      requiredAuthority: "workspace.read", enabled, disabledReason: enabled ? undefined : "Workspace actions need an active session.",
      run: async () => { const path = await resolvePath();
        if (path.additional || (target.kind === "workspace-file" && target.source === "reference")) await codeModeActOnUserCitationFile(path.absolute, sessionId!, "reveal");
        else await codeModeRevealWorkspacePath(path.relative, sessionId);
      },
    }),
    action(target, {
      id: "open-default", label: "Open in default app", icon: ExternalLink, category: "workspace", order: order + 1,
      requiredAuthority: "workspace.read", enabled, disabledReason: enabled ? undefined : "Workspace actions need an active session.",
      run: async () => { const path = await resolvePath();
        if (path.additional || (target.kind === "workspace-file" && target.source === "reference")) await codeModeActOnUserCitationFile(path.absolute, sessionId!, "open-default");
        else await codeModeOpenWorkspaceFileDefault(path.relative, sessionId);
      },
    }),
    action(target, {
      id: "copy-relative-path", label: isAbsoluteCitation ? "Copy path" : "Copy relative path", icon: Copy, category: "clipboard", order: order + 2,
      requiredAuthority: "workspace.read", enabled, disabledReason: enabled ? undefined : "Workspace actions need an active session.",
      run: async () => { const path = await resolvePath(); await navigator.clipboard.writeText(path.additional ? copyableWorkspacePath(path.absolute) : path.relative); },
    }),
    ...(!isAbsoluteCitation ? [action(target, {
      id: "copy-full-path", label: "Copy full path", icon: Copy, category: "clipboard", order: order + 3,
      requiredAuthority: "workspace.read", enabled, disabledReason: enabled ? undefined : "Workspace actions need an active session.",
      run: async () => { const path = await resolvePath(); await navigator.clipboard.writeText(copyableWorkspacePath(path.absolute)); },
    })] : []),
  ];
}

function workspaceFileActions(target: WorkspaceFileTarget): ContextMenuActionDescriptor[] {
  if (target.source === "writable-folder") return writableFolderFileActions(target);
  const actions: ContextMenuActionDescriptor[] = [];
  if (target.openElement) actions.push(action(target, {
    id: "open", label: "Open", icon: FileText, category: "workspace", order: 0, enabled: true,
    run: () => clickControl(target.openElement!),
  }));
  if (target.source === "tree") {
    const sessionId = sessionFor(target);
    const chat = sessionId ? findChatHistoryStore(sessionId) : null;
    const codeMode = sessionId ? findCodeModeStore(sessionId) : null;
    const addMention = async () => {
      const ownerSessionId = sessionId;
      const ownerChat = chat;
      if (!ownerSessionId || !ownerChat) throw new Error("This file has no owning chat to receive its context.");
      await navigator.clipboard.writeText(`@${target.path}`);
      const file = await codeModeReadWorkspaceFile(target.path, ownerSessionId);
      await ownerChat.getState().addSmartPasteAttachment(file.content, target.path.split(/[\\/]/).pop() ?? target.path);
    };
    actions.push(action(target, {
      id: "copy-path", label: "Copy path", icon: Copy, category: "clipboard", order: 10,
      requiredAuthority: "workspace.read", enabled: Boolean(sessionId),
      disabledReason: sessionId ? undefined : "Workspace actions need an active session.",
      run: async () => {
        if (!sessionId) throw new Error("Workspace actions need an active session.");
        await navigator.clipboard.writeText(await codeModeWorkspaceAbsolutePath(target.path, sessionId));
      },
    }));
    actions.push(action(target, {
      id: "copy-mention", label: "Copy as @-mention", icon: FileText, category: "workspace", order: 20,
      requiredAuthority: "workspace.read", enabled: Boolean(sessionId && chat),
      disabledReason: sessionId && chat ? undefined : "This file has no owning chat to receive its context.",
      run: addMention,
    }));
    actions.push(...treeOperations(target, sessionId, codeMode, 30));
  } else {
    const sessionId = sessionFor(target);
    const chat = sessionId ? findChatHistoryStore(sessionId) : null;
    actions.push(action(target, {
      id: "copy-mention", label: "Copy as @-mention", icon: FileText, category: "workspace", order: 5,
      requiredAuthority: "workspace.read", enabled: Boolean(sessionId && chat),
      disabledReason: sessionId && chat ? undefined : "This file has no owning chat to receive its context.",
      run: async () => {
        if (!sessionId || !chat) throw new Error("This file has no owning chat to receive its context.");
        const path = await authorizedSourcePath(target.path, sessionId);
        const file = await codeModeReadUserCitationFile(path.absolute, sessionId);
        await navigator.clipboard.writeText(`@${path.relative}`);
        if (file.tooLarge) throw new Error("Cited file is too large to attach to the composer.");
        await chat.getState().addSmartPasteAttachment(file.content, path.relative.split(/[\\/]/).pop() ?? path.relative);
      },
    }));
    actions.push(...authorizedFileActions(target, 10));
  }
  return actions;
}

/** Write Folders have their own live session grant, not a Code Mode workspace
 * root. Every filesystem action must go through the grant-aware backend. */
function writableFolderSession(target: WorkspaceFileTarget | WorkspaceFolderTarget) {
  const sessionId = target.sessionId;
  if (!sessionId || !target.writableRoot) throw new Error("No active session owns this write folder.");
  return { sessionId, root: target.writableRoot };
}

async function writableFolderTargetPath(target: WorkspaceFileTarget | WorkspaceFolderTarget) {
  const { sessionId, root } = writableFolderSession(target);
  return writableFolderPathAction(sessionId, root, target.path, "resolve");
}

function writableFolderTerminalAction(target: WorkspaceFileTarget | WorkspaceFolderTarget, order: number) {
  const sessionId = target.sessionId;
  const codeMode = sessionId ? findCodeModeStore(sessionId) : null;
  const enabled = Boolean(sessionId && codeMode && target.writableRoot);
  return action(target, {
    id: "open-terminal", label: "Open in Terminal", icon: Terminal, category: "workspace", order,
    requiredAuthority: "workspace.shell", enabled,
    disabledReason: enabled ? undefined : "Terminal actions need an active session and write-folder grant.",
    run: async () => {
      const owner = writableFolderSession(target);
      if (!codeMode) throw new Error("This session has no available console.");
      const directory = target.kind === "workspace-folder"
        ? target.path : target.path.split(/[\\/]/).slice(0, -1).join("/");
      // The backend checks the actual canonical folder and the live grant.
      const absolute = await writableFolderPathAction(owner.sessionId, owner.root, directory, "resolve");
      const ui = useSessionUiStore.getState();
      await openPanelDocked("console", owner.sessionId);
      if (!ui.consoleSnapshot?.running) await ui.startConsole(codeMode);
      const shell = useSessionUiStore.getState().consoleSnapshot?.shell ?? "wslBash";
      await useSessionUiStore.getState().submitConsole(consoleCdCommand(shell, copyableWorkspacePath(absolute)));
    },
  });
}

function writableFolderFileActions(target: WorkspaceFileTarget): ContextMenuActionDescriptor[] {
  const sessionId = target.sessionId;
  const chat = sessionId ? findChatHistoryStore(sessionId) : null;
  const enabled = Boolean(sessionId && target.writableRoot);
  const actions: ContextMenuActionDescriptor[] = [];
  if (target.openElement) actions.push(action(target, {
    id: "open", label: "Open", icon: FileText, category: "workspace", order: 0,
    enabled: true, run: () => clickControl(target.openElement!),
  }));
  actions.push(action(target, {
    id: "copy-path", label: "Copy path", icon: Copy, category: "clipboard", order: 10,
    requiredAuthority: "workspace.read", enabled,
    disabledReason: enabled ? undefined : "Write-folder actions need an active session.",
    run: async () => { await navigator.clipboard.writeText(copyableWorkspacePath(await writableFolderTargetPath(target))); },
  }));
  actions.push(action(target, {
    id: "copy-mention", label: "Copy as @-mention", icon: FileText, category: "workspace", order: 20,
    requiredAuthority: "workspace.read", enabled: Boolean(enabled && chat),
    disabledReason: enabled && chat ? undefined : "This write folder has no owning chat to receive its context.",
    run: async () => {
      const owner = writableFolderSession(target);
      if (!chat) throw new Error("This write folder has no owning chat.");
      const preview = await writableFolderFileContent(owner.sessionId, owner.root, target.path);
      if (preview.content === null) throw new Error(preview.message ?? "File contents are unavailable for attachment.");
      const absolute = copyableWorkspacePath(await writableFolderTargetPath(target));
      await navigator.clipboard.writeText(`@${absolute}`);
      await chat.getState().addSmartPasteAttachment(preview.content, target.path.split(/[\\/]/).pop() || target.path);
    },
  }));
  actions.push(writableFolderTerminalAction(target, 30));
  actions.push(action(target, {
    id: "reveal", label: "Reveal in Explorer", icon: FolderOpen, category: "workspace", order: 32,
    requiredAuthority: "workspace.read", enabled,
    disabledReason: enabled ? undefined : "Write-folder actions need an active session.",
    run: async () => { const owner = writableFolderSession(target);
      await writableFolderPathAction(owner.sessionId, owner.root, target.path, "reveal"); },
  }));
  actions.push(action(target, {
    id: "open-default", label: "Open in default app", icon: ExternalLink, category: "workspace", order: 33,
    requiredAuthority: "workspace.read", enabled,
    disabledReason: enabled ? undefined : "Write-folder actions need an active session.",
    run: async () => { const owner = writableFolderSession(target);
      await writableFolderPathAction(owner.sessionId, owner.root, target.path, "open-default"); },
  }));
  return actions;
}

function writableFolderFolderActions(target: WorkspaceFolderTarget): ContextMenuActionDescriptor[] {
  const sessionId = target.sessionId;
  const chat = sessionId ? findChatHistoryStore(sessionId) : null;
  const enabled = Boolean(sessionId && target.writableRoot);
  return [
    action(target, {
      id: "open-folder", label: "Open folder", icon: FolderOpen, category: "workspace", order: 0,
      enabled: target.collapsed,
      disabledReason: target.collapsed ? undefined : "This write folder is already expanded.",
      run: () => { if (!target.collapsed) throw new Error("This write folder is already expanded.");
        clickControl(target.element); },
    }),
    action(target, {
      id: "attach-folder", label: "Attach folder as context", icon: FolderPlus, category: "workspace", order: 10,
      requiredAuthority: "workspace.read", enabled: Boolean(enabled && chat),
      disabledReason: enabled && chat ? undefined : "This write folder has no owning chat to receive its context.",
      run: async () => { if (!chat) throw new Error("This write folder has no owning chat.");
        const absolute = copyableWorkspacePath(await writableFolderTargetPath(target));
        await chat.getState().addSmartPasteAttachment(folderSourceText(absolute), folderSourceLabel(absolute)); },
    }),
    action(target, {
      id: "copy-path", label: "Copy path", icon: Copy, category: "clipboard", order: 20,
      requiredAuthority: "workspace.read", enabled,
      disabledReason: enabled ? undefined : "Write-folder actions need an active session.",
      run: async () => { await navigator.clipboard.writeText(copyableWorkspacePath(await writableFolderTargetPath(target))); },
    }),
    writableFolderTerminalAction(target, 30),
    action(target, {
      id: "reveal", label: "Reveal in Explorer", icon: FolderOpen, category: "workspace", order: 32,
      requiredAuthority: "workspace.read", enabled,
      disabledReason: enabled ? undefined : "Write-folder actions need an active session.",
      run: async () => { const owner = writableFolderSession(target);
        await writableFolderPathAction(owner.sessionId, owner.root, target.path, "reveal"); },
    }),
  ];
}

function treeOperations(target: WorkspaceFileTarget | WorkspaceFolderTarget, sessionId: string | null, codeMode: ReturnType<typeof findCodeModeStore>, order: number) {
  const actions: ContextMenuActionDescriptor[] = [];
  const enabled = Boolean(sessionId && codeMode);
  actions.push(action(target, {
    id: "open-terminal", label: "Open in Terminal", icon: Terminal, category: "workspace", order,
    requiredAuthority: "workspace.shell", enabled, disabledReason: enabled ? undefined : "Terminal actions need an active workspace session.",
    run: async () => {
      const ownerSessionId = sessionId;
      const ownerCodeMode = codeMode;
      if (!ownerSessionId || !ownerCodeMode) throw new Error("Terminal actions need an active workspace session.");
      const targetDir = target.kind === "workspace-folder" ? target.path : target.path.split(/[\\/]/).slice(0, -1).join("/");
      const absolute = await codeModeWorkspaceAbsolutePath(targetDir || ".", ownerSessionId);
      const ui = useSessionUiStore.getState();
      await openPanelDocked("console", ownerSessionId);
      if (!ui.consoleSnapshot?.running) await ui.startConsole(ownerCodeMode);
      const shell = useSessionUiStore.getState().consoleSnapshot?.shell ?? "wslBash";
      await useSessionUiStore.getState().submitConsole(consoleCdCommand(shell, absolute));
    },
  }));
  actions.push(action(target, {
    id: "scope-live-diff", label: "Scope Live Diff here", icon: Diff, category: "workspace", order: order + 1,
    requiredAuthority: "diff.review", enabled, disabledReason: enabled ? undefined : "Live Diff needs an active workspace session.",
    run: () => {
      const ownerSessionId = sessionId;
      const ownerCodeMode = codeMode;
      if (!ownerSessionId || !ownerCodeMode) throw new Error("Live Diff needs an active workspace session.");
      ownerCodeMode.getState().setDiffScope({ path: target.path, kind: target.kind === "workspace-folder" ? "folder" : "file" });
      openLiveDiffSurface(ownerSessionId);
    },
  }));
  actions.push(action(target, {
    id: "reveal", label: "Reveal in Explorer", icon: ExternalLink, category: "workspace", order: order + 2,
    requiredAuthority: "workspace.read", enabled: Boolean(sessionId),
    disabledReason: sessionId ? undefined : "Workspace actions need an active session.",
    run: async () => {
      if (!sessionId) throw new Error("Workspace actions need an active session.");
      await codeModeRevealWorkspacePath(target.path, sessionId);
    },
  }));
  return actions;
}

function folderActions(target: WorkspaceFolderTarget): ContextMenuActionDescriptor[] {
  if (target.writableRoot) return writableFolderFolderActions(target);
  const sessionId = sessionFor(target);
  const chat = sessionId ? findChatHistoryStore(sessionId) : null;
  const codeMode = sessionId ? findCodeModeStore(sessionId) : null;
  return [
    action(target, {
      id: "open-folder", label: "Open folder", icon: FolderOpen, category: "workspace", order: 0,
      enabled: target.collapsed, disabledReason: target.collapsed ? undefined : "This folder is already open in the workspace tree.",
      run: () => {
        if (!target.collapsed) throw new Error("This folder is already open in the workspace tree.");
        clickControl(target.element);
      },
    }),
    action(target, {
      id: "attach-folder", label: "Attach folder as context", icon: FolderPlus, category: "workspace", order: 10,
      requiredAuthority: "workspace.read", enabled: Boolean(chat),
      disabledReason: chat ? undefined : "This folder has no owning chat to receive its context.",
      run: async () => {
        if (!chat) throw new Error("This folder has no owning chat to receive its context.");
        await chat.getState().addSmartPasteAttachment(folderSourceText(target.path), folderSourceLabel(target.path));
      },
    }),
    action(target, {
      id: "copy-path", label: "Copy path", icon: Copy, category: "clipboard", order: 20,
      requiredAuthority: "workspace.read", enabled: Boolean(sessionId),
      disabledReason: sessionId ? undefined : "Workspace actions need an active session.",
      run: async () => {
        if (!sessionId) throw new Error("Workspace actions need an active session.");
        await navigator.clipboard.writeText(await codeModeWorkspaceAbsolutePath(target.path, sessionId));
      },
    }),
    ...treeOperations(target, sessionId, codeMode, 30),
  ];
}

function chatActions(target: ChatMessageTarget): ContextMenuActionDescriptor[] {
  const actions: ContextMenuActionDescriptor[] = [];
  const copy = visibleControl(target.element, "button[data-chat-copy-button]");
  const edit = visibleControl(target.element, "button[data-chat-edit-button]");
  const regenerate = visibleControl(target.element, "button[data-chat-regenerate-button]");
  const streaming = target.element.dataset.chatMessageStatus === "streaming";
  const noModel = target.element.dataset.chatMessageNoModel === "true";
  if (copy) actions.push(controlAction(target, copy, "copy-message", "Copy message", Copy, "chat", 0, streaming ? "Wait for the message to finish before copying." : undefined));
  if (target.selectedText) actions.push(copySelectedText(target));
  if (target.selectedText) actions.push(addSelectionToComposer(target));
  if (edit) actions.push(controlAction(target, edit, "edit-message", "Edit message", FileText, "chat", 20, "This message cannot be edited while its current action is pending."));
  if (regenerate) actions.push(controlAction(target, regenerate, "regenerate", "Regenerate", Redo2, "chat", 30,
    streaming ? "Wait for the response to finish before regenerating." : noModel ? "This message has no model response to regenerate." : undefined));
  actions.push(refreshDisplay(target));
  return actions;
}

function localModelActions(target: LocalModelTarget): ContextMenuActionDescriptor[] {
  return [
    action(target, {
      id: "reveal-model", label: "Reveal in File Explorer", icon: FolderOpen,
      category: "workspace", order: 0, enabled: true,
      run: () => invoke<void>("model_control_reveal_model", { modelId: target.modelId }),
    }),
    action(target, {
      id: "copy-model-id", label: "Copy model filename", icon: Copy,
      category: "clipboard", order: 10, enabled: true,
      run: () => navigator.clipboard.writeText(target.modelId),
    }),
  ];
}

function lexicalRange(target: EditableTarget) {
  const selection = typeof window === "undefined" ? null : window.getSelection();
  if (!target.selectionRange || !selection) return;
  target.editElement.focus();
  selection.removeAllRanges();
  selection.addRange(target.selectionRange);
}

function editingAction(target: EditableTarget, id: string, label: string, icon: ContextMenuActionDescriptor["icon"], order: number, run: () => void | Promise<void>, enabled: boolean, disabledReason: string, shortcut?: string) {
  return action(target, {
    id, label, icon, category: "editor", order, requiredAuthority: id === "paste" ? "clipboard.read" : "clipboard.write",
    shortcut, enabled, disabledReason: enabled ? undefined : disabledReason, run,
  });
}

function editableActions(target: EditableTarget): ContextMenuActionDescriptor[] {
  const editable = target.editElement;
  const canEdit = !((editable as HTMLInputElement).readOnly || (editable as HTMLInputElement).disabled);
  const hasSelection = target.selectionStart !== null && target.selectionEnd !== null
    ? target.selectionEnd > target.selectionStart
    : Boolean(target.selectedText);
  const selectionStart = target.selectionStart ?? 0;
  const selectionEnd = target.selectionEnd ?? selectionStart;
  const selected = target.selectedText;
  const clipboard = typeof navigator === "undefined" ? undefined : navigator.clipboard;
  const actions = [
    editingAction(target, "undo", "Undo", Undo2, 0, () => runHistory(target, false), canEdit, "This editor is read-only.", "Ctrl+Z"),
    editingAction(target, "redo", "Redo", Redo2, 1, () => runHistory(target, true), canEdit, "This editor is read-only.", "Ctrl+Y"),
    editingAction(target, "cut", "Cut", Scissors, 10, async () => {
      if (!hasSelection) throw new Error("Select text before cutting.");
      if (target.editorKind === "lexical") {
        lexicalRange(target);
        if (!document.execCommand("cut")) throw new Error("This editor did not accept the cut command.");
        return;
      }
      await navigator.clipboard.writeText(selected);
      replaceInputSelection(target, "", selectionStart, selectionEnd, "deleteByCut");
    }, canEdit && hasSelection, "Select text before cutting."),
    editingAction(target, "copy", "Copy", Copy, 11, async () => {
      if (!hasSelection) throw new Error("Select text before copying.");
      if (target.editorKind === "lexical") {
        lexicalRange(target);
        if (!document.execCommand("copy")) throw new Error("This editor did not accept the copy command.");
        return;
      }
      await navigator.clipboard.writeText(selected);
    }, hasSelection, "Select text before copying."),
    editingAction(target, "paste", "Paste", Clipboard, 12, () => pasteIntoEditable(target), canEdit && (isTauri() || Boolean(clipboard?.read || clipboard?.readText)), "Clipboard access is unavailable for this editor."),
    editingAction(target, "select-all", "Select all", FileText, 20, () => selectAll(target), target.textLength > 0, "There is no text to select.", "Ctrl+A"),
  ];
  return actions;
}

function replaceInputSelection(target: EditableTarget, replacement: string, start: number, end: number, inputType: string) {
  const control = target.editElement as HTMLInputElement | HTMLTextAreaElement;
  control.setRangeText(replacement, start, end, "end");
  const event = new Event("input", { bubbles: true });
  Object.defineProperty(event, "inputType", { value: inputType });
  Object.defineProperty(event, "data", { value: replacement || null });
  control.dispatchEvent(event);
}

function runHistory(target: EditableTarget, redo: boolean) {
  const element = target.editElement;
  element.focus();
  if (target.editorKind === "lexical") {
    const event = new KeyboardEvent("keydown", {
      key: redo ? "y" : "z", ctrlKey: true, shiftKey: false, bubbles: true, cancelable: true,
    });
    if (element.dispatchEvent(event)) throw new Error(`${redo ? "Redo" : "Undo"} is not available in this editor.`);
    return;
  }
  if (typeof document === "undefined" || !document.execCommand(redo ? "redo" : "undo")) {
    throw new Error(`${redo ? "Redo" : "Undo"} is not available in this input.`);
  }
}

async function readClipboardPayload() {
  // WebView2 blocks Clipboard.read() even when the user clicks our custom menu.
  // Ask the trusted Tauri host for plain text instead; do not grant the WebView
  // blanket read permission. Keep the browser path for non-Tauri environments.
  if (isTauri()) {
    return { text: await invoke<string>("context_menu_read_clipboard_text"), html: "" };
  }
  const clipboard = navigator.clipboard;
  if (clipboard.read) {
    const items = await clipboard.read();
    let text = "";
    let html = "";
    for (const item of items) {
      if (item.types.includes("text/plain")) text = await (await item.getType("text/plain")).text();
      if (item.types.includes("text/html")) html = await (await item.getType("text/html")).text();
    }
    if (text || html) return { text, html };
  }
  if (clipboard.readText) return { text: await clipboard.readText(), html: "" };
  throw new Error("Clipboard read access is unavailable.");
}

async function pasteIntoEditable(target: EditableTarget) {
  const payload = await readClipboardPayload();
  if (!payload.text && !payload.html) throw new Error("The clipboard contains no text for this editor.");
  if (target.editorKind !== "lexical") {
    replaceInputSelection(target, payload.text, target.selectionStart ?? 0, target.selectionEnd ?? target.selectionStart ?? 0, "insertFromPaste");
    return;
  }
  lexicalRange(target);
  if (typeof DataTransfer === "undefined") throw new Error("This WebView cannot pass clipboard data to the editor.");
  const clipboardData = new DataTransfer();
  if (payload.text) clipboardData.setData("text/plain", payload.text);
  if (payload.html) clipboardData.setData("text/html", payload.html);
  let event: ClipboardEvent;
  if (typeof ClipboardEvent !== "undefined") {
    event = new ClipboardEvent("paste", { bubbles: true, cancelable: true, clipboardData });
  } else {
    event = new Event("paste", { bubbles: true, cancelable: true }) as ClipboardEvent;
    Object.defineProperty(event, "clipboardData", { value: clipboardData });
  }
  if (target.editElement.dispatchEvent(event)) throw new Error("The Lexical editor did not accept the paste command.");
}

function selectAll(target: EditableTarget) {
  target.editElement.focus();
  if (target.editorKind !== "lexical") {
    (target.editElement as HTMLInputElement | HTMLTextAreaElement).select();
    return;
  }
  const range = document.createRange();
  range.selectNodeContents(target.editElement);
  const selection = window.getSelection();
  selection?.removeAllRanges();
  selection?.addRange(range);
}

function codeEditorActions(target: CodeEditorTarget): ContextMenuActionDescriptor[] {
  const actions: ContextMenuActionDescriptor[] = [];
  if (target.selectedText) actions.push(copySelectedText(target));
  const wrap = visibleControl(target.element, "button[data-code-panel-wrap]");
  const preview = visibleControl(target.element, "button[data-code-render-toggle]");
  const expand = visibleControl(target.element, "button[data-center-stage-expand='code']");
  if (wrap) actions.push(controlAction(target, wrap, "toggle-wrap", wrap.getAttribute("title") || "Toggle line wrapping", Code2, "editor", 20));
  if (preview) actions.push(controlAction(target, preview, "toggle-preview", preview.getAttribute("title") || "Toggle preview", FileText, "editor", 21));
  if (expand) actions.push(controlAction(target, expand, "expand-code", "Expand code", ExternalLink, "editor", 22));
  if (target.path && sessionFor(target)) {
    actions.push(...authorizedFileActions(target, 30));
  }
  return actions;
}

function diffActions(target: DiffTarget): ContextMenuActionDescriptor[] {
  const actions: ContextMenuActionDescriptor[] = [];
  if (target.selectedText) actions.push(copySelectedText(target));
  const controls = [...target.element.querySelectorAll<HTMLElement>("button[data-live-diff-action]")];
  for (const control of controls) {
    const tone = control.dataset.liveDiffAction;
    if (tone === "accept") actions.push(controlAction(target, control, "accept-diff", "Accept change", Check, "editor", 10));
    else if (tone === "reject") actions.push(controlAction(target, control, "reject-diff", "Reject change", X, "editor", 11));
    else if (tone === "undo") actions.push(controlAction(target, control, "undo-diff", "Undo change", Undo2, "editor", 12));
  }
  for (const [selector, id, label] of [
    ["button[data-git-diff-load-file]", "load-diff", "Load diff"],
    ["button[data-git-diff-retry-file]", "retry-diff", "Retry diff"],
  ]) {
    const control = visibleControl(target.element, selector);
    if (control) actions.push(controlAction(target, control, id, label, Diff, "editor", 14));
  }
  const sessionId = sessionFor(target);
  const codeMode = sessionId ? findCodeModeStore(sessionId) : null;
  if (codeMode && sessionId) actions.push(action(target, {
    id: "scope-live-diff", label: "Scope Live Diff here", icon: Diff, category: "editor", order: 20,
    requiredAuthority: "diff.review", enabled: true,
    run: () => { codeMode.getState().setDiffScope({ path: target.path, kind: "file" }); openLiveDiffSurface(sessionId); },
  }));
  return actions;
}

function panelTabActions(target: PanelTabTarget): ContextMenuActionDescriptor[] {
  const sessionId = sessionFor(target);
  const planStore = usePlanArtifactStore.getState();
  const current = target.closeableTabs.find((tab) => tab.id === target.tabId);
  const others = target.closeableTabs.filter((tab) => tab.id !== target.tabId);
  const actions: ContextMenuActionDescriptor[] = [];
  if (current && (sessionId || target.source === "workspace")) actions.push(action(target, {
    id: "close-tab", label: "Close tab", icon: X, category: "panel", order: 0,
    requiredAuthority: "panel.close", enabled: true,
    run: () => target.source === "workspace" ? current.control.click() : planStore.closeArtifact(sessionId!, current.id),
  }));
  if (others.length && (sessionId || target.source === "workspace")) actions.push(action(target, {
    id: "close-other-tabs", label: "Close other tabs", icon: X, category: "panel", order: 1,
    requiredAuthority: "panel.close", enabled: true,
    run: () => { for (const tab of others) {
      if (target.source === "workspace") tab.control.click();
      else planStore.closeArtifact(sessionId!, tab.id);
    } },
  }));
  return actions;
}

function panelActions(target: PanelTarget): ContextMenuActionDescriptor[] {
  const sessionId = sessionFor(target);
  const panelId = target.panelId;
  if (!sessionId || !isPanelId(panelId)) return [];
  const actions: ContextMenuActionDescriptor[] = [action(target, {
    id: "close-panel", label: "Close panel", icon: X, category: "panel", order: 0,
    requiredAuthority: "panel.close", enabled: true,
    run: () => closePanel(panelId, sessionId),
  })];
  if (target.mode === "docked") actions.push(action(target, {
    id: "pop-out-panel", label: "Pop out panel", icon: ExternalLink, category: "panel", order: 1,
    enabled: true, run: async () => { await detachPanel(panelId, sessionId); },
  }));
  const dock = visibleControl(target.element, `button[data-panel-dock='${panelId}']`);
  if (dock && target.mode === "detached") actions.push(action(target, {
    id: "dock-panel", label: "Dock panel", icon: FolderOpen, category: "panel", order: 2,
    enabled: true, run: async () => { await requestDockFromDetached(panelId, sessionId); },
  }));
  return actions;
}

function noActions(target: ContextMenuTarget): ContextMenuActionDescriptor[] {
  return [action(target, {
    id: "no-actions", label: "No actions available here", icon: X, category: "navigation", order: 0,
    enabled: false, disabledReason: "This Code Dweller surface has no context actions.", run: () => undefined,
  })];
}

const resolvers: ResolverMap = {
  "workspace-file": workspaceFileActions,
  "workspace-folder": folderActions,
  "chat-message": chatActions,
  "selected-text": (target) => [copySelectedText(target), addSelectionToComposer(target)],
  "local-model": localModelActions,
  editable: editableActions,
  url: (target: UrlTarget) => {
    const safe = (() => { try { return ["http:", "https:"].includes(new URL(target.href).protocol); } catch { return false; } })();
    return [
      ...(safe ? [action(target, {
        id: "open-url", label: "Open link", icon: ExternalLink, category: "navigation", order: 0,
        requiredAuthority: "browser.open", enabled: true, run: () => openUrl(target.href),
      })] : []),
      action(target, {
        id: "copy-address", label: "Copy link address", icon: Link, category: "clipboard", order: 1,
        requiredAuthority: "clipboard.write", enabled: true, run: () => navigator.clipboard.writeText(target.href),
      }),
    ];
  },
  "code-editor": codeEditorActions,
  diff: diffActions,
  "panel-tab": panelTabActions,
  panel: panelActions,
  "empty-panel": noActions,
};

export function resolveContextMenuActions(target: ContextMenuTarget): ContextMenuActionDescriptor[] {
  const actions = resolvers[target.kind](target as never).filter((candidate) => candidate.targetPredicate(target));
  return (actions.length ? actions : noActions(target)).sort((left, right) => left.order - right.order);
}

export async function dispatchContextMenuAction(target: ContextMenuTarget, actionId: string): Promise<void> {
  if (!target.element.isConnected) throw new Error("The context menu target is no longer available.");
  if (target.kind !== "selected-text") {
    const current = resolveContextMenuTarget(target.element);
    if (current && contextMenuTargetKey(current) !== contextMenuTargetKey(target)) {
      throw new Error("The context menu target changed before this action ran.");
    }
  }
  const action = resolveContextMenuActions(target).find((candidate) => candidate.id === actionId);
  if (!action || !action.targetPredicate(target)) throw new Error("This context menu action is no longer available.");
  if (!action.enabled) throw new Error(action.disabledReason ?? "This action is unavailable.");
  await action.run();
}
