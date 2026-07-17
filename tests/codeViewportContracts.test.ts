import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";

describe("Code Viewport git diff contracts", () => {
  test("Agent viewport labels planning and failure review states honestly", () => {
    const source = readFileSync(new URL("../src/components/AgentViewportPanel.tsx", import.meta.url), "utf8");

    expect(source).toContain('needs_planning_review: { label: "Planning Review"');
    // Spec I2: `failed_pending_review` = automated triage; the user-decision
    // state is the separate `awaiting_user_review`.
    expect(source).toContain('failed_pending_review: { label: "Failure Triage"');
    expect(source).toContain('awaiting_user_review: { label: "Incomplete · Pending User Review"');
    expect(source).not.toContain('needs_planning_review: { label: "Pending Agent Review"');
    expect(source).not.toContain('failed_pending_review: { label: "Pending User Review"');
  });

  test("Live Diff tab requests and renders backend git diff bodies", () => {
    const source = readFileSync(new URL("../src/components/AgentViewportPanel.tsx", import.meta.url), "utf8");

    expect(source).toContain("const gitDiff = useCodeModeStore((state) => state.gitDiff);");
    expect(source).toContain("const loadGitDiff = useCodeModeStore((state) => state.loadGitDiff);");
    expect(source).toContain("void loadGitDiff(diffScope);");
    expect(source).toContain("buildLiveDiffRenderState({");
    expect(source).toContain('data-live-diff-git-body="true"');
    expect(source).toContain("data-live-diff-git-file={file.path}");
    expect(source).toContain("data-git-metadata-disclosure={file.path}");
    expect(source).toContain("<LiveDiffFileHeader");
    expect(source).toContain("data-git-diff-line-type={line.type}");
    expect(source).not.toContain("Do not fake");
  });

  test("Live Diff and Code panes preserve long lines with horizontal scrolling", () => {
    const viewportSource = readFileSync(new URL("../src/components/AgentViewportPanel.tsx", import.meta.url), "utf8");
    const codeBlockSource = readFileSync(new URL("../src/components/ui/CodeBlock.tsx", import.meta.url), "utf8");

    expect(viewportSource).toContain("min-w-full overflow-x-auto py-1");
    expect(viewportSource).toContain("grid w-max min-w-full grid-cols-[42px_max-content]");
    expect(viewportSource).toContain("grid w-max min-w-full grid-cols-[42px_16px_max-content]");
    expect(viewportSource).toContain("overflow-x-auto p-3 text-[10.5px]");
    expect(viewportSource).toContain("w-max min-w-full whitespace-pre");
    expect(codeBlockSource).toContain('overflowX: "auto"');
    expect(codeBlockSource).toContain('whiteSpace: "pre"');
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
    expect(timelineStoreSource).toContain("useCodeModeStore.getState().recordObservedRead(event);");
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
    expect(timelineStoreSource).toContain("useCodeModeStore.getState().recordObservedRead(event);");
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

  test("the viewport hydrates code mode state from the persisted backend root", () => {
    const source = readFileSync(new URL("../src/components/AgentViewportPanel.tsx", import.meta.url), "utf8");

    expect(source).toContain("function useCodeViewportWorkspaceHydration(enabled: boolean)");
    expect(source).toContain("const rootState = await codeModeGetWorkspaceRoot();");
    expect(source).toContain("await loadWorkspace(resolvedRoot);");
    expect(source).toContain("useCodeViewportWorkspaceHydration(true);");
    expect(source).toContain("codeViewportHydrationInFlightRoot === resolvedRoot");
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
    expect(source).toContain("if (current.selectedTaskId && !eventTargetsTask(event, current.selectedTaskId)) return;");
    expect(source).not.toContain("const tab = eventTab(event);\n      const current = liveRef.current;");
  });

  test("terminal tab renders persisted command summaries as output", () => {
    const source = readFileSync(new URL("../src/components/AgentViewportPanel.tsx", import.meta.url), "utf8");

    expect(source).toContain('obsString(observation, "stdout") || obsString(observation, "stdoutSummary")');
    expect(source).toContain('obsString(observation, "stderr") || obsString(observation, "stderrSummary")');
  });
});
