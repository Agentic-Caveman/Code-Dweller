import { act, create, type ReactTestInstance } from "react-test-renderer";
import { afterEach, beforeEach, describe, expect, test, vi } from "vitest";
import { ensureSessionWorkspaceCodeHydration, useWorkspaceCodeHydration } from "./useWorkspaceCodeHydration";
import { createCodeModeStore } from "../stores/codeModeStore";
import type { GitFileBodyState } from "../stores/codeModeStore";
import { createChatHistoryStore } from "../stores/chatHistoryStore";
import { CodeModeStoreProvider } from "../stores/codeModeContext";
import { ChatHistoryStoreProvider } from "../stores/chatHistoryContext";
import { LiveDiffPanel } from "../components/LiveDiffPanel";

const watch = vi.hoisted(() => ({ acquire: vi.fn().mockResolvedValue(undefined), release: vi.fn().mockResolvedValue(undefined) }));
const preview = vi.hoisted(() => ({ applied: vi.fn() }));
vi.mock("../ipc/codeMode", async (actual) => ({
  ...await actual<typeof import("../ipc/codeMode")>(),
  codeModeAcquireWorkspaceWatch: watch.acquire,
  codeModeReleaseWorkspaceWatch: watch.release,
  codeModeAppliedDiffPreview: preview.applied,
}));
afterEach(() => vi.unstubAllGlobals());
beforeEach(() => { watch.acquire.mockClear(); watch.release.mockClear(); });
function Hydrated() { useWorkspaceCodeHydration(true); return null; }

describe("the Workspace uses the existing watcher owner", () => {
  test("citation pre-hydration prevents a newly mounted Files surface from clearing its first selection", async () => {
    vi.stubGlobal("window", { setTimeout: globalThis.setTimeout });
    vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
    const sessionId = "first-citation-file-activation";
    const root = "E:/project";
    const code = createCodeModeStore(sessionId);
    const chat = createChatHistoryStore();
    chat.setState({ sessionId, workspaceRoot: root });
    const load = vi.fn(async (requestedRoot?: string | null) => {
      code.setState({ workspaceRoot: requestedRoot ?? null, tree: {
        root, branch: "main", files: [], aggregateAdded: 0, aggregateRemoved: 0, directoryStats: [],
      }, activeFilePath: null, activeFileContent: "" });
    });
    code.setState({ loadWorkspace: load });

    await ensureSessionWorkspaceCodeHydration(sessionId, root, null, code);
    code.setState({ activeFilePath: "README.md", activeFileContent: "A real file" });
    let renderer!: ReturnType<typeof create>;
    await act(async () => { renderer = create(<ChatHistoryStoreProvider store={chat}>
      <CodeModeStoreProvider store={code}><Hydrated /></CodeModeStoreProvider>
    </ChatHistoryStoreProvider>); });
    expect(load).toHaveBeenCalledTimes(1);
    expect(code.getState().activeFilePath).toBe("README.md");
    expect(code.getState().activeFileContent).toBe("A real file");
    await act(async () => renderer.unmount());
  });

  test("a newly bound effective tree reuses the same consumer to acquire the new root", async () => {
    vi.stubGlobal("window", { setTimeout: globalThis.setTimeout });
    vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
    const sessionId = "git-binding-watch";
    const code = createCodeModeStore(sessionId);
    const chat = createChatHistoryStore();
    const tree = { root: "E:/project", branch: "main", files: [], aggregateAdded: 0, aggregateRemoved: 0, directoryStats: [] };
    // The fixture is already hydrated. Only the external watch boundary is observed.
    code.setState({ workspaceRoot: "E:/project", tree, loadWorkspace: async () => {} });
    chat.setState({ sessionId, workspaceRoot: "E:/project" });
    let renderer: ReturnType<typeof create>;
    await act(async () => { renderer = create(<ChatHistoryStoreProvider store={chat}><CodeModeStoreProvider store={code}><Hydrated /></CodeModeStoreProvider></ChatHistoryStoreProvider>); });
    expect(watch.acquire).toHaveBeenCalledTimes(1);
    const consumer = watch.acquire.mock.calls[0][1];
    await act(async () => code.setState({ tree: { ...tree, root: "E:/private-main" } }));
    expect(watch.acquire).toHaveBeenCalledTimes(2);
    expect(watch.acquire).toHaveBeenLastCalledWith(sessionId, consumer);
    await act(async () => renderer!.unmount());
    expect(watch.release).toHaveBeenCalledWith(sessionId, consumer);
  });
});

const diffPath = "src/app.ts";
const cachedPatch = [
  "diff --git a/src/app.ts b/src/app.ts",
  "--- a/src/app.ts",
  "+++ b/src/app.ts",
  "@@ -1 +1 @@",
  "-old value",
  "+new value",
].join("\n");

function fileBody(overrides: Partial<GitFileBodyState> = {}): GitFileBodyState {
  return {
    pages: [],
    loading: true,
    error: null,
    nextCursor: null,
    complete: false,
    sourceIdentity: "source-1",
    stale: false,
    ...overrides,
  };
}

function textContent(node: ReactTestInstance | string): string {
  return typeof node === "string" ? node : node.children.map(textContent).join("");
}

async function mountLiveDiff(body: GitFileBodyState, loadFileBody = async () => {}) {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  const code = createCodeModeStore("live-diff-render");
  code.setState({
    gitDiff: {
      scopeKind: "all",
      diff: "",
      fileIndex: [{
        path: diffPath,
        oldPath: null,
        newPath: diffPath,
        status: "modified",
        addedLines: 1,
        removedLines: 1,
        identity: { sha256: "source-1", byteLength: cachedPatch.length },
        summary: "one replacement",
        bodyOmitted: true,
        contentAvailable: true,
        contentComplete: true,
      }],
      complete: true,
    },
    gitFileBodies: { [diffPath]: body },
    loadGitFileBody: loadFileBody,
  });
  const chat = createChatHistoryStore();
  let renderer: ReturnType<typeof create>;
  await act(async () => {
    renderer = create(
      <ChatHistoryStoreProvider store={chat}>
        <CodeModeStoreProvider store={code}>
          <LiveDiffPanel />
        </CodeModeStoreProvider>
      </ChatHistoryStoreProvider>,
    );
  });
  return renderer!;
}

describe("Live Diff body rendering", () => {
  test("view controls change pending diff layout and wrapping", async () => {
    vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
    const code = createCodeModeStore("live-diff-pending-controls");
    code.setState({
      diffView: "session",
      pendingDiffs: [{
        path: diffPath,
        oldContent: "old value",
        newContent: "new value",
        added: 1,
        removed: 1,
        registeredAt: "2026-10-02T00:00:00Z",
      }],
    });
    const chat = createChatHistoryStore();
    let renderer: ReturnType<typeof create>;
    await act(async () => {
      renderer = create(
        <ChatHistoryStoreProvider store={chat}>
          <CodeModeStoreProvider store={code}>
            <LiveDiffPanel />
          </CodeModeStoreProvider>
        </ChatHistoryStoreProvider>,
      );
    });

    await act(async () => renderer.root.findByProps({ "data-control-option": "split" }).props.onClick());
    expect(renderer.root.findByProps({ "data-git-diff-layout": "split" })).toBeDefined();

    await act(async () => renderer.root.findByProps({ "data-control-option": "wrap" }).props.onClick());
    expect(renderer.root.findByProps({ "data-git-diff-wrap": "true" })).toBeDefined();
    await act(async () => renderer.unmount());
  });

  test("view controls change applied diff layout and wrapping", async () => {
    vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
    preview.applied.mockResolvedValue({
      path: diffPath,
      diff: cachedPatch,
      truncated: false,
      missing: false,
    });
    const sessionId = "live-diff-applied-controls";
    const code = createCodeModeStore(sessionId);
    code.setState({
      diffView: "session",
      appliedDiffs: [{
        path: diffPath,
        snapshotPath: "snapshot/app.ts",
        added: 1,
        removed: 1,
        appliedAt: "2026-10-02T00:00:00Z",
        existed: true,
      }],
    });
    const chat = createChatHistoryStore();
    chat.setState({ sessionId });
    let renderer: ReturnType<typeof create>;
    await act(async () => {
      renderer = create(
        <ChatHistoryStoreProvider store={chat}>
          <CodeModeStoreProvider store={code}>
            <LiveDiffPanel />
          </CodeModeStoreProvider>
        </ChatHistoryStoreProvider>,
      );
    });

    expect(preview.applied).toHaveBeenCalledWith(diffPath, sessionId);
    await act(async () => renderer.root.findByProps({ "data-control-option": "split" }).props.onClick());
    expect(renderer.root.findByProps({ "data-git-diff-layout": "split" })).toBeDefined();

    await act(async () => renderer.root.findByProps({ "data-control-option": "wrap" }).props.onClick());
    expect(renderer.root.findByProps({ "data-git-diff-wrap": "true" })).toBeDefined();
    await act(async () => renderer.unmount());
  });

  test("applied diff preview refetches when the current file revision changes", async () => {
    vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
    preview.applied.mockClear();
    preview.applied
      .mockResolvedValueOnce({ path: diffPath, diff: "", truncated: false, missing: false })
      .mockResolvedValueOnce({ path: diffPath, diff: cachedPatch, truncated: false, missing: false });
    const sessionId = "live-diff-applied-revision";
    const code = createCodeModeStore(sessionId);
    const appliedAt = "2026-10-02T00:00:00Z";
    code.setState({
      diffView: "session",
      appliedDiffs: [{
        path: diffPath,
        snapshotPath: "snapshot/app.ts",
        added: 0,
        removed: 0,
        appliedAt,
        existed: true,
        afterHash: "clean-revision",
      }],
    });
    const chat = createChatHistoryStore();
    chat.setState({ sessionId });
    let renderer: ReturnType<typeof create>;
    await act(async () => {
      renderer = create(
        <ChatHistoryStoreProvider store={chat}>
          <CodeModeStoreProvider store={code}>
            <LiveDiffPanel />
          </CodeModeStoreProvider>
        </ChatHistoryStoreProvider>,
      );
    });

    expect(textContent(renderer.root)).toContain("No line-level changes to preview.");
    await act(async () => {
      code.setState({
        appliedDiffs: [{
          path: diffPath,
          snapshotPath: "snapshot/app.ts",
          added: 1,
          removed: 1,
          appliedAt,
          existed: true,
          afterHash: "restored-revision",
        }],
      });
    });

    expect(preview.applied).toHaveBeenCalledTimes(2);
    expect(textContent(renderer.root)).toContain("old value");
    expect(textContent(renderer.root)).toContain("new value");
    await act(async () => renderer.unmount());
  });

  test("an initial body load shows Loading changes and keeps the file summary", async () => {
    const renderer = await mountLiveDiff(fileBody());
    const text = textContent(renderer.root.findByProps({ "data-live-diff-tab": "true" }));

    expect(text).toContain("Loading changes…");
    expect(text).toContain("1 file changed");
    expect(text).toContain("+1");
    expect(text).toContain("-1");
    await act(async () => renderer.unmount());
  });

  test("a cached body stays visible with a refresh indicator and file summary", async () => {
    const renderer = await mountLiveDiff(fileBody({ pages: [cachedPatch], stale: true }));
    const text = textContent(renderer.root.findByProps({ "data-live-diff-tab": "true" }));

    expect(text).toContain("old value");
    expect(text).toContain("new value");
    expect(text).not.toContain("Loading changes…");
    expect(renderer.root.findByProps({ "data-git-diff-body-refreshing": diffPath })).toBeDefined();
    expect(text).toContain("+1");
    expect(text).toContain("-1");
    await act(async () => renderer.unmount());
  });

  test("an empty or metadata-only fetched body is not mistaken for a visible diff", async () => {
    for (const bodyText of ["", "diff --git a/src/app.ts b/src/app.ts\nindex abc..def 100644"]) {
      const renderer = await mountLiveDiff(fileBody({ pages: [bodyText], loading: false }));
      const diff = renderer.root.findByProps({ "data-live-diff-tab": "true" });
      const text = textContent(diff);
      expect(text).toContain("1 file changed");
      expect(text).toContain("2 changed lines");
      expect(renderer.root.findByProps({ "data-git-diff-load-file": diffPath })).toBeDefined();
      expect(renderer.root.findAllByProps({ "data-git-diff-view": "live-diff" })).toHaveLength(0);
      await act(async () => renderer.unmount());
    }
  });

  test("a body refresh error stays visible beside the cached body", async () => {
    const loadFileBody = vi.fn(async () => {});
    const renderer = await mountLiveDiff(
      fileBody({ pages: [cachedPatch], loading: false, error: "Body refresh failed", stale: true }),
      loadFileBody,
    );
    const text = textContent(renderer.root.findByProps({ "data-live-diff-tab": "true" }));

    expect(text).toContain("old value");
    expect(text).toContain("new value");
    expect(text).toContain("Body refresh failed");
    await act(async () => renderer.root.findByProps({ "data-git-diff-retry-file": diffPath }).props.onClick());
    expect(loadFileBody).toHaveBeenCalledWith(diffPath, undefined);
    await act(async () => renderer.unmount());
  });

  test("switches the same Live Diff viewer between Git and session records without mixing them", async () => {
    vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
    const code = createCodeModeStore("live-diff-selector-test");
    const gitDiff = {
      scopeKind: "all" as const, view: "uncommitted" as const, diff: cachedPatch,
      fileIndex: [{
        path: diffPath, status: "modified", addedLines: 1, removedLines: 1,
        summary: "git diff", bodyOmitted: false, contentAvailable: true, contentComplete: true,
      }],
    };
    code.setState({
      gitDiff,
      loadGitDiff: vi.fn(async () => {}),
      appliedDiffs: [{
        path: "history.md", snapshotPath: "snapshot/history.md",
        added: 5, removed: 0, appliedAt: "2026-10-18", existed: false, turnId: "task-a",
      }],
    });
    preview.applied.mockResolvedValue({ path: "history.md", diff: "", missing: false, truncated: false });
    const chat = createChatHistoryStore();
    let renderer!: ReturnType<typeof create>;
    await act(async () => {
      renderer = create(<ChatHistoryStoreProvider store={chat}>
        <CodeModeStoreProvider store={code}><LiveDiffPanel /></CodeModeStoreProvider>
      </ChatHistoryStoreProvider>);
    });
    expect(renderer.root.findAllByProps({ "data-live-diff-git-file": diffPath })).toHaveLength(1);
    expect(renderer.root.findAllByProps({ "data-live-diff-applied-file": "history.md" })).toHaveLength(0);
    expect(renderer.root.findByProps({ "data-live-diff-view-header": "true" }).props.className)
      .toContain("pt-1.5"); // Keep the focused select ring inside the scroll viewport.
    const selector = renderer.root.findByProps({ "aria-label": "Diff view" });
    await act(async () => selector.props.onChange({ currentTarget: { value: "session" } }));
    expect(code.getState().diffView).toBe("session");
    expect(renderer.root.findAllByProps({ "data-live-diff-git-file": diffPath })).toHaveLength(0);
    expect(renderer.root.findAllByProps({ "data-live-diff-applied-file": "history.md" })).toHaveLength(1);
    await act(async () => selector.props.onChange({ currentTarget: { value: "staged" } }));
    expect(renderer.root.findAllByProps({ "data-live-diff-applied-file": "history.md" })).toHaveLength(0);
    expect(renderer.root.findByProps({ "aria-label": "Diff view" }).props.value).toBe("staged");
    await act(async () => renderer.unmount());
  });
});
