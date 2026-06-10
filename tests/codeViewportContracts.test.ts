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
