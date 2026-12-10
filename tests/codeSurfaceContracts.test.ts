import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";

describe("Code and Live Diff contracts", () => {

  test("the Live Diff panel requests and renders backend git diff bodies", () => {
    // Live Diff is its own panel, not a viewport tab: it owns the store
    // wiring and the load that the viewport used to perform on its behalf.
    const source = readFileSync(new URL("../src/components/LiveDiffPanel.tsx", import.meta.url), "utf8");
    // The per-line body is rendered by the shared diff view every surface
    // uses, so the line-type contract lives with that renderer now.
    const diffViewSource = readFileSync(new URL("../src/components/diff/DiffRowsView.tsx", import.meta.url), "utf8");

    expect(source).toContain("const gitDiff = codeMode((state) => state.gitDiff);");
    expect(source).toContain("const loadGitDiff = codeMode((state) => state.loadGitDiff);");
    expect(source).toContain("void loadGitDiff(scope);");
    expect(source).toContain("buildLiveDiffRenderState({");
    expect(source).toContain('data-live-diff-git-body="true"');
    expect(source).toContain("data-live-diff-git-file={file.path}");
    // Git header plumbing is parsed into meaning the reader can act on — a
    // rename arrow, a real mode change — never offered as a raw-text
    // disclosure. `new file mode 100644` restates the status badge.
    expect(source).toContain("mode={modeChange(file.metadata)}");
    expect(source).toContain("oldPath={file.oldPath}");
    expect(source).not.toContain("data-git-metadata-disclosure");
    expect(source).not.toContain("File info");
    expect(source).toContain("<LiveDiffFileHeader");
    expect(source).toContain("<DiffRowsView");
    expect(source).toContain("lines={lines}");
    expect(diffViewSource).toContain("data-git-diff-line-type={row.kind}");
    expect(diffViewSource).toContain('data-git-diff-line-type="hunk"');
    expect(source).not.toContain("Do not fake");
  });

  test("Live Diff restores applied records from the durable Code Mode ledger", () => {
    const backendSource = readFileSync(new URL("../src-tauri/src/code_mode.rs", import.meta.url), "utf8");
    const storeSource = readFileSync(new URL("../src/stores/codeModeStore.ts", import.meta.url), "utf8");
    const viewportSource = readFileSync(new URL("../src/components/LiveDiffPanel.tsx", import.meta.url), "utf8");

    expect(backendSource).toContain("const APPLIED_DIFF_LEDGER_VERSION: u32 = 2;");
    expect(backendSource).toContain("1 => {");
    expect(backendSource).toContain("ledger.version = APPLIED_DIFF_LEDGER_VERSION;");
    expect(backendSource).toContain("fn persist_applied_diff_ledger(");
    expect(backendSource).toContain("fn restore_applied_diffs(");
    expect(backendSource).toContain("restore_applied_diffs(&paths, &state, &root, session_id.as_deref());");
    expect(backendSource).toContain("fn replace_file_atomically(");
    expect(backendSource).not.toContain("fs::remove_dir_all(&dir);");
    expect(storeSource).toContain("const appliedDiffs = await codeModeAppliedDiffs(sessionId).catch(() => []);");
    expect(viewportSource).toContain("Applied changes · {visibleApplied.length}");
    expect(viewportSource).toContain("openAppliedDiffCenterStage(diff.path, liveDiffSessionId, liveDiffCodeMode)");
  });


  test("Code pane refuses unsafe full-file preview reads", () => {
    const backendSource = readFileSync(new URL("../src-tauri/src/code_mode.rs", import.meta.url), "utf8");
    const storeSource = readFileSync(new URL("../src/stores/codeModeStore.ts", import.meta.url), "utf8");
    // Reading a file is the Code panel's surface now, not a viewport tab.
    const codePanelSource = readFileSync(new URL("../src/components/CodePanel.tsx", import.meta.url), "utf8");

    expect(backendSource).toContain("const MAX_WORKSPACE_PREVIEW_BYTES: u64 = 1_000_000;");
    expect(backendSource).toContain("if metadata.len() > MAX_WORKSPACE_PREVIEW_BYTES");
    expect(backendSource).toContain("too_large: true");
    const refreshBody = storeSource.match(/refresh: async \(\) => \{[\s\S]*?await Promise\.all/)?.[0] ?? "";
    expect(refreshBody).not.toContain("selectFile(activeFilePath)");
    expect(storeSource).toContain("activeFileStillPresent ? get().activeFileContent : \"\"");
    expect(codePanelSource).toContain("data-code-preview-too-large=\"true\"");
    expect(codePanelSource).toContain("File too large for full preview");
  });

  test("proposal controls are shown only when they control real Code Mode staged proposals", () => {
    const viewportSource = readFileSync(new URL("../src/components/LiveDiffPanel.tsx", import.meta.url), "utf8");

    // Proposal actions belong to Live Diff, not the Project Root header.
    // Only the Code Mode pending-diff ledger may offer Accept All, never
    // ordinary working-tree or committed Git diffs.
    expect(viewportSource).toContain("const pendingDiffs = codeMode((state) => state.pendingDiffs);");
    expect(viewportSource).toMatch(
      /\{!turnView && pendingDiffs\.length > 0 && \(\s*<button\b[^>]*data-code-mode-accept-all="true"[^>]*onClick=\{\(\) => void acceptAllDiffs\(\)\}/,
    );
    // Per-file accept/reject actions are confined to the pending-proposal
    // section and invoke the actual staged-diff handlers.
    expect(viewportSource).toContain('{renderState.kind === "pending" && (');
    expect(viewportSource).toContain('data-live-diff-section="pending"');
    expect(viewportSource).toContain('onClick={() => onAcceptDiff(diff.path)}');
    expect(viewportSource).toContain('onClick={() => onRejectDiff(diff.path)}');
    // Agentic-ledger diffs carry their producing task id in the status label
    // (not a flat "agentic ledger" string) so the user can tell which task
    // wrote the change; plain code-mode diffs stay "applied".
    expect(viewportSource).toContain(
      'status={diff.turnId?.startsWith("task-") ? `task agent · ${diff.turnId.slice(0, 24)}…` : "applied"}',
    );
  });
});


describe("Code and Live Diff detached parity contracts", () => {

  test("Code and Live Diff hydrate code mode state from the visible session root", () => {
    const source = readFileSync(new URL("../src/hooks/useWorkspaceCodeHydration.ts", import.meta.url), "utf8");
    const codeSource = readFileSync(new URL("../src/components/CodePanel.tsx", import.meta.url), "utf8");
    const panelSource = readFileSync(new URL("../src/components/LiveDiffPanel.tsx", import.meta.url), "utf8");
    const appSource = readFileSync(new URL("../src/App.tsx", import.meta.url), "utf8");

    expect(source).toContain("export function useWorkspaceCodeHydration(enabled: boolean)");
    expect(source).toContain("const sessionWorkspaceRoot = chatStore((state) => state.workspaceRoot);");
    expect(source).not.toContain("codeModeGetWorkspaceRoot()");
    // The shared hydration barrier now invokes the session-owned store directly,
    // so a citation can await it before opening Files without a second load.
    expect(source).toContain("await codeMode.getState().loadWorkspace(activeTakeoverRunId ? undefined : resolvedRoot);");
    expect(source).toContain("void ensureSessionWorkspaceCodeHydration(");
    expect(source).toContain("const workspaceHydrationQueue = new Map<string, Promise<void>>()");
    expect(source).toContain("workspaceHydrationDesiredRoot.get(sessionId) !== hydrationKey");
    expect(source).toContain("workspaceWatchConsumers");
    expect(source).toContain("workspaceWatchConsumerId(sessionId)");
    expect(source).toContain("codeModeAcquireWorkspaceWatch(sessionId, consumerId)");
    expect(source).toContain("codeModeReleaseWorkspaceWatch(sessionId, consumerId)");
    expect(source).toContain("workspaceWatchAcquireQueue");
    expect(source).toContain("activeTakeoverRunId");
    expect(codeSource).toContain("useWorkspaceCodeHydration(true);");
    expect(panelSource).toContain("useWorkspaceCodeHydration(true);");
    expect(appSource).toContain('function CodeFilesDrawer()');
    expect(appSource).toContain("useWorkspaceCodeHydration(true);");
  });
});

describe("the diff view shows a diff, not the paging mechanism", () => {

  test("a loaded file body does not replace the review scope", () => {
    const panelSource = readFileSync(new URL("../src/components/LiveDiffPanel.tsx", import.meta.url), "utf8");

    // Bodies are pulled in per file, beside the scope response.
    expect(panelSource).toContain("onLoadFileBody(file.path)");
    expect(panelSource).toContain("joinGitDiffPages(loaded.pages)");
    // …so there is nothing to "show all" back to.
    expect(panelSource).not.toContain("Show all");
    expect(panelSource).not.toContain("data-git-diff-show-all");
  });
});

describe("applied diff acknowledgement", () => {
  test("Keep and Dismiss retire the durable backend record instead of hiding it in component state", () => {
    const panelSource = readFileSync(new URL("../src/components/LiveDiffPanel.tsx", import.meta.url), "utf8");
    const storeSource = readFileSync(new URL("../src/stores/codeModeStore.ts", import.meta.url), "utf8");
    const ipcSource = readFileSync(new URL("../src/ipc/codeMode.ts", import.meta.url), "utf8");

    expect(panelSource).toContain("acknowledgeAppliedDiff");
    expect(panelSource).toContain("onAcknowledgeDiff(diff.path)");
    expect(panelSource).not.toContain("keptPaths");
    expect(storeSource).toContain("codeModeAcknowledgeAppliedDiff");
    expect(ipcSource).toContain('acknowledgeAppliedDiff: "acknowledge_applied_diff"');
  });
});
