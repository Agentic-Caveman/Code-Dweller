import TestRenderer, { act } from "react-test-renderer";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { ContextMenuProvider, useContextMenu } from "./ContextMenuProvider";
import { dispatchContextMenuAction, resolveContextMenuActions } from "./registry";
import type { ContextMenuTarget } from "./types";

const mocks = vi.hoisted(() => ({
  authorizedSourcePath: vi.fn(),
  workspaceAbsolutePath: vi.fn(),
  readWorkspaceFile: vi.fn(),
  readUserCitationFile: vi.fn(),
  actOnUserCitationFile: vi.fn(),
  revealWorkspacePath: vi.fn(),
  openDefault: vi.fn(),
  findCodeModeStore: vi.fn(),
  findChatHistoryStore: vi.fn(),
  openLiveDiffSurface: vi.fn(),
  openUrl: vi.fn(),
  closePanel: vi.fn(),
  detachPanel: vi.fn(),
  requestDockFromDetached: vi.fn(),
  closeArtifact: vi.fn(),
  isTauri: vi.fn(() => false),
  nativeInvoke: vi.fn(),
  writablePathAction: vi.fn(),
  writableFileContent: vi.fn(),
  openPanelDocked: vi.fn(),
  submitConsole: vi.fn(),
}));

vi.mock("@tauri-apps/api/core", () => ({ isTauri: mocks.isTauri }));
vi.mock("../../diagnostics/transitionInstrumentation", () => ({ invoke: mocks.nativeInvoke }));

vi.mock("../../lib/sourceFileActions", () => ({ authorizedSourcePath: mocks.authorizedSourcePath }));
vi.mock("../../ipc/workspaceLocations", () => ({
  writableFolderPathAction: mocks.writablePathAction,
  writableFolderFileContent: mocks.writableFileContent,
}));
vi.mock("../../ipc/codeMode", () => ({
  codeModeWorkspaceAbsolutePath: mocks.workspaceAbsolutePath,
  codeModeReadWorkspaceFile: mocks.readWorkspaceFile,
  codeModeReadUserCitationFile: mocks.readUserCitationFile,
  codeModeActOnUserCitationFile: mocks.actOnUserCitationFile,
  codeModeRevealWorkspacePath: mocks.revealWorkspacePath,
  codeModeOpenWorkspaceFileDefault: mocks.openDefault,
}));
vi.mock("../../stores/codeModeStore", () => ({ findCodeModeStore: mocks.findCodeModeStore }));
vi.mock("../../stores/chatHistoryStore", () => ({ findChatHistoryStore: mocks.findChatHistoryStore }));
vi.mock("../../stores/sessionUiStore", () => ({ useSessionUiStore: { getState: () => ({
  consoleSnapshot: { running: true, shell: "powerShell" },
  startConsole: vi.fn(), submitConsole: mocks.submitConsole, activeSessionId: "session-1",
}) } }));
vi.mock("../../lib/openWorkspaceSurface", () => ({ openLiveDiffSurface: mocks.openLiveDiffSurface }));
vi.mock("@tauri-apps/plugin-opener", () => ({ openUrl: mocks.openUrl }));
vi.mock("../../panels/panelController", () => ({
  openPanelDocked: mocks.openPanelDocked,
  closePanel: mocks.closePanel,
  detachPanel: mocks.detachPanel,
  requestDockFromDetached: mocks.requestDockFromDetached,
}));
vi.mock("../../stores/planArtifactStore", () => ({ usePlanArtifactStore: { getState: () => ({ closeArtifact: mocks.closeArtifact }) } }));

let renderer: TestRenderer.ReactTestRenderer;
const writeText = vi.fn();
const readText = vi.fn();
const clipboard: { writeText: typeof writeText; readText: typeof readText; read?: ReturnType<typeof vi.fn> } = { writeText, readText };
const copyButton = { isConnected: true, disabled: false, click: vi.fn(), getAttribute: () => null } as unknown as HTMLElement;
const editButton = { isConnected: true, disabled: true, click: vi.fn(), getAttribute: () => null } as unknown as HTMLElement;
const regenerateButton = { isConnected: true, disabled: false, click: vi.fn(), getAttribute: () => null } as unknown as HTMLElement;
const acceptButton = { isConnected: true, disabled: false, dataset: { liveDiffAction: "accept" }, click: vi.fn(), getAttribute: () => null } as unknown as HTMLElement;
const rejectButton = { isConnected: true, disabled: false, dataset: { liveDiffAction: "reject" }, click: vi.fn(), getAttribute: () => null } as unknown as HTMLElement;
const setDiffScope = vi.fn();
const codeModeStore = {
  getState: () => ({ setDiffScope }),
};
const attachment = vi.fn().mockResolvedValue(undefined);
const chatStore = { getState: () => ({ addSmartPasteAttachment: attachment }) };

function element(selectors: Record<string, HTMLElement | null> = {}, all: Record<string, HTMLElement[]> = {}) {
  return {
    isConnected: true,
    dataset: {},
    click: vi.fn(),
    focus: vi.fn(),
    querySelector: (selector: string) => selectors[selector] ?? null,
    querySelectorAll: (selector: string) => all[selector] ?? [],
    getAttribute: vi.fn(() => null),
  } as unknown as HTMLElement;
}

function button(disabled = false) {
  return { isConnected: true, disabled, click: vi.fn(), getAttribute: () => null } as unknown as HTMLElement;
}

function Launcher({ target, focusFirst = false }: { target: ContextMenuTarget; focusFirst?: boolean }) {
  const menu = useContextMenu();
  return <button onClick={() => menu.openContextMenu(target, {
    x: 36, y: 54, targetElement: target.element, focusFirst,
  })}>open</button>;
}

function MenuSwitcher({ first, second }: { first: ContextMenuTarget; second: ContextMenuTarget }) {
  const menu = useContextMenu();
  const open = (target: ContextMenuTarget) => menu.openContextMenu(target, { x: 20, y: 30, targetElement: target.element });
  return <>
    <button onClick={() => open(first)}>first</button>
    <button onClick={() => open(second)}>second</button>
  </>;
}

beforeEach(() => {
  mocks.isTauri.mockReturnValue(false);
  mocks.nativeInvoke.mockReset();
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  clipboard.read = undefined;
  vi.stubGlobal("navigator", { clipboard });
  writeText.mockResolvedValue(undefined);
  readText.mockResolvedValue("clipboard text");
  mocks.authorizedSourcePath.mockResolvedValue({ relative: "src/App.tsx", absolute: "E:/repo/src/App.tsx" });
  mocks.workspaceAbsolutePath.mockResolvedValue("E:/repo/src");
  mocks.readWorkspaceFile.mockResolvedValue({ content: "export const app = true;" });
  mocks.readUserCitationFile.mockResolvedValue({ content: "table { border: 0 }", tooLarge: false });
  mocks.actOnUserCitationFile.mockResolvedValue(undefined);
  mocks.revealWorkspacePath.mockResolvedValue(undefined);
  mocks.openDefault.mockResolvedValue(undefined);
  mocks.writablePathAction.mockReset().mockImplementation(async (_sessionId: string, root: string, relative: string) =>
    relative ? `${root}\\${relative.replaceAll("/", "\\")}` : root);
  mocks.writableFileContent.mockReset().mockResolvedValue({ content: "hello from grant", message: null });
  mocks.openPanelDocked.mockReset().mockResolvedValue(undefined);
  mocks.submitConsole.mockReset().mockResolvedValue(undefined);
  mocks.findCodeModeStore.mockReturnValue(codeModeStore);
  mocks.findChatHistoryStore.mockReturnValue(chatStore);
  mocks.openLiveDiffSurface.mockReturnValue(undefined);
  mocks.openUrl.mockResolvedValue(undefined);
  mocks.closePanel.mockResolvedValue(undefined);
  mocks.detachPanel.mockResolvedValue(undefined);
  mocks.requestDockFromDetached.mockResolvedValue(undefined);
});

afterEach(() => {
  act(() => renderer?.unmount());
  vi.clearAllMocks();
  vi.unstubAllGlobals();
});

test("folder actions expand, attach a non-authorizing folder reference, and scope Live Diff", async () => {
  const folderElement = element();
  const target = {
    kind: "workspace-folder", element: folderElement, path: "docs", name: "docs", collapsed: true,
    sessionId: "session-1",
  } as ContextMenuTarget;
  const ids = resolveContextMenuActions(target).map((action) => action.id);
  expect(ids).toEqual(["open-folder", "attach-folder", "copy-path", "open-terminal", "scope-live-diff", "reveal"]);

  await dispatchContextMenuAction(target, "open-folder");
  await dispatchContextMenuAction(target, "attach-folder");
  await dispatchContextMenuAction(target, "scope-live-diff");
  expect(folderElement.click).toHaveBeenCalledOnce();
  expect(attachment).toHaveBeenCalledWith(expect.stringContaining("[ATTACHED FOLDER]"), "docs/");
  expect(mocks.findCodeModeStore).toHaveBeenCalledWith("session-1");
  expect(setDiffScope).toHaveBeenCalledWith({ path: "docs", kind: "folder" });
  expect(mocks.openLiveDiffSurface).toHaveBeenCalledWith("session-1");
});

test("write-folder root uses shared menu but scoped path validation, not workspace root", async () => {
  const toggle = element();
  const target = {
    kind: "workspace-folder", element: toggle, path: "", name: "scoped", collapsed: true,
    writableRoot: "E:\\extra\\scoped", sessionId: "sess-main",
  } as ContextMenuTarget;
  expect(resolveContextMenuActions(target).map((item) => item.id)).toEqual([
    "open-folder", "attach-folder", "copy-path", "open-terminal", "reveal",
  ]);
  await dispatchContextMenuAction(target, "open-folder");
  await dispatchContextMenuAction(target, "attach-folder");
  await dispatchContextMenuAction(target, "copy-path");
  await dispatchContextMenuAction(target, "reveal");
  expect(toggle.click).toHaveBeenCalledOnce();
  expect(mocks.writablePathAction).toHaveBeenCalledWith("sess-main", "E:\\extra\\scoped", "", "resolve");
  expect(mocks.writablePathAction).toHaveBeenCalledWith("sess-main", "E:\\extra\\scoped", "", "reveal");
  expect(writeText).toHaveBeenCalledWith("E:\\extra\\scoped");
  expect(attachment).toHaveBeenCalledWith(expect.stringContaining("[ATTACHED FOLDER]"), "scoped/");
  expect(mocks.workspaceAbsolutePath).not.toHaveBeenCalled();
  expect(mocks.revealWorkspacePath).not.toHaveBeenCalled();
  expect(mocks.openLiveDiffSurface).not.toHaveBeenCalled();
});

test("write-folder file actions do not use workspace file APIs or cross a revoked grant", async () => {
  const fileElement = element();
  const target = {
    kind: "workspace-file", element: fileElement, path: "nested/file.ts", source: "writable-folder",
    writableRoot: "E:\\extra\\scoped", sessionId: "sess-main", openElement: fileElement,
  } as ContextMenuTarget;
  expect(resolveContextMenuActions(target).map((item) => item.id)).toEqual([
    "open", "copy-path", "copy-mention", "open-terminal", "reveal", "open-default",
  ]);
  await dispatchContextMenuAction(target, "open");
  await dispatchContextMenuAction(target, "copy-mention");
  await dispatchContextMenuAction(target, "open-default");
  await dispatchContextMenuAction(target, "open-terminal");
  await dispatchContextMenuAction(target, "copy-path");
  expect(fileElement.click).toHaveBeenCalledOnce();
  expect(mocks.writableFileContent).toHaveBeenCalledWith("sess-main", "E:\\extra\\scoped", "nested/file.ts");
  expect(mocks.writablePathAction).toHaveBeenCalledWith("sess-main", "E:\\extra\\scoped", "nested/file.ts", "open-default");
  expect(mocks.writablePathAction).toHaveBeenCalledWith("sess-main", "E:\\extra\\scoped", "nested", "resolve");
  expect(mocks.openPanelDocked).toHaveBeenCalledWith("console", "sess-main");
  expect(mocks.submitConsole).toHaveBeenCalledWith("Set-Location -LiteralPath 'E:\\extra\\scoped\\nested'");
  expect(attachment).toHaveBeenCalledWith("hello from grant", "file.ts");
  expect(writeText).toHaveBeenCalledWith("@E:\\extra\\scoped\\nested\\file.ts");
  expect(writeText).toHaveBeenCalledWith("E:\\extra\\scoped\\nested\\file.ts");
  expect(mocks.readWorkspaceFile).not.toHaveBeenCalled();
  expect(mocks.workspaceAbsolutePath).not.toHaveBeenCalled();
  expect(mocks.revealWorkspacePath).not.toHaveBeenCalled();
  expect(mocks.openLiveDiffSurface).not.toHaveBeenCalled();
  mocks.writablePathAction.mockRejectedValueOnce(new Error("Folder is not an active write grant"));
  await expect(dispatchContextMenuAction(target, "copy-path")).rejects.toThrow("Folder is not an active write grant");
});

test("tree file actions open the existing row and attach its authorized contents as an @ reference", async () => {
  const fileElement = element();
  const target = {
    kind: "workspace-file", element: fileElement, path: "src/App.tsx", source: "tree",
    sessionId: "session-1", openElement: fileElement,
  } as ContextMenuTarget;
  await dispatchContextMenuAction(target, "open");
  await dispatchContextMenuAction(target, "copy-mention");

  expect(fileElement.click).toHaveBeenCalledOnce();
  expect(writeText).toHaveBeenCalledWith("@src/App.tsx");
  expect(mocks.readWorkspaceFile).toHaveBeenCalledWith("src/App.tsx", "session-1");
  expect(attachment).toHaveBeenCalledWith("export const app = true;", "App.tsx");
});

test("file-reference path actions use authorization and surface denial through the dispatcher", async () => {
  const target = {
    kind: "workspace-file", element: element(), path: "src/App.tsx", source: "reference",
    sessionId: "session-1", openElement: button(),
  } as ContextMenuTarget;
  await dispatchContextMenuAction(target, "copy-relative-path");
  expect(mocks.authorizedSourcePath).toHaveBeenCalledWith("src/App.tsx", "session-1");
  expect(writeText).toHaveBeenCalledWith("src/App.tsx");
  await dispatchContextMenuAction(target, "copy-mention");
  expect(mocks.readUserCitationFile).toHaveBeenCalledWith("E:/repo/src/App.tsx", "session-1");
  expect(attachment).toHaveBeenCalledWith("table { border: 0 }", "App.tsx");

  mocks.authorizedSourcePath.mockRejectedValueOnce(new Error("Outside authorized workspace."));
  await expect(dispatchContextMenuAction(target, "reveal")).rejects.toThrow("Outside authorized workspace.");
});

test("Copy full path strips the Windows verbatim prefix after authorized resolution", async () => {
  const target = {
    kind: "workspace-file", element: element(), path: "the_cave/handoff.md", source: "reference",
    sessionId: "session-1", openElement: button(),
  } as ContextMenuTarget;
  mocks.authorizedSourcePath.mockResolvedValueOnce({
    relative: "the_cave/handoff.md", absolute: "\\\\?\\E:\\flint_standalone\\the_cave\\handoff.md",
  });
  await dispatchContextMenuAction(target, "copy-full-path");
  expect(mocks.authorizedSourcePath).toHaveBeenCalledWith("the_cave/handoff.md", "session-1");
  expect(writeText).toHaveBeenCalledWith("E:\\flint_standalone\\the_cave\\handoff.md");

  mocks.authorizedSourcePath.mockRejectedValueOnce(new Error("Outside authorized workspace."));
  await expect(dispatchContextMenuAction(target, "copy-full-path")).rejects.toThrow("Outside authorized workspace.");
  expect(writeText).toHaveBeenCalledTimes(1);
});

test("user-clicked files use the user citation viewer for right-click OS actions, including delegated reports", async () => {
  const target = {
    kind: "workspace-file", element: element(), path: "E:/experimental/src/App.css", source: "reference",
    sessionId: "session-1", openElement: button(),
  } as ContextMenuTarget;
  mocks.authorizedSourcePath.mockResolvedValue({
    relative: "E:/experimental/src/App.css", absolute: "E:/experimental/src/App.css", additional: true,
  });
  expect(resolveContextMenuActions(target).map((entry) => entry.id)).toEqual([
    "open", "copy-mention", "reveal", "open-default", "copy-relative-path",
  ]);
  await dispatchContextMenuAction(target, "reveal");
  await dispatchContextMenuAction(target, "open-default");
  await dispatchContextMenuAction(target, "copy-relative-path");
  await dispatchContextMenuAction(target, "copy-mention");
  expect(mocks.actOnUserCitationFile).toHaveBeenNthCalledWith(1,
    "E:/experimental/src/App.css", "session-1", "reveal");
  expect(mocks.actOnUserCitationFile).toHaveBeenNthCalledWith(2,
    "E:/experimental/src/App.css", "session-1", "open-default");
  expect(writeText).toHaveBeenCalledWith("E:/experimental/src/App.css");
  expect(writeText).toHaveBeenCalledWith("@E:/experimental/src/App.css");
  expect(mocks.readUserCitationFile).toHaveBeenCalledWith("E:/experimental/src/App.css", "session-1");
  expect(attachment).toHaveBeenCalledWith("table { border: 0 }", "App.css");
});

test("chat menu exposes only existing legal controls and keeps their disabled state", async () => {
  const messageElement = element({
    "button[data-chat-copy-button]": copyButton,
    "button[data-chat-edit-button]": editButton,
    "button[data-chat-regenerate-button]": regenerateButton,
  });
  const target = {
    kind: "chat-message", element: messageElement, sessionId: "session-1", messageId: "message-1",
    selectedText: "selected", selectedCopyText: "selected markdown",
  } as ContextMenuTarget;
  const actions = resolveContextMenuActions(target);
  expect(actions.map((action) => action.id)).toEqual(["copy-message", "copy-selection", "add-to-composer", "edit-message", "regenerate", "refresh-display"]);
  expect(actions.find((action) => action.id === "edit-message")).toMatchObject({ enabled: false, disabledReason: expect.any(String) });

  await dispatchContextMenuAction(target, "copy-message");
  await expect(dispatchContextMenuAction(target, "edit-message")).rejects.toThrow();
  expect(copyButton.click).toHaveBeenCalledOnce();
  expect(editButton.click).not.toHaveBeenCalled();
});

test("selected message text goes to the owning composer without sending", async () => {
  const dispatchEvent = vi.fn();
  vi.stubGlobal("window", { dispatchEvent });
  vi.stubGlobal("CustomEvent", class { type: string; detail: unknown;
    constructor(type: string, options: { detail: unknown }) { this.type = type; this.detail = options.detail; }
  });
  const target = { kind: "chat-message", element: element(), sessionId: "session-1", messageId: "message-1",
    selectedText: "selected reply", selectedCopyText: "selected reply" } as ContextMenuTarget;
  await dispatchContextMenuAction(target, "add-to-composer");
  expect(dispatchEvent).toHaveBeenCalledWith(expect.objectContaining({
    type: "code-dweller:add-to-composer", detail: { sessionId: "session-1", text: "selected reply" },
  }));
  const plain = { kind: "selected-text", element: element(), sessionId: "session-1",
    selectedText: "specific excerpt", copyText: "specific excerpt" } as ContextMenuTarget;
  await dispatchContextMenuAction(plain, "add-to-composer");
  expect(dispatchEvent).toHaveBeenCalledTimes(2);
});

test("chat message refresh action reloads the display", async () => {
  const reload = vi.fn();
  vi.stubGlobal("window", { location: { reload } });
  const target = { kind: "chat-message", element: element(), sessionId: "session-1",
    messageId: "message-1", selectedText: "", selectedCopyText: "" } as ContextMenuTarget;
  await dispatchContextMenuAction(target, "refresh-display");
  expect(reload).toHaveBeenCalledOnce();
});

test("local model context menu reveals the catalog entry through a validated host command", async () => {
  const target = { kind: "local-model", element: element(), sessionId: "session-1",
    modelId: "models/interesting.gguf" } as ContextMenuTarget;
  expect(resolveContextMenuActions(target).map((action) => action.id)).toEqual(["reveal-model", "copy-model-id"]);
  await dispatchContextMenuAction(target, "reveal-model");
  expect(mocks.nativeInvoke).toHaveBeenCalledWith("model_control_reveal_model", { modelId: "models/interesting.gguf" });
  await dispatchContextMenuAction(target, "copy-model-id");
  expect(writeText).toHaveBeenCalledWith("models/interesting.gguf");
});

test("URL open uses the safe opener and unsafe schemes are copy-only", async () => {
  const safe = { kind: "url", element: element() as unknown as HTMLAnchorElement, href: "https://example.test/docs", sessionId: "session-1" } as ContextMenuTarget;
  await dispatchContextMenuAction(safe, "open-url");
  await dispatchContextMenuAction(safe, "copy-address");
  expect(mocks.openUrl).toHaveBeenCalledWith("https://example.test/docs");
  expect(writeText).toHaveBeenCalledWith("https://example.test/docs");

  const unsafe = { ...safe, href: "javascript:alert(1)" } as ContextMenuTarget;
  expect(resolveContextMenuActions(unsafe).map((action) => action.id)).toEqual(["copy-address"]);
  await expect(dispatchContextMenuAction(unsafe, "open-url")).rejects.toThrow();
});

test("diff actions dispatch only the existing controls present on the targeted row", async () => {
  const row = element({}, { "button[data-live-diff-action]": [acceptButton, rejectButton] });
  const target = { kind: "diff", element: row, path: "src/App.tsx", state: "pending", sessionId: "session-1", selectedText: "", selectedCopyText: "" } as ContextMenuTarget;
  await dispatchContextMenuAction(target, "accept-diff");
  await dispatchContextMenuAction(target, "reject-diff");
  expect(acceptButton.click).toHaveBeenCalledOnce();
  expect(rejectButton.click).toHaveBeenCalledOnce();
});

test("Code actions reuse the visible source, preview, wrap, and expand controls", async () => {
  const wrap = button();
  const preview = button();
  const expand = button();
  const code = element({
    "button[data-code-panel-wrap]": wrap,
    "button[data-code-render-toggle]": preview,
    "button[data-center-stage-expand='code']": expand,
  });
  const target = {
    kind: "code-editor", element: code, path: "src/App.tsx", sessionId: "session-1",
    selectedText: "selected", selectedCopyText: "selected markdown",
  } as ContextMenuTarget;
  const ids = resolveContextMenuActions(target).map((action) => action.id);
  expect(ids).toContain("copy-selection");
  expect(ids).toContain("toggle-wrap");
  expect(ids).toContain("toggle-preview");
  expect(ids).toContain("expand-code");
  await dispatchContextMenuAction(target, "toggle-wrap");
  expect(wrap.click).toHaveBeenCalledOnce();
});

test("artifact tab actions close only closeable tabs in their existing tab strip", async () => {
  const target = {
    kind: "panel-tab", element: element(), tabElement: element(), tabContainer: element(),
    tabId: "plan-1", sessionId: "session-1",
    closeableTabs: [{ id: "plan-1", control: button() }, { id: "file-2", control: button() }],
  } as unknown as ContextMenuTarget;
  await dispatchContextMenuAction(target, "close-tab");
  await dispatchContextMenuAction(target, "close-other-tabs");
  expect(mocks.closeArtifact).toHaveBeenNthCalledWith(1, "session-1", "plan-1");
  expect(mocks.closeArtifact).toHaveBeenNthCalledWith(2, "session-1", "file-2");
  expect(mocks.closeArtifact).toHaveBeenCalledTimes(2);
});

test("workspace tab actions use the live tab close controls", async () => {
  const current = button();
  const other = button();
  const target = {
    kind: "panel-tab", source: "workspace", element: element(), tabElement: element(), tabContainer: element(),
    tabId: "diff", sessionId: null,
    closeableTabs: [{ id: "diff", control: current }, { id: "projectRoot", control: other }],
  } as unknown as ContextMenuTarget;
  await dispatchContextMenuAction(target, "close-other-tabs");
  await dispatchContextMenuAction(target, "close-tab");
  expect(other.click).toHaveBeenCalledOnce();
  expect(current.click).toHaveBeenCalledOnce();
  expect(mocks.closeArtifact).not.toHaveBeenCalled();
});

test("panel actions use the existing close, detach, and dock APIs", async () => {
  const dock = button();
  const docked: ContextMenuTarget = { kind: "panel", element: element(), panelId: "files", mode: "docked", sessionId: "session-1" };
  await dispatchContextMenuAction(docked, "close-panel");
  await dispatchContextMenuAction(docked, "pop-out-panel");
  const detached: ContextMenuTarget = {
    kind: "panel", element: element({ "button[data-panel-dock='files']": dock }), panelId: "files", mode: "detached", sessionId: "session-1",
  };
  await dispatchContextMenuAction(detached, "dock-panel");
  expect(mocks.closePanel).toHaveBeenCalledWith("files", "session-1");
  expect(mocks.detachPanel).toHaveBeenCalledWith("files", "session-1");
  expect(mocks.requestDockFromDetached).toHaveBeenCalledWith("files", "session-1");
});

test("text inputs use their native selection and change events for copy, cut, paste, and select all", async () => {
  let value = "alpha";
  const input = {
    isConnected: true,
    disabled: false,
    readOnly: false,
    value,
    selectionStart: 1,
    selectionEnd: 3,
    select: vi.fn(),
    focus: vi.fn(),
    setRangeText: vi.fn((replacement: string, start: number, end: number) => {
      value = value.slice(0, start) + replacement + value.slice(end);
      input.value = value;
    }),
    dispatchEvent: vi.fn(),
  } as unknown as HTMLInputElement;
  const target = {
    kind: "editable", element: input, editElement: input, editorKind: "input", isComposer: false,
    sessionId: "session-1", selectionStart: 1, selectionEnd: 3, selectedText: "lp", selectionRange: null, textLength: 5,
  } as ContextMenuTarget;

  await dispatchContextMenuAction(target, "copy");
  await dispatchContextMenuAction(target, "cut");
  expect(writeText).toHaveBeenNthCalledWith(1, "lp");
  expect(input.setRangeText).toHaveBeenCalledWith("", 1, 3, "end");
  expect(input.dispatchEvent).toHaveBeenCalledWith(expect.objectContaining({ type: "input", inputType: "deleteByCut" }));

  await dispatchContextMenuAction({ ...target, selectionStart: 1, selectionEnd: 2 } as ContextMenuTarget, "paste");
  expect(readText).toHaveBeenCalledOnce();
  expect(input.setRangeText).toHaveBeenLastCalledWith("clipboard text", 1, 2, "end");
  await dispatchContextMenuAction(target, "select-all");
  expect(input.select).toHaveBeenCalledOnce();
});

test("Windows host clipboard paste bypasses WebView read permission without changing input selection semantics", async () => {
  mocks.isTauri.mockReturnValue(true);
  mocks.nativeInvoke.mockResolvedValue("pasted from Windows");
  clipboard.read = vi.fn().mockRejectedValue(new DOMException("Read permission denied", "NotAllowedError"));
  readText.mockRejectedValue(new DOMException("Read permission denied", "NotAllowedError"));
  const input = {
    isConnected: true, disabled: false, readOnly: false,
    selectionStart: 2, selectionEnd: 4, value: "abcdef",
    setRangeText: vi.fn(), dispatchEvent: vi.fn(),
  } as unknown as HTMLInputElement;
  const target = {
    kind: "editable", element: input, editElement: input, editorKind: "input", isComposer: false,
    sessionId: "session-1", selectionStart: 2, selectionEnd: 4, selectedText: "cd", selectionRange: null, textLength: 6,
  } as ContextMenuTarget;
  await dispatchContextMenuAction(target, "paste");
  expect(mocks.nativeInvoke).toHaveBeenCalledWith("context_menu_read_clipboard_text");
  expect(clipboard.read).not.toHaveBeenCalled();
  expect(readText).not.toHaveBeenCalled();
  expect(input.setRangeText).toHaveBeenCalledWith("pasted from Windows", 2, 4, "end");
  expect(input.dispatchEvent).toHaveBeenCalledWith(expect.objectContaining({type: "input", inputType: "insertFromPaste"}));
});

test("Windows host clipboard errors are surfaced rather than falling back to denied WebView APIs", async () => {
  mocks.isTauri.mockReturnValue(true);
  mocks.nativeInvoke.mockRejectedValue(new Error("Windows clipboard is busy"));
  const input = { isConnected: true, disabled: false, readOnly: false, selectionStart: 0, selectionEnd: 0,
    setRangeText: vi.fn(), dispatchEvent: vi.fn() } as unknown as HTMLInputElement;
  const target = {kind: "editable", element: input, editElement: input, editorKind: "input", isComposer: false,
    sessionId: "session-1", selectionStart: 0, selectionEnd: 0, selectedText: "", selectionRange: null, textLength: 0} as ContextMenuTarget;
  await expect(dispatchContextMenuAction(target, "paste")).rejects.toThrow("Windows clipboard is busy");
  expect(input.setRangeText).not.toHaveBeenCalled();
  expect(readText).not.toHaveBeenCalled();
});

test("Lexical editor commands use its keyboard/history and clipboard event paths", async () => {
  let pasted: ClipboardEvent | null = null;
  const range = { selectNodeContents: vi.fn() };
  const selection = { removeAllRanges: vi.fn(), addRange: vi.fn() };
  const editable = {
    isConnected: true,
    textContent: "draft",
    focus: vi.fn(),
    dispatchEvent: vi.fn((event: Event) => {
      if (event.type === "paste") pasted = event as ClipboardEvent;
      event.preventDefault();
      return false;
    }),
  } as unknown as HTMLElement;
  class FakeKeyboardEvent extends Event {
    key: string;
    ctrlKey: boolean;
    shiftKey: boolean;
    constructor(type: string, init: KeyboardEventInit) {
      super(type, init);
      this.key = init.key ?? "";
      this.ctrlKey = Boolean(init.ctrlKey);
      this.shiftKey = Boolean(init.shiftKey);
    }
  }
  class FakeDataTransfer {
    values = new Map<string, string>();
    setData(type: string, value: string) { this.values.set(type, value); }
    getData(type: string) { return this.values.get(type) ?? ""; }
  }
  class FakeClipboardEvent extends Event {
    clipboardData: DataTransfer;
    constructor(type: string, init: ClipboardEventInit) {
      super(type, init);
      this.clipboardData = init.clipboardData!;
    }
  }
  vi.stubGlobal("KeyboardEvent", FakeKeyboardEvent);
  vi.stubGlobal("DataTransfer", FakeDataTransfer);
  vi.stubGlobal("ClipboardEvent", FakeClipboardEvent);
  vi.stubGlobal("document", { createRange: () => range, execCommand: vi.fn(() => true) });
  vi.stubGlobal("window", { getSelection: () => selection });
  clipboard.read = vi.fn().mockResolvedValue([{
    types: ["text/plain", "text/html"],
    getType: async (type: string) => new Blob([type === "text/plain" ? "paste me" : "<b>paste me</b>"]),
  }]);
  const target = {
    kind: "editable", element: editable, editElement: editable, editorKind: "lexical", isComposer: true,
    sessionId: "session-1", selectionStart: null, selectionEnd: null, selectedText: "draft", selectionRange: range, textLength: 5,
  } as ContextMenuTarget;

  await dispatchContextMenuAction(target, "undo");
  await dispatchContextMenuAction(target, "redo");
  await dispatchContextMenuAction(target, "copy");
  await dispatchContextMenuAction(target, "cut");
  await dispatchContextMenuAction(target, "paste");
  await dispatchContextMenuAction(target, "select-all");

  expect(editable.dispatchEvent).toHaveBeenCalledWith(expect.objectContaining({ key: "z", ctrlKey: true }));
  expect(editable.dispatchEvent).toHaveBeenCalledWith(expect.objectContaining({ key: "y", ctrlKey: true }));
  expect(pasted?.clipboardData.getData("text/plain")).toBe("paste me");
  expect(pasted?.clipboardData.getData("text/html")).toBe("<b>paste me</b>");
  expect(range.selectNodeContents).toHaveBeenCalledWith(editable);
  expect(selection.addRange).toHaveBeenCalledWith(range);
});

test("blank owned panels receive a concise disabled menu and stale targets cannot dispatch", async () => {
  const target = { kind: "empty-panel", element: element(), panelId: "files", sessionId: "session-1" } as ContextMenuTarget;
  const neutral = resolveContextMenuActions(target);
  expect(neutral.map((action) => action.id)).toEqual(["no-actions"]);
  expect(neutral[0].enabled).toBe(false);
  expect(neutral[0].targetPredicate(target)).toBe(true);

  const stale = { kind: "workspace-file", element: { isConnected: false } as HTMLElement, path: "src/App.tsx", source: "tree", sessionId: "session-1", openElement: null } as ContextMenuTarget;
  await expect(dispatchContextMenuAction(stale, "copy-path")).rejects.toThrow(/target.*no longer available/i);
});

test("the shared renderer presents a disabled neutral menu without a standalone surface", async () => {
  const target = { kind: "empty-panel", element: element(), panelId: null, sessionId: null } as ContextMenuTarget;
  await act(async () => { renderer = TestRenderer.create(<ContextMenuProvider><Launcher target={target} /></ContextMenuProvider>); });
  await act(async () => renderer.root.findByType("button").props.onClick());
  expect(renderer.root.findByProps({ role: "menu" })).toBeDefined();
  expect(renderer.root.findByProps({ "data-context-menu-action": "no-actions" }).props.disabled).toBe(true);
});

test("the shared renderer displays authorization failures and keeps the menu open", async () => {
  mocks.authorizedSourcePath.mockRejectedValueOnce(new Error("Outside authorized workspace."));
  const target = {
    kind: "workspace-file", element: element(), path: "src/App.tsx", source: "reference",
    sessionId: "session-1", openElement: button(),
  } as ContextMenuTarget;
  await act(async () => { renderer = TestRenderer.create(<ContextMenuProvider><Launcher target={target} /></ContextMenuProvider>); });
  await act(async () => renderer.root.findByType("button").props.onClick());
  await act(async () => renderer.root.findByProps({ "data-context-menu-action": "reveal" }).props.onClick());

  expect(renderer.root.findByProps({ role: "alert" }).children.join("")).toBe("Outside authorized workspace.");
  expect(renderer.root.findByProps({ role: "menu" })).toBeDefined();
});

test("the shared menu renders a structured Tauri authorization error instead of object Object", async () => {
  mocks.authorizedSourcePath.mockRejectedValueOnce({
    code: "tool_failed", message: "Citation does not identify a unique authorized added folder",
  });
  const target = {
    kind: "workspace-file", element: element(), path: "E:/other/App.css", source: "reference",
    sessionId: "session-1", openElement: button(),
  } as ContextMenuTarget;
  await act(async () => { renderer = TestRenderer.create(<ContextMenuProvider><Launcher target={target} /></ContextMenuProvider>); });
  await act(async () => renderer.root.findByType("button").props.onClick());
  await act(async () => renderer.root.findByProps({ "data-context-menu-action": "reveal" }).props.onClick());
  const alert = renderer.root.findByProps({ role: "alert" });
  expect(alert.props.children).toBe("Citation does not identify a unique authorized added folder");
});

test("the shared renderer dispatches authorized file actions and closes after success", async () => {
  const target = {
    kind: "workspace-file", element: element(), path: "src/App.tsx", source: "reference",
    sessionId: "session-1", openElement: button(),
  } as ContextMenuTarget;
  await act(async () => { renderer = TestRenderer.create(<ContextMenuProvider><Launcher target={target} /></ContextMenuProvider>); });
  await act(async () => renderer.root.findByType("button").props.onClick());
  await act(async () => renderer.root.findByProps({ "data-context-menu-action": "copy-relative-path" }).props.onClick());

  expect(mocks.authorizedSourcePath).toHaveBeenCalledWith("src/App.tsx", "session-1");
  expect(writeText).toHaveBeenCalledWith("src/App.tsx");
  expect(renderer.root.findAllByProps({ role: "menu" })).toHaveLength(0);
});

test("Escape closes the keyboard-opened menu and returns focus to its target", async () => {
  const targetElement = element();
  const target = { kind: "empty-panel", element: targetElement, panelId: null, sessionId: null } as ContextMenuTarget;
  await act(async () => { renderer = TestRenderer.create(<ContextMenuProvider><Launcher target={target} focusFirst /></ContextMenuProvider>); });
  await act(async () => renderer.root.findByType("button").props.onClick());
  await act(async () => renderer.root.findByProps({ role: "menu" }).props.onKeyDown({
    key: "Escape", preventDefault: vi.fn(), currentTarget: { querySelectorAll: () => [] },
  }));
  expect(renderer.root.findAllByProps({ role: "menu" })).toHaveLength(0);
  expect(targetElement.focus).toHaveBeenCalledOnce();
});

test("opening a second target replaces the first in the window-wide renderer", async () => {
  const first = { kind: "empty-panel", element: element(), panelId: null, sessionId: null } as ContextMenuTarget;
  const second = { kind: "url", element: element() as unknown as HTMLAnchorElement, href: "https://example.test", sessionId: "session-1" } as ContextMenuTarget;
  await act(async () => { renderer = TestRenderer.create(<ContextMenuProvider><MenuSwitcher first={first} second={second} /></ContextMenuProvider>); });
  await act(async () => renderer.root.findAllByType("button")[0].props.onClick());
  await act(async () => renderer.root.findAllByType("button")[1].props.onClick());

  expect(renderer.root.findAllByProps({ role: "menu" })).toHaveLength(1);
  expect(renderer.root.findByProps({ "data-context-menu-target": "url" })).toBeDefined();
});
