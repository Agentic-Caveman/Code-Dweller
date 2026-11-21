import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";

describe("Code and Live Diff contracts", () => {
  test("Agent run labels stay honest", () => {
    const operational = readFileSync(new URL("../src/components/agents/AgentRunOperationalPanel.tsx", import.meta.url), "utf8");
    const rail = readFileSync(new URL("../src/components/agents/AgentRunRail.tsx", import.meta.url), "utf8");
    expect(operational).toContain('ready_for_review: "Ready for review"');
    expect(rail).toContain("isPausedRun(status)");
    expect(operational).not.toContain("Failed/Cancelled");
    expect(rail).not.toContain("Failed/Cancelled");
  });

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

  test("Live Diff and Code panes preserve long lines with horizontal scrolling", () => {
    const codePanelSource = readFileSync(new URL("../src/components/CodePanel.tsx", import.meta.url), "utf8");
    const diffViewSource = readFileSync(new URL("../src/components/diff/DiffRowsView.tsx", import.meta.url), "utf8");
    const appCssSource = readFileSync(new URL("../src/App.css", import.meta.url), "utf8");

    expect(diffViewSource).toContain('wrap ? "overflow-x-hidden" : "overflow-x-auto"');
    expect(diffViewSource).toContain("grid-cols-[max-content_max-content_max-content_minmax(max-content,1fr)]");
    expect(diffViewSource).toContain('wrap ? "w-full" : "w-max min-w-full"');
    expect(diffViewSource).toContain("text-[length:var(--text-ui)]");
    expect(codePanelSource).toContain("<VirtualizedLineSurface");
    expect(codePanelSource).toContain("wrap={effectiveWrap}");
    expect(appCssSource).toContain('@source "../node_modules/@streamdown/code/dist/*.js";');
  });

  test("the diff body offers unified, split and wrapping without a second parser", () => {
    const diffViewSource = readFileSync(new URL("../src/components/diff/DiffRowsView.tsx", import.meta.url), "utf8");
    const panelSource = readFileSync(new URL("../src/components/LiveDiffPanel.tsx", import.meta.url), "utf8");
    const controlsSource = readFileSync(new URL("../src/components/diff/DiffDisplayControls.tsx", import.meta.url), "utf8");
    const rowsSource = readFileSync(new URL("../src/lib/diffRenderRows.ts", import.meta.url), "utf8");

    // Both layouts read the one parsed block model.
    expect(rowsSource).toContain("export function unifiedDiffRows(");
    expect(rowsSource).toContain("export function splitDiffRows(");
    expect(diffViewSource).toContain("splitDiffRows(model)");
    expect(diffViewSource).toContain("unifiedDiffRows(model)");
    // Split collapses back to unified rather than becoming unreadable slivers.
    expect(diffViewSource).toContain("MIN_SPLIT_WIDTH");
    expect(diffViewSource).toContain("tooNarrowForSplit");
    expect(panelSource).toContain("<DiffDisplayControls");
    expect(controlsSource).toContain('data-view-control="diff-layout"');
    expect(controlsSource).toContain('dataKey="diff-wrap"');

    // Wrapping is decided by the code column's *minimum*. At `max-content`
    // the column can never be narrower than the longest line, so the grid
    // stays wider than the panel and the overflow rule clips it: wrapping
    // looked like it did nothing except cut lines off.
    expect(diffViewSource).toContain(
      "grid-cols-[max-content_max-content_max-content_minmax(0,1fr)]",
    );
    expect(diffViewSource).toContain(
      "grid-cols-[max-content_max-content_max-content_minmax(max-content,1fr)]",
    );
    expect(diffViewSource).toContain("const unifiedColumns = wrap");
  });

  test("the Live Diff panel keeps its header visible above its own scrollbar", () => {
    const panelSource = readFileSync(new URL("../src/components/LiveDiffPanel.tsx", import.meta.url), "utf8");

    expect(panelSource).toContain("flex h-9 shrink-0 items-center");
    expect(panelSource).toContain('className="min-h-0 flex-1 overflow-hidden"');
    expect(panelSource).toContain("h-full overflow-y-auto overflow-x-hidden");
  });

  test("a panel cannot outgrow the surface that hosts it", () => {
    // The workspace mounts these as flex items, whose `min-width: auto` is
    // floored by content — a long diff or source line then pushed the panel
    // wider than its surface, and the surface's `overflow-hidden` clipped
    // whatever sat at the right edge: the view controls and the scrollbar.
    // They read as missing features rather than as off-screen ones.
    for (const file of ["LiveDiffPanel", "CodePanel"]) {
      const source = readFileSync(new URL(`../src/components/${file}.tsx`, import.meta.url), "utf8");
      expect(source).toContain("w-full min-w-0");
    }
  });

  test("ordinary file bodies arrive without being asked for", () => {
    const panelSource = readFileSync(new URL("../src/components/LiveDiffPanel.tsx", import.meta.url), "utf8");

    // The scope response inlines bodies only while its byte budget lasts, so
    // on a branch with dozens of changed files nearly every row arrived as a
    // button. Modest files pull their own body in; large ones still ask.
    expect(panelSource).toContain("AUTO_LOAD_MAX_CHANGED_LINES");
    expect(panelSource).toContain("AUTO_LOAD_FILE_LIMIT");
    expect(panelSource).toContain("file.added + file.removed <= AUTO_LOAD_MAX_CHANGED_LINES");
    expect(panelSource).toContain("!fileBodies[file.path]");
    // One at a time: finishing a body re-runs the effect for the next.
    expect(panelSource).toContain("onLoadFileBody(next.path)");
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

  test("Code pane follows observed read ranges from tool execution events", () => {
    const storeSource = readFileSync(new URL("../src/stores/codeModeStore.ts", import.meta.url), "utf8");
    const timelineStoreSource = readFileSync(new URL("../src/stores/toolTimelineStore.ts", import.meta.url), "utf8");
    const codePanelSource = readFileSync(new URL("../src/components/CodePanel.tsx", import.meta.url), "utf8");

    expect(storeSource).toContain("interface ObservedFileRead");
    expect(storeSource).toContain('"read_file_range"');
    expect(storeSource).toContain('"read_large_file_range"');
    expect(storeSource).toContain("recordObservedRead: (event)");
    expect(storeSource).toContain("activeFilePath: observed.path");
    expect(storeSource).toContain("previewFromObservation(observed)");
    expect(timelineStoreSource).toContain("findCodeModeStore(eventSessionId ?? null)?.getState().recordObservedRead(event);");
    expect(codePanelSource).toContain('data-code-observed-read="true"');
    expect(codePanelSource).toContain("lines ${observation.startLine}-${observation.endLine}");
  });

  test("Git tool execution events hydrate Code Mode git state", () => {
    const backendSource = readFileSync(new URL("../src-tauri/src/tools.rs", import.meta.url), "utf8");
    const storeSource = readFileSync(new URL("../src/stores/codeModeStore.ts", import.meta.url), "utf8");
    const timelineStoreSource = readFileSync(new URL("../src/stores/toolTimelineStore.ts", import.meta.url), "utf8");

    expect(backendSource).toContain('"git_status" => git_status(app, paths, metadata)');
    expect(backendSource).toContain('"git_diff" => git_diff(app, paths, args, metadata)');
    expect(backendSource).toContain('"git_branches" => git_branches(app, paths, metadata)');
    expect(backendSource).toContain('"codeModeGitDiff"');
    expect(backendSource).toContain('"codeModeGitStatus"');
    expect(backendSource).toContain('"codeModeGitBranches"');
    expect(storeSource).toContain("function gitStateFromCodeModeEvent(event: ExecutionEvent)");
    expect(storeSource).toContain('codeModeEvent === "codeModeGitDiff"');
    expect(storeSource).toContain('codeModeEvent === "codeModeGitStatus"');
    expect(storeSource).toContain('codeModeEvent === "codeModeGitBranches"');
    expect(storeSource).toContain("set(gitState)");
    expect(timelineStoreSource).toContain("findCodeModeStore(eventSessionId ?? null)?.getState().recordObservedRead(event);");
  });

  test("Project Root uses lazy filesystem browsing instead of a capped flat tree", () => {
    const backendSource = readFileSync(new URL("../src-tauri/src/code_mode.rs", import.meta.url), "utf8");
    const appSource = readFileSync(new URL("../src/App.tsx", import.meta.url), "utf8");
    const ipcSource = readFileSync(new URL("../src/ipc/codeMode.ts", import.meta.url), "utf8");

    expect(backendSource).toContain("let (aggregate_added, aggregate_removed) = aggregate_diff_counts(&git_stats, pending);");
    expect(backendSource).toContain('run_git(root, &["diff", "--no-ext-diff", "--no-textconv", "HEAD", "--numstat", "--"])');
    expect(backendSource).toContain("fn aggregate_diff_counts(");
    expect(backendSource).toContain("fn aggregate_directory_stats(");
    expect(backendSource).toContain("pub fn workspace_directory(");
    expect(backendSource).toContain("pub fn workspace_file_search(");
    expect(backendSource).toContain(".git_ignore(false)");
    expect(backendSource).not.toContain("MAX_TREE_FILES");
    expect(backendSource).not.toContain("files.truncate(");
    expect(ipcSource).toContain('workspaceDirectory: "workspace_directory"');
    expect(ipcSource).toContain('workspaceFileSearch: "workspace_file_search"');
    expect(appSource).toContain("loadedDirectoryPathsRef");
    expect(appSource).toContain("codeModeWorkspaceDirectory(path, surfaceSessionId)");
    expect(appSource).not.toContain("data-project-root-truncated");
  });

  test("proposal controls are shown only when they control real Code Mode staged proposals", () => {
    const viewportSource = readFileSync(new URL("../src/components/LiveDiffPanel.tsx", import.meta.url), "utf8");

    // Proposal actions belong to Live Diff, not the Project Root header.
    // Only the Code Mode pending-diff ledger may offer Accept All, never
    // ordinary working-tree or committed Git diffs.
    expect(viewportSource).toContain("const pendingDiffs = codeMode((state) => state.pendingDiffs);");
    expect(viewportSource).toMatch(
      /\{pendingDiffs\.length > 0 && \(\s*<button\b[^>]*data-code-mode-accept-all="true"[^>]*onClick=\{\(\) => void acceptAllDiffs\(\)\}/,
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

describe("Project Root branch picker contracts", () => {
  test("branch label opens a searchable picker with checkout and create actions", () => {
    const source = readFileSync(new URL("../src/App.tsx", import.meta.url), "utf8");

    expect(source).toContain('data-project-root-branch-trigger="true"');
    expect(source).toContain('data-branch-picker="true"');
    expect(source).toContain('data-branch-search="true"');
    expect(source).toContain("checkoutTargetFor(entry)");
    expect(source).toContain("canOfferCreateBranch(createName, entries)");
    expect(source).toContain("createAndCheckoutBranch(branchName)");
    expect(source).toContain('data-branch-error="true"');
  });
});


describe("Code and Live Diff detached parity contracts", () => {
  test("detached routes mount the real Code and Live Diff surfaces", () => {
    const source = readFileSync(new URL("../src/App.tsx", import.meta.url), "utf8");
    expect(source).toContain('{panelId === "files" && (');
    expect(source).toContain('<PanelChrome panelId="files" mode="detached" ownerSessionId={sessionId}');
    expect(source).toContain('{panelId === "diff" && (');
    expect(source).toContain('<PanelChrome panelId="diff" mode="detached" ownerSessionId={sessionId}');
    expect(source).not.toContain("AgentViewportPanel");
  });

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

  test("Live Diff waits for a hydrated workspace root before loading git diff", () => {
    const source = readFileSync(new URL("../src/components/LiveDiffPanel.tsx", import.meta.url), "utf8");

    expect(source).toContain("if (!workspaceRoot || isSessionDiffView(diffView)) return;");
    expect(source).toContain("void loadGitDiff(scope);");
    expect(source).toContain("[workspaceRoot, scope, diffView, loadGitDiff]");
  });

  test("Live Diff remains a first-class panel", () => {
    const appSource = readFileSync(new URL("../src/App.tsx", import.meta.url), "utf8");
    expect(appSource).toContain('surface.kind === "diff" && (');
    expect(appSource).toContain("<LiveDiffPanel />");
    expect(appSource).not.toContain("AgentViewportPanel");
  });

  test("the retired viewport has no activity-routing code left", () => {
    const source = readFileSync(new URL("../src/App.tsx", import.meta.url), "utf8");
    expect(source).not.toContain("AgentViewportPanel");
    expect(source).not.toContain("ViewportTabId");
  });

  test("the dedicated console surface remains available", () => {
    const consoleSource = readFileSync(new URL("../src/components/BuiltInConsolePanel.tsx", import.meta.url), "utf8");
    expect(consoleSource).toContain("export function BuiltInConsolePanel");
  });
});

describe("standalone Code surface", () => {
  test("reading a file is its own panel, not a tab of the legacy viewport", () => {
    const appSource = readFileSync(new URL("../src/App.tsx", import.meta.url), "utf8");
    const codePanelSource = readFileSync(new URL("../src/components/CodePanel.tsx", import.meta.url), "utf8");

    expect(appSource).toContain('surface.kind === "files" && (');
    expect(appSource).toContain("<CodePanel />");
    expect(appSource).not.toContain("AgentViewportPanel");
    expect(appSource).toContain("function openCodeSurface(sessionId: string)");
    expect(appSource).toContain("if (panelSessionId) openCodeSurface(panelSessionId);");
    expect(codePanelSource).toContain('from "../lib/shikiHighlighter"');
    expect(codePanelSource).toContain("useShikiLines(");
    expect(codePanelSource).toContain('data-code-panel="true"');
    expect(codePanelSource).toContain("<WrapToggleButton");
    expect(codePanelSource).toContain("codePanel");
    const wrapControlSource = readFileSync(new URL("../src/components/ui/WrapToggleButton.tsx", import.meta.url), "utf8");
    expect(wrapControlSource).toContain('data-code-panel-wrap={codePanel ? (wrap ? "on" : "off") : undefined}');
  });
});

describe("the diff view shows a diff, not the paging mechanism", () => {
  test("implementation copy is gone from the normal user surface", () => {
    const panelSource = readFileSync(new URL("../src/components/LiveDiffPanel.tsx", import.meta.url), "utf8");

    for (const debugCopy of [
      "This is a bounded diff view",
      "bounded pages",
      "Showing ${",
      "returnedBytes.toLocaleString()",
      "Diff body not loaded",
      "file-scoped bounded pages",
    ]) {
      expect(panelSource).not.toContain(debugCopy);
    }
    // What remains is what a reader can act on.
    expect(panelSource).toContain("Loading changes…");
    expect(panelSource).toContain("Load diff");
    expect(panelSource).toContain("changed");
  });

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

describe("a large diff shows one file at a time", () => {
  test("pagination replaces the scroll stepper rather than sitting beside it", () => {
    const panelSource = readFileSync(new URL("../src/components/LiveDiffPanel.tsx", import.meta.url), "utf8");

    // Rendering tens of thousands of rows is what made scrolling stutter; the
    // cost is the DOM, not the data.
    expect(panelSource).toContain("FILE_PAGER_LINE_BUDGET");
    expect(panelSource).toContain("FILE_PAGER_MAX_FILES");
    expect(panelSource).toContain('data-live-diff-file-pager="true"');
    expect(panelSource).toContain('data-file-pager="prev"');
    expect(panelSource).toContain('data-file-pager="next"');
    expect(panelSource).toContain("visibleFiles.map(");
    // Scrolling to the next file anchor means nothing when one file is
    // mounted, so the old stepper stands down.
    expect(panelSource).toContain("fileAnchorCount > 1 && !paginated");
    // Auto-loading follows what is on screen, so a large diff costs one
    // request rather than sixty.
    expect(panelSource).toContain("const next = visibleFiles.find(");
  });
});

describe("review notes on a diff line", () => {
  test("the gutter offers a comment and the notes become one request", () => {
    const diffViewSource = readFileSync(new URL("../src/components/diff/DiffRowsView.tsx", import.meta.url), "utf8");
    const panelSource = readFileSync(new URL("../src/components/LiveDiffPanel.tsx", import.meta.url), "utf8");
    const storeSource = readFileSync(new URL("../src/stores/codeModeStore.ts", import.meta.url), "utf8");

    expect(diffViewSource).toContain('data-diff-comment-add="true"');
    expect(diffViewSource).toContain('data-diff-comment-lane="true"');
    // A deletion is a line of the old file, everything else of the new one.
    expect(diffViewSource).toContain('{ side: "old", line: row.oldNumber }');
    expect(diffViewSource).toContain('{ side: "new", line: row.newNumber }');
    // Unified only: a note is a full-width block, and split's two columns
    // scroll independently.
    expect(diffViewSource).toContain('effectiveLayout === "unified"');

    expect(storeSource).toContain("export interface DiffLineComment");
    expect(storeSource).toContain("addDiffComment:");
    expect(storeSource).toContain("removeDiffComment:");

    // Collected while reading, handed over as one request rather than a
    // message per line.
    expect(panelSource).toContain('data-diff-comments-send="true"');
    expect(panelSource).toContain("Please address these review comments:");
    expect(panelSource).toContain("drafts.setDraftText(sessionId,");
    expect(panelSource).toContain("clearDiffComments();");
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
