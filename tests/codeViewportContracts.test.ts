import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";

describe("Code Viewport git diff contracts", () => {
  test("Agent viewport labels run states honestly", () => {
    const source = readFileSync(new URL("../src/components/AgentViewportPanel.tsx", import.meta.url), "utf8");

    expect(source).toContain('ready_for_review: { label: "Ready for review"');
    expect(source).toContain('waiting_for_parent: { label: "Has a question"');
    expect(source).toContain('taken_over: { label: "Taken over"');
    // The serialized status stays `stopped` for compatibility, while the UI
    // names its new resumable meaning: Paused, distinct from Failed.
    expect(source).toContain('stopped: { label: "Paused"');
    expect(source).not.toContain('label: "Failed/Cancelled"');
  });

  test("Live Diff tab requests and renders backend git diff bodies", () => {
    const source = readFileSync(new URL("../src/components/AgentViewportPanel.tsx", import.meta.url), "utf8");
    // The per-line body is rendered by the shared diff view every surface
    // uses, so the line-type contract lives with that renderer now.
    const diffViewSource = readFileSync(new URL("../src/components/diff/DiffRowsView.tsx", import.meta.url), "utf8");

    expect(source).toContain("const gitDiff = codeMode((state) => state.gitDiff);");
    expect(source).toContain("const loadGitDiff = codeMode((state) => state.loadGitDiff);");
    expect(source).toContain("void loadGitDiff(diffScope);");
    expect(source).toContain("buildLiveDiffRenderState({");
    expect(source).toContain('data-live-diff-git-body="true"');
    expect(source).toContain("data-live-diff-git-file={file.path}");
    expect(source).toContain("data-git-metadata-disclosure={file.path}");
    expect(source).toContain("<LiveDiffFileHeader");
    expect(source).toContain("<DiffRowsView lines={lines}");
    expect(diffViewSource).toContain("data-git-diff-line-type={row.kind}");
    expect(diffViewSource).toContain('data-git-diff-line-type="hunk"');
    expect(source).not.toContain("Do not fake");
  });

  test("Live Diff restores applied records from the durable Code Mode ledger", () => {
    const backendSource = readFileSync(new URL("../src-tauri/src/code_mode.rs", import.meta.url), "utf8");
    const storeSource = readFileSync(new URL("../src/stores/codeModeStore.ts", import.meta.url), "utf8");
    const viewportSource = readFileSync(new URL("../src/components/AgentViewportPanel.tsx", import.meta.url), "utf8");

    expect(backendSource).toContain("const APPLIED_DIFF_LEDGER_VERSION: u32 = 1;");
    expect(backendSource).toContain("fn persist_applied_diff_ledger(");
    expect(backendSource).toContain("fn restore_applied_diffs(");
    expect(backendSource).toContain("restore_applied_diffs(&paths, &state, &root);");
    expect(backendSource).toContain("fn replace_file_atomically(");
    expect(backendSource).not.toContain("fs::remove_dir_all(&dir);");
    expect(storeSource).toContain("const appliedDiffs = await codeModeAppliedDiffs(sessionId).catch(() => []);");
    expect(viewportSource).toContain("Applied changes · {visibleApplied.length}");
    expect(viewportSource).toContain("openAppliedDiffCenterStage(diff.path, liveDiffSessionId, liveDiffCodeMode)");
  });

  test("Live Diff and Code panes preserve long lines with horizontal scrolling", () => {
    const viewportSource = readFileSync(new URL("../src/components/AgentViewportPanel.tsx", import.meta.url), "utf8");
    const diffViewSource = readFileSync(new URL("../src/components/diff/DiffRowsView.tsx", import.meta.url), "utf8");
    const appCssSource = readFileSync(new URL("../src/App.css", import.meta.url), "utf8");

    expect(viewportSource).toContain("min-w-full overflow-x-auto py-1");
    // Diff rows carry two real line-number gutters plus a marker column, and
    // stay `w-max min-w-full` so a long line scrolls rather than wrapping.
    expect(diffViewSource).toContain("min-w-full overflow-x-auto py-1");
    expect(diffViewSource).toContain("grid w-max min-w-full grid-cols-[44px_44px_14px_max-content]");
    expect(viewportSource).toContain("grid w-max min-w-full grid-cols-[42px_16px_max-content]");
    expect(viewportSource).toContain("overflow-x-auto p-3 text-meta");
    expect(viewportSource).toContain("w-max min-w-full whitespace-pre");
    expect(appCssSource).toContain('@source "../node_modules/@streamdown/code/dist/*.js";');
  });


  test("Code pane refuses unsafe full-file preview reads", () => {
    const backendSource = readFileSync(new URL("../src-tauri/src/code_mode.rs", import.meta.url), "utf8");
    const storeSource = readFileSync(new URL("../src/stores/codeModeStore.ts", import.meta.url), "utf8");
    const viewportSource = readFileSync(new URL("../src/components/AgentViewportPanel.tsx", import.meta.url), "utf8");

    expect(backendSource).toContain("const MAX_WORKSPACE_PREVIEW_BYTES: u64 = 1_000_000;");
    expect(backendSource).toContain("if metadata.len() > MAX_WORKSPACE_PREVIEW_BYTES");
    expect(backendSource).toContain("too_large: true");
    const refreshBody = storeSource.match(/refresh: async \(\) => \{[\s\S]*?await Promise\.all/)?.[0] ?? "";
    expect(refreshBody).not.toContain("selectFile(activeFilePath)");
    expect(storeSource).toContain("activeFileStillPresent ? get().activeFileContent : \"\"");
    expect(viewportSource).toContain("data-code-preview-too-large=\"true\"");
    expect(viewportSource).toContain("File too large for full preview");
  });

  test("Code pane follows observed read ranges from tool execution events", () => {
    const storeSource = readFileSync(new URL("../src/stores/codeModeStore.ts", import.meta.url), "utf8");
    const timelineStoreSource = readFileSync(new URL("../src/stores/toolTimelineStore.ts", import.meta.url), "utf8");
    const viewportSource = readFileSync(new URL("../src/components/AgentViewportPanel.tsx", import.meta.url), "utf8");

    expect(storeSource).toContain("interface ObservedFileRead");
    expect(storeSource).toContain('"read_file_range"');
    expect(storeSource).toContain('"read_large_file_range"');
    expect(storeSource).toContain("recordObservedRead: (event)");
    expect(storeSource).toContain("activeFilePath: observed.path");
    expect(storeSource).toContain("previewFromObservation(observed)");
    expect(timelineStoreSource).toContain("findCodeModeStore(eventSessionId ?? null)?.getState().recordObservedRead(event);");
    expect(viewportSource).toContain('data-code-observed-read="true"');
    expect(viewportSource).toContain("lines ${observation.startLine}-${observation.endLine}");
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

  test("Project Root aggregate diff totals come from the full git diff, not the truncated tree", () => {
    const backendSource = readFileSync(new URL("../src-tauri/src/code_mode.rs", import.meta.url), "utf8");

    expect(backendSource).toContain("let (aggregate_added, aggregate_removed) = aggregate_diff_counts(&git_stats, pending);");
    expect(backendSource).toContain('run_git(root, &["diff", "HEAD", "--numstat", "--"])');
    expect(backendSource).toContain("fn aggregate_diff_counts(");
    expect(backendSource).toContain("fn aggregate_directory_stats(");
    expect(backendSource).toContain("files.truncate(MAX_TREE_FILES)");
    expect(backendSource).not.toContain("if files.len() >= MAX_TREE_FILES");
    expect(backendSource).not.toContain("let aggregate_added = files.iter().map(|file| file.added).sum();");
  });

  test("proposal controls are shown only when they control real Code Mode staged proposals", () => {
    const appSource = readFileSync(new URL("../src/App.tsx", import.meta.url), "utf8");
    const viewportSource = readFileSync(new URL("../src/components/AgentViewportPanel.tsx", import.meta.url), "utf8");

    expect(appSource).toContain('workspaceRoot && interactionMode === "code"');
    expect(viewportSource).toContain('interactionMode === "code" && codePendingDiffs.length > 0');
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


describe("unified viewport detached parity contracts", () => {
  test("detached route mounts the unified viewport identity", () => {
    const source = readFileSync(new URL("../src/App.tsx", import.meta.url), "utf8");

    expect(source).toContain('{panelId === "viewport" && <AgentViewportPanel panelId="viewport" mode="detached" PanelChrome={PanelChrome} />}');
  });

  test("the viewport hydrates code mode state from the visible session root", () => {
    const source = readFileSync(new URL("../src/components/AgentViewportPanel.tsx", import.meta.url), "utf8");

    expect(source).toContain("function useCodeViewportWorkspaceHydration(enabled: boolean)");
    expect(source).toContain("const sessionWorkspaceRoot = chatStore((state) => state.workspaceRoot);");
    expect(source).not.toContain("codeModeGetWorkspaceRoot()");
    expect(source).toContain("await loadWorkspace(resolvedRoot);");
    expect(source).toContain("useCodeViewportWorkspaceHydration(true);");
    expect(source).toContain("codeViewportHydrationInFlightRoot.get(sessionId) === resolvedRoot");
  });

  test("Live Diff waits for a hydrated workspace root before loading git diff", () => {
    const source = readFileSync(new URL("../src/components/AgentViewportPanel.tsx", import.meta.url), "utf8");

    expect(source).toContain("if (!codeWorkspaceRoot) return;");
    expect(source).toContain("void loadGitDiff(diffScope);");
    expect(source).toContain("[codeWorkspaceRoot, diffScope, loadGitDiff]");
  });

  test("the unified viewport tab list includes both task-centric and code-centric tabs", () => {
    const source = readFileSync(new URL("../src/components/AgentViewportPanel.tsx", import.meta.url), "utf8");
    const tabs = source.match(/const UNIFIED_TABS = \[[\s\S]*?\] as const/)?.[0] ?? "";

    expect(tabs).toContain('id: "status"');
    expect(tabs).toContain('id: "live_diff"');
    expect(tabs).toContain('id: "code"');
    expect(tabs).toContain('id: "terminal"');
    expect(tabs).toContain('id: "browser"');
    expect(tabs).toContain('id: "reasoning"');
    expect(source).toContain('interactionMode === "code" ? "live_diff" : "status"');
  });

  test("viewport activity badges use the same observation predicates as tab bodies", () => {
    const source = readFileSync(new URL("../src/components/AgentViewportPanel.tsx", import.meta.url), "utf8");

    expect(source).toContain("function activityTabForEvent(event: ExecutionEvent): ViewportTabId | null");
    expect(source).toContain("const tab = observationTab(observation);");
    expect(source).toContain('if (tab === "status" && !isMeaningfulStatusObservation(observation)) return null;');
    expect(source).toContain("if (current.selectedTaskId && !eventTargetsRun(event, current.selectedTaskId)) return;");
    expect(source).not.toContain("const tab = eventTab(event);\n      const current = liveRef.current;");
  });

  test("terminal tab renders persisted command summaries as output", () => {
    const source = readFileSync(new URL("../src/components/AgentViewportPanel.tsx", import.meta.url), "utf8");

    expect(source).toContain('obsString(observation, "stdout") || obsString(observation, "stdoutSummary")');
    expect(source).toContain('obsString(observation, "stderr") || obsString(observation, "stderrSummary")');
  });
});
