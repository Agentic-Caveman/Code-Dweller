import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";

describe("Code Viewport git diff contracts", () => {
  test("Live Diff tab requests and renders backend git diff bodies", () => {
    const source = readFileSync(new URL("../src/components/AgentViewportPanel.tsx", import.meta.url), "utf8");

    expect(source).toContain("const gitDiff = useCodeModeStore((state) => state.gitDiff);");
    expect(source).toContain("const loadGitDiff = useCodeModeStore((state) => state.loadGitDiff);");
    expect(source).toContain("void loadGitDiff(diffScope);");
    expect(source).toContain("buildLiveDiffRenderState({");
    expect(source).toContain('data-live-diff-git-body="true"');
    expect(source).toContain("data-git-diff-line-type={line.type}");
    expect(source).not.toContain("Do not fake");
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


describe("Code Viewport detached parity contracts", () => {
  test("detached route mounts the Code Viewport identity", () => {
    const source = readFileSync(new URL("../src/App.tsx", import.meta.url), "utf8");

    expect(source).toContain('{panelId === "codeViewport" && <AgentViewportPanel panelId="codeViewport" mode="detached" PanelChrome={PanelChrome} />}');
  });

  test("Code Viewport hydrates code mode state from the persisted backend root", () => {
    const source = readFileSync(new URL("../src/components/AgentViewportPanel.tsx", import.meta.url), "utf8");

    expect(source).toContain("function useCodeViewportWorkspaceHydration(enabled: boolean)");
    expect(source).toContain("const rootState = await codeModeGetWorkspaceRoot();");
    expect(source).toContain("await loadWorkspace(resolvedRoot);");
    expect(source).toContain("useCodeViewportWorkspaceHydration(isCodeViewport);");
    expect(source).toContain("codeViewportHydrationInFlightRoot === resolvedRoot");
  });

  test("Live Diff waits for a hydrated workspace root before loading git diff", () => {
    const source = readFileSync(new URL("../src/components/AgentViewportPanel.tsx", import.meta.url), "utf8");
    const gitDiffEffect = source.match(/useEffect\(\(\) => \{\n    if \(!isCodeViewport \|\| !codeWorkspaceRoot\) return;[\s\S]*?\}, \[codeWorkspaceRoot, diffScope, isCodeViewport, loadGitDiff\]\);/)?.[0] ?? "";

    expect(gitDiffEffect).toContain("if (!isCodeViewport || !codeWorkspaceRoot) return;");
    expect(gitDiffEffect).toContain("void loadGitDiff(diffScope);");
  });

  test("Code Viewport tab list intentionally excludes Status", () => {
    const source = readFileSync(new URL("../src/components/AgentViewportPanel.tsx", import.meta.url), "utf8");
    const codeTabs = source.match(/const CODE_TABS = \[[\s\S]*?\] as const/)?.[0] ?? "";

    expect(codeTabs).toContain('id: "live_diff"');
    expect(codeTabs).toContain('id: "code"');
    expect(codeTabs).toContain('id: "terminal"');
    expect(codeTabs).toContain('id: "browser"');
    expect(codeTabs).toContain('id: "reasoning"');
    expect(codeTabs).not.toContain('id: "status"');
    expect(source).toContain('if (isCodeViewport && activeTab === "status")');
    expect(source).toContain('setActiveTabState("live_diff")');
  });
});
