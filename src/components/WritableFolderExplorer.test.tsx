import TestRenderer, { act } from "react-test-renderer";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { WritableFolderExplorer, writableFolderRelativeDiffPath } from "./WritableFolderExplorer";

const mocks = vi.hoisted(() => ({
  directory: vi.fn(),
  gitDiff: vi.fn(),
  file: vi.fn(),
}));

vi.mock("../ipc/workspaceLocations", () => ({
  writableFolderDirectory: mocks.directory,
  writableFolderGitDiff: mocks.gitDiff,
  writableFolderFileContent: mocks.file,
}));

let tree: TestRenderer.ReactTestRenderer | null = null;
const folder = String.raw`E:\flint_standalone\scoped`;
const diff = {
  branch: "feature", folderPrefix: "scoped", added: 3, removed: 1,
  diff: {
    scopeKind: "folder", view: "uncommitted", diff: "+changed",
    fileIndex: [{ path: "scoped/a.txt", status: "modified", addedLines: 3, removedLines: 1 }],
    complete: true,
  },
};

beforeEach(() => {
  // These components render without a DOM; only the refresh lifecycle uses
  // the window/document APIs, so model those directly instead of adding jsdom.
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  vi.stubGlobal("document", { visibilityState: "visible" });
  vi.stubGlobal("window", {
    setInterval: vi.fn(() => 1),
    clearInterval: vi.fn(),
    addEventListener: vi.fn(),
    removeEventListener: vi.fn(),
  });
  mocks.directory.mockReset().mockResolvedValue({
    path: "", entries: [
      { name: "src", path: "src", isDirectory: true },
      { name: "a.txt", path: "a.txt", isDirectory: false },
    ],
  });
  mocks.gitDiff.mockReset().mockResolvedValue(diff);
  mocks.file.mockReset().mockResolvedValue({ content: "original file content", message: null });
});

afterEach(async () => {
  if (tree) await act(async () => { tree?.unmount(); });
  tree = null;
  vi.unstubAllGlobals();
});

async function mount() {
  await act(async () => {
    tree = TestRenderer.create(<WritableFolderExplorer sessionId="sess-main" path={folder}
      busy={false} onRemove={vi.fn()} />);
  });
  return tree!.root;
}

test("repository-relative paths are displayed only when inside the granted folder", () => {
  expect(writableFolderRelativeDiffPath("scoped/src/file.rs", "scoped")).toBe("src/file.rs");
  expect(writableFolderRelativeDiffPath("scoped/file.rs", "scoped")).toBe("file.rs");
  expect(writableFolderRelativeDiffPath("outside/file.rs", "scoped")).toBeNull();
  expect(writableFolderRelativeDiffPath("scoped-other/file.rs", "scoped")).toBeNull();
  expect(writableFolderRelativeDiffPath("file.rs", "")).toBe("file.rs");
});

test("collapses by default and shows branch and scoped change totals", async () => {
  const root = await mount();
  const toggle = root.findByProps({ "aria-label": "Toggle files for scoped" });
  expect(toggle.props["aria-expanded"]).toBe(false);
  expect(root.findAllByProps({ "data-write-folder-file-tree": "true" })).toHaveLength(0);
  expect(root.findAllByProps({ "data-writable-folder-path": folder })).toHaveLength(1);
  expect(root.findByProps({ "data-writable-folder-path": folder }).props["data-context-session-id"]).toBe("sess-main");
  expect(toggle.props["data-write-folder-root"]).toBe("true");
  expect(toggle.props["data-folder-collapsed"]).toBe(true);
  expect(JSON.stringify(tree!.toJSON())).toContain("feature");
  expect(root.findAllByProps({ className: "text-micro text-[var(--status-green)]" })[0].props.children).toEqual(["+", 3]);
  expect(mocks.gitDiff).toHaveBeenCalledWith("sess-main", folder, "uncommitted");
  await act(async () => { toggle.props.onClick(); });
  expect(root.findAllByProps({ "data-write-folder-file-tree": "true" })).toHaveLength(1);
  expect(root.findAllByProps({ "data-write-folder-file": "a.txt" })).toHaveLength(2);
  expect(root.findAllByProps({ "data-write-folder-file": "a.txt" }).every((entry) =>
    entry.props["data-write-folder-kind"] === "file")).toBe(true);
  expect(root.findByProps({ "data-write-folder-file": "src" }).props["data-write-folder-kind"]).toBe("folder");
  await act(async () => { root.findByProps({ "aria-label": "View diff for a.txt" }).props.onClick(); });
  expect(mocks.gitDiff).toHaveBeenCalledWith("sess-main", folder, "uncommitted", "a.txt", undefined);
  expect(mocks.file).toHaveBeenCalledWith("sess-main", folder, "a.txt");
  expect(root.findAllByProps({ "data-write-folder-diff": "true" })).toHaveLength(1);
  expect(root.findAllByProps({ "data-write-folder-file-content": "true" })).toHaveLength(1);
});

test("no-Git folders remain expandable and allow text file browsing", async () => {
  mocks.gitDiff.mockResolvedValue({ branch: null, folderPrefix: "", added: 0, removed: 0, diff: null });
  const root = await mount();
  await act(async () => { root.findByProps({ "aria-label": "Toggle files for scoped" }).props.onClick(); });
  expect(JSON.stringify(tree!.toJSON())).toContain("No Git repository");
  await act(async () => { root.findByProps({ "data-write-folder-file": "a.txt" }).props.onClick(); });
  expect(mocks.file).toHaveBeenCalledTimes(1);
  expect(mocks.gitDiff).toHaveBeenCalledTimes(1);
  expect(root.findAllByProps({ "data-write-folder-file-content": "true" })).toHaveLength(1);
});

test("diff view changes use the selected Git baseline for only this folder", async () => {
  const root = await mount();
  await act(async () => { root.findByProps({ "aria-label": "Toggle files for scoped" }).props.onClick(); });
  const select = root.findByProps({ "aria-label": "Diff scope for scoped" });
  await act(async () => { select.props.onChange({ target: { value: "staged" } }); });
  expect(mocks.gitDiff).toHaveBeenCalledWith("sess-main", folder, "staged");
});
