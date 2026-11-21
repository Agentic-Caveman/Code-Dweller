import { act, create, type ReactTestRenderer } from "react-test-renderer";
import { beforeEach, describe, expect, test, vi } from "vitest";
import type { WorkspaceGitActionState } from "../ipc/codeMode";
import { WorkspaceGitModal } from "./WorkspaceGitModal";
import { usePermissionStore, type PermissionRequestEvent } from "../stores/permissionStore";

const ipc = vi.hoisted(() => ({
  read: vi.fn(),
  commit: vi.fn(),
  push: vi.fn(),
  createBranch: vi.fn(),
  createPr: vi.fn(),
  generate: vi.fn(),
  review: vi.fn(),
}));
vi.mock("../ipc/codeMode", () => ({
  codeModeWorkspaceGitActionState: ipc.read,
  codeModeWorkspaceGitCommit: ipc.commit,
  codeModeWorkspaceGitPush: ipc.push,
  codeModeWorkspaceGitCreateAndCheckoutBranch: ipc.createBranch,
  codeModeWorkspaceGitCreatePr: ipc.createPr,
  codeModeWorkspaceGitReviewFile: ipc.review,
}));
vi.mock("../ipc/sessions", () => ({
  inferGitCommitPrep: ipc.generate,
}));

const state = (overrides: Partial<WorkspaceGitActionState> = {}): WorkspaceGitActionState => ({
  status: { currentBranch: "main", detached: false, hasChanges: true, stagedCount: 1, unstagedCount: 1, untrackedCount: 0, ahead: 0, behind: 0, addedLines: 147, removedLines: 44 },
  files: [
    { path: "staged.ts", staged: true, unstaged: false, addedLines: 100, removedLines: 40, stagedAddedLines: 100, stagedRemovedLines: 40 },
    { path: "unstaged.ts", staged: false, unstaged: true, addedLines: 47, removedLines: 4, stagedAddedLines: 0, stagedRemovedLines: 0 },
  ],
  reviewRequiredFiles: [],
  excludedCount: 0,
  excludedFiles: [],
  canCommit: true, canPush: false, canPushAfterCommit: true,
  pushTargets: [{
    remote: "origin",
    branch: "main",
    url: "https://github.com/example/project.git",
    trackingBranch: "origin/main",
    githubRepository: "example/project",
    defaultBranch: "main",
    canPush: false,
    canPushAfterCommit: true,
  }],
  pushRemote: "origin", pushTarget: "origin/main", trackingBranch: "origin/main",
  githubCliAvailable: true,
  githubRepository: "example/project",
  prBaseBranch: "main",
  prBlockedReason: null,
  blockedReason: null, commitBlockedReason: null, pushBlockedReason: "The current branch has nothing to push.",
  revision: "before",
  ...overrides,
});

let renderer: ReactTestRenderer;
let changed: ReturnType<typeof vi.fn>;
let closed: ReturnType<typeof vi.fn>;
async function mount(snapshot = state()) {
  ipc.read.mockResolvedValue(snapshot);
  changed = vi.fn(); closed = vi.fn();
  await act(async () => {
    renderer = create(<WorkspaceGitModal sessionId="session-a" onClose={closed} onChanged={changed} />, {
      createNodeMock: (element) => element.type === "dialog" ? { showModal() {}, close() {} } : null,
    });
  });
}
const action = (name: string) => renderer.root.findByProps({ "data-git-action": name });
const includeToggle = () => renderer.root.findAllByType("input").find((node) => node.props.type === "checkbox")!;
async function choose(value: "commit" | "commit-push" | "commit-push-pr") {
  const input = renderer.root.findAllByType("input").find((node) => node.props.value === value);
  if (!input) throw new Error("missing action " + value);
  await act(async () => input.props.onChange());
}
async function message(value = "Fix workspace overview") {
  await act(async () => renderer.root.findByType("textarea").props.onChange({ currentTarget: { value } }));
}

describe("explicit Workspace Git actions", () => {
  beforeEach(() => {
    vi.resetAllMocks();
    ipc.review.mockImplementation(async (_id, path, includeUnstaged, revision) => ({
      path, revision, includeUnstaged, contentHash: `sha-${path}`, reviewReceipt: `receipt-${path}`,
      diff: `diff --git a/${path} b/${path}\n--- a/${path}\n+++ b/${path}\n@@ -1 +1 @@\n-old\n+new\n`,
    }));
    usePermissionStore.setState({ requestsBySession: {} });
    vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  });

  test("opening only reads state and shows the branch and staged totals", async () => {
    await mount();
    expect(ipc.read).toHaveBeenCalledWith("session-a");
    expect(ipc.commit).not.toHaveBeenCalled();
    expect(ipc.push).not.toHaveBeenCalled();
    const text = JSON.stringify(renderer.toJSON());
    expect(text).toContain("main"); expect(text).toContain("Staged changes");
    expect(text).toContain("+100"); expect(text).toContain("-40");
    expect(renderer.root.findByProps({ "data-git-selected-file-count": true }).children.join("")).toBe("1");
    expect(action("commit").props.disabled).toBe(true);
  });

  test("review accounts for all changes and can inspect selected files with the standard diff controls", async () => {
    const testFile = { path: "setup.test.ts", staged: false, unstaged: true,
      addedLines: 58, removedLines: 0, stagedAddedLines: 0, stagedRemovedLines: 0 };
    const sourceFile = { ...testFile, path: "Setup.tsx", addedLines: 12, removedLines: 6 };
    await mount(state({
      files: [testFile], reviewRequiredFiles: [sourceFile],
      status: { ...state().status, addedLines: 70, removedLines: 6 },
    }));
    const prepare = JSON.stringify(renderer.toJSON());
    expect(prepare).toContain("Uncommitted changes");
    expect(prepare).not.toContain("Review and select files");
    const summary = renderer.root.findByProps({ "data-git-commit-summary": true });
    expect(summary.findAllByType("span").map((node) => node.children.join(""))).toEqual(expect.arrayContaining(["+58", "-0"]));
    await act(async () => renderer.root.findByProps({ "data-git-review-view": true }).props.onClick());
    expect(renderer.root.findByProps({ "data-git-review-view": true }).children.join("")).toBe("Review files (2)");
    const lineCounts = (path: string) => renderer.root.findByProps({ "data-git-review-lines": path })
      .findAllByType("span").slice(1).map((span) => span.children.join(""));
    expect(lineCounts(testFile.path)).toEqual(["+58", "-0"]);
    expect(lineCounts(sourceFile.path)).toEqual(["+12", "-6"]);
    const preview = (path: string) => act(async () =>
      renderer.root.findByProps({ "data-git-preview-file": path }).props.onClick());
    await preview(testFile.path);
    expect(ipc.review).toHaveBeenLastCalledWith("session-a", testFile.path, true, "before");
    expect(renderer.root.findAllByProps({ "data-git-approve-exact-diff": true })).toHaveLength(0);
    const chooseDisplay = (option: string) => act(async () =>
      renderer.root.findByProps({ "data-control-option": option }).props.onClick());
    await chooseDisplay("split");
    await chooseDisplay("wrap");
    expect(renderer.root.findByProps({ "data-git-diff-layout": "split", "data-git-diff-wrap": "true" })).toBeDefined();
    await preview(sourceFile.path);
    expect(renderer.root.findByProps({ "data-git-approve-exact-diff": true })).toBeDefined();
    await message();
    expect(action("commit").props.disabled).toBe(false);
  });

  test("unstaged inclusion changes the review scope and is passed only on explicit commit", async () => {
    await mount(); await message();
    expect(action("commit").props.disabled).toBe(false);
    await act(async () => includeToggle().props.onChange({ currentTarget: { checked: true } }));
    expect(renderer.root.findByProps({ "data-git-selected-file-count": true }).children.join("")).toBe("2");
    expect(ipc.commit).not.toHaveBeenCalled();
    await act(async () => action("commit").props.onClick());
    expect(ipc.commit).toHaveBeenCalledWith("session-a", "Fix workspace overview", true, "before", [], [], ["staged.ts", "unstaged.ts"]);
    expect(ipc.push).not.toHaveBeenCalled(); expect(changed).toHaveBeenCalled();
  });

  test("clean ahead branch does not turn the commit workflow into an ambiguous push-only action", async () => {
    await mount(state({ files: [], canCommit: false, canPush: true }));
    expect(action("commit").props.disabled).toBe(true);
    expect(renderer.root.findAllByProps({ "data-git-action": "push" })).toHaveLength(0);
    expect(ipc.push).not.toHaveBeenCalled();
  });

  test("session-owned unstaged-only work defaults into the commit scope", async () => {
    await mount(state({ files: [state().files[1]] })); await message();
    expect(action("commit").props.disabled).toBe(false);
    expect(includeToggle().props.checked).toBe(true);
    expect(renderer.root.findByProps({ "data-git-selected-file-count": true }).children.join("")).toBe("1");
  });

  test("a branch behind its upstream still allows local commit but cannot Commit and push", async () => {
    await mount(state({
      status: { ...state().status, behind: 2 },
      canPush: false,
      canPushAfterCommit: false,
      pushTargets: [{ ...state().pushTargets[0], canPushAfterCommit: false }],
    })); await message();
    expect(action("commit").props.disabled).toBe(false);
    await choose("commit-push");
    expect(action("commit-push").props.disabled).toBe(true);
  });

  test("detached, blocked, missing remote and up-to-date states do not enable invalid actions", async () => {
    await mount(state({
      canCommit: false, canPush: false, pushRemote: null,
      blockedReason: "Resolve conflicts first",
      commitBlockedReason: "Resolve conflicts first",
      pushBlockedReason: "Resolve conflicts first",
    }));
    await message();
    expect(action("commit").props.disabled).toBe(true);
    await choose("commit-push");
    expect(action("commit-push").props.disabled).toBe(true);
    await choose("commit-push-pr");
    expect(action("commit-push-pr").props.disabled).toBe(true);
    expect(JSON.stringify(renderer.toJSON())).toContain("Resolve conflicts first");
  });

  test("other workspace changes are available for exact human review, not permanently excluded", async () => {
    await mount(state({
      excludedCount: 2,
      excludedFiles: [
        { path: "other-a.ts", staged: false, unstaged: true, addedLines: 3, removedLines: 1, stagedAddedLines: 0, stagedRemovedLines: 0 },
        { path: "other-b.ts", staged: true, unstaged: false, addedLines: 2, removedLines: 0, stagedAddedLines: 2, stagedRemovedLines: 0 },
      ],
    }));
    const text = JSON.stringify(renderer.toJSON());
    expect(text).toContain("approval before inclusion.");
    await act(async () => renderer.root.findByProps({ "data-git-review-view": true }).props.onClick());
    expect(JSON.stringify(renderer.toJSON())).toContain("Include unstaged");
    const initialCounts = renderer.root.findByProps({ "data-git-review-lines": "other-a.ts" });
    expect(initialCounts.findAllByType("span").slice(1).map((span) => span.children.join(""))).toEqual(["+3", "-1"]);
    await act(async () => renderer.root.findByProps({ "data-git-prepare-view": true }).props.onClick());
    await act(async () => includeToggle().props.onChange({ currentTarget: { checked: true } }));
    await act(async () => renderer.root.findByProps({ "data-git-review-view": true }).props.onClick());
    const reviewed = JSON.stringify(renderer.toJSON());
    expect(reviewed).toContain("other-a.ts");
    expect(reviewed).toContain("other-b.ts");
    const unstagedCounts = renderer.root.findByProps({ "data-git-review-lines": "other-a.ts" });
    expect(unstagedCounts.findAllByType("span").slice(1).map((span) => span.children.join(""))).toEqual(["+3", "-1"]);
    const stagedCounts = renderer.root.findByProps({ "data-git-review-lines": "other-b.ts" });
    expect(stagedCounts.findAllByType("span").slice(1).map((span) => span.children.join(""))).toEqual(["+2", "-0"]);
    expect(ipc.review).not.toHaveBeenCalled();
    await act(async () => includeToggle().props.onChange({ currentTarget: { checked: false } }));
    await act(async () => renderer.root.findByProps({ "data-git-preview-file": "other-a.ts" }).props.onClick());
    expect(ipc.review).toHaveBeenCalledWith("session-a", "other-a.ts", true, "before");
    expect(renderer.root.findByProps({ "data-git-exact-review": true })).toBeDefined();
    expect(renderer.root.findAllByProps({ "data-git-approve-exact-diff": true })).toHaveLength(0);
  });

  test("accepted worker changes with mixed provenance require explicit whole-file review", async () => {
    const reviewed = { path: "worker.rs", staged: false, unstaged: true,
      addedLines: 20, removedLines: 3, stagedAddedLines: 0, stagedRemovedLines: 0 };
    const unrelated = { ...reviewed, path: "other-session.rs" };
    await mount(state({
      files: [], reviewRequiredFiles: [reviewed],
      excludedCount: 1, excludedFiles: [unrelated],
    }));
    await message();
    expect(action("commit").props.disabled).toBe(true);
    await act(async () => renderer.root.findByProps({ "data-git-review-view": true }).props.onClick());
    const before = JSON.stringify(renderer.toJSON());
    expect(before).toContain("worker.rs");
    expect(before).toContain("other-session.rs");
    expect(before).toContain("Only an explicit approval");
    const fileButton = renderer.root.findAllByType("button").find((node) =>
      node.findAllByType("span").some((span) => span.children.includes("worker.rs")))!;
    await act(async () => fileButton.props.onClick());
    expect(renderer.root.findByProps({ "data-git-exact-review": true })).toBeDefined();
    await act(async () => renderer.root.findByProps({ "data-git-approve-exact-diff": true }).props.onClick());
    expect(action("commit").props.disabled).toBe(false);
    await act(async () => action("commit").props.onClick());
    expect(ipc.commit).toHaveBeenCalledWith(
      "session-a", "Fix workspace overview", true, "before", [],
      [{ path: "worker.rs", revision: "before", contentHash: "sha-worker.rs", reviewReceipt: "receipt-worker.rs" }], [],
    );
  });

  test("each approved file is content-bound and removing its approval excludes it", async () => {
    const reviewA = { path: "worker-a.rs", staged: false, unstaged: true,
      addedLines: 10, removedLines: 2, stagedAddedLines: 0, stagedRemovedLines: 0 };
    const reviewB = { ...reviewA, path: "worker-b.rs" };
    await mount(state({ files: [], reviewRequiredFiles: [reviewA, reviewB] }));
    await message("Commit only reviewed changes");
    const fileButton = (name: string) => renderer.root.findAllByType("button").find((node) =>
      node.props.onClick && node.findAllByType("span").some((span) => span.children.includes(name)))!;
    await act(async () => renderer.root.findByProps({ "data-git-review-view": true }).props.onClick());
    await act(async () => fileButton("worker-a.rs").props.onClick());
    await act(async () => renderer.root.findByProps({ "data-git-approve-exact-diff": true }).props.onClick());
    await act(async () => fileButton("worker-b.rs").props.onClick());
    await act(async () => renderer.root.findByProps({ "data-git-approve-exact-diff": true }).props.onClick());
    const removes = renderer.root.findAllByType("button").filter((node) => node.children.includes("Remove"));
    await act(async () => removes[0].props.onClick());
    expect(action("commit").props.disabled).toBe(false);
    await act(async () => action("commit").props.onClick());
    expect(ipc.commit).toHaveBeenCalledWith(
      "session-a", "Commit only reviewed changes", true, "before", [],
      [{ path: "worker-b.rs", revision: "before", contentHash: "sha-worker-b.rs", reviewReceipt: "receipt-worker-b.rs" }], [],
    );
  });

  test("bulk review shows exact diffs then approves every unverified file once without staging", async () => {
    const first = { path: "unowned-a.ts", staged: false, unstaged: true,
      addedLines: 4, removedLines: 1, stagedAddedLines: 0, stagedRemovedLines: 0 };
    const second = { ...first, path: "unowned-b.ts" };
    await mount(state({ files: [], reviewRequiredFiles: [first], excludedFiles: [second], excludedCount: 1 }));
    await message("Commit both reviewed files");
    expect(action("commit").props.disabled).toBe(true);
    await act(async () => renderer.root.findByProps({ "data-git-review-all": true }).props.onClick());
    expect(ipc.review).toHaveBeenCalledTimes(2);
    expect(ipc.review).toHaveBeenCalledWith("session-a", "unowned-a.ts", true, "before");
    expect(ipc.review).toHaveBeenCalledWith("session-a", "unowned-b.ts", true, "before");
    expect(renderer.root.findByProps({ "data-git-batch-review": true })).toBeDefined();
    expect(action("commit").props.disabled).toBe(true);
    expect(ipc.commit).not.toHaveBeenCalled();
    await act(async () => renderer.root.findByProps({ "data-git-batch-file": "unowned-b.ts" }).props.onClick());
    expect(renderer.root.findByProps({ "data-git-batch-patch": "unowned-b.ts" })).toBeDefined();
    await act(async () => renderer.root.findByProps({ "data-git-approve-all": true }).props.onClick());
    expect(JSON.stringify(renderer.toJSON())).toContain("Approved 2 exact file diffs");
    expect(ipc.commit).not.toHaveBeenCalled();
    await act(async () => renderer.root.findByProps({ "data-git-prepare-view": true }).props.onClick());
    expect(renderer.root.findByProps({ "data-git-selected-file-count": true }).children.join("")).toBe("2");
    await act(async () => action("commit").props.onClick());
    expect(ipc.commit).toHaveBeenCalledWith("session-a", "Commit both reviewed files", true,
      "before", [], [
        { path: "unowned-a.ts", revision: "before", contentHash: "sha-unowned-a.ts", reviewReceipt: "receipt-unowned-a.ts" },
        { path: "unowned-b.ts", revision: "before", contentHash: "sha-unowned-b.ts", reviewReceipt: "receipt-unowned-b.ts" },
      ], []);
  });

  test("bulk approval fails closed if even one exact file diff is unavailable", async () => {
    const files = ["ok.ts", "binary.dat"].map((path) => ({ path, staged: true, unstaged: false,
      addedLines: 2, removedLines: 1, stagedAddedLines: 2, stagedRemovedLines: 1 }));
    ipc.review.mockImplementation(async (_id, path, scope, revision) => {
      if (path === "binary.dat") throw new Error("No reviewable text diff");
      return { path, revision, includeUnstaged: scope, contentHash: `sha-${path}`,
        reviewReceipt: `receipt-${path}`, diff: `diff --git a/${path} b/${path}\n+new\n` };
    });
    await mount(state({ files: [], excludedCount: 2, excludedFiles: files }));
    await act(async () => renderer.root.findByProps({ "data-git-review-all": true }).props.onClick());
    expect(JSON.stringify(renderer.toJSON())).toContain("Approve all unavailable");
    expect(JSON.stringify(renderer.toJSON())).toContain("binary.dat");
    expect(renderer.root.findAllByProps({ "data-git-approve-all": true })).toHaveLength(0);
    await act(async () => renderer.root.findByProps({ "data-git-prepare-view": true }).props.onClick());
    expect(renderer.root.findByProps({ "data-git-selected-file-count": true }).children.join("")).toBe("0");
    expect(action("commit").props.disabled).toBe(true);
    expect(ipc.commit).not.toHaveBeenCalled();
  });

  test("bulk approval rejects Git revisions that change while collecting diffs", async () => {
    const unowned = { path: "unowned.ts", staged: true, unstaged: false,
      addedLines: 2, removedLines: 1, stagedAddedLines: 2, stagedRemovedLines: 1 };
    await mount(state({ files: [], excludedFiles: [unowned], excludedCount: 1 }));
    ipc.read.mockResolvedValue(state({ revision: "changed", files: [], excludedFiles: [unowned], excludedCount: 1 }));
    await act(async () => renderer.root.findByProps({ "data-git-review-all": true }).props.onClick());
    expect(JSON.stringify(renderer.toJSON())).toContain("Git changed during batch review");
    expect(renderer.root.findAllByProps({ "data-git-approve-all": true })).toHaveLength(0);
    expect(action("commit").props.disabled).toBe(true);
    expect(ipc.commit).not.toHaveBeenCalled();
  });

  test("changing staged scope while bulk diffs load discards their obsolete approval receipts", async () => {
    const file = { path: "staged-and-unstaged.ts", staged: true, unstaged: true,
      addedLines: 3, removedLines: 1, stagedAddedLines: 1, stagedRemovedLines: 0 };
    let resolveReview!: (preview: unknown) => void;
    ipc.review.mockImplementation(() => new Promise((resolve) => { resolveReview = resolve; }));
    await mount(state({ files: [], excludedFiles: [file], excludedCount: 1 }));
    expect(includeToggle().props.checked).toBe(true);
    await act(async () => renderer.root.findByProps({ "data-git-review-all": true }).props.onClick());
    expect(JSON.stringify(renderer.toJSON())).toContain("Loading exact file diffs");
    await act(async () => renderer.root.findByProps({ "data-git-prepare-view": true }).props.onClick());
    await act(async () => includeToggle().props.onChange({ currentTarget: { checked: false } }));
    await act(async () => {
      resolveReview({ path: file.path, revision: "before", includeUnstaged: true,
        contentHash: "sha-old", reviewReceipt: "receipt-old", diff: "diff --git a/a b/a\n+old\n" });
      await Promise.resolve();
    });
    await act(async () => renderer.root.findByProps({ "data-git-review-view": true }).props.onClick());
    expect(renderer.root.findAllByProps({ "data-git-approve-all": true })).toHaveLength(0);
    expect(renderer.root.findByProps({ "data-git-review-all": true }).props.disabled).toBe(false);
    expect(action("commit").props.disabled).toBe(true);
    expect(ipc.commit).not.toHaveBeenCalled();
  });

  test("AI generation describes all session-owned changes without changing commit selection", async () => {
    ipc.generate.mockResolvedValue({ message: "Refine workspace Git controls", paths: ["staged.ts"], rationale: "Scope matches." });
    await mount();
    const prep = renderer.root.findByProps({ "data-git-full-prep": true });
    const generate = renderer.root.findByProps({ "data-git-generate-message": true });
    expect(prep.props.title).toContain("may change which files are selected");
    expect(generate.props.title).toContain("Only writes the commit message");
    expect(prep.props["data-help"]).toBe(prep.props.title);
    expect(generate.props["data-help"]).toBe(generate.props.title);
    await act(async () => renderer.root.findByProps({ "data-git-generate-message": true }).props.onClick());
    expect(ipc.generate).toHaveBeenCalledTimes(1);
    expect(ipc.generate.mock.calls[0][0]).toBe("session-a");
    expect(ipc.generate.mock.calls[0][1]).toContain("staged.ts (+100 -40; staged)");
    expect(ipc.generate.mock.calls[0][1]).toContain("diff --git");
    expect(includeToggle().props.checked).toBe(false);
    expect(renderer.root.findByType("textarea").props.value).toBe("Refine workspace Git controls");
    expect(ipc.commit).not.toHaveBeenCalled();
    expect(ipc.push).not.toHaveBeenCalled();
  });

  test("Full Commit Prep may suggest an unattributed file but cannot approve or commit it", async () => {
    ipc.generate.mockResolvedValue({
      message: "Improve Git review",
      paths: ["unverified.ts"],
      rationale: "The change is relevant to the requested task.",
    });
    const unverified = {
      path: "unverified.ts", staged: false, unstaged: true,
      addedLines: 12, removedLines: 0, stagedAddedLines: 0, stagedRemovedLines: 0,
    };
    await mount(state({
      files: [], reviewRequiredFiles: [], excludedFiles: [unverified], excludedCount: 1,
    }));
    expect(action("commit").props.disabled).toBe(true);
    await act(async () => renderer.root.findByProps({ "data-git-full-prep": true }).props.onClick());
    expect(renderer.root.findByType("textarea").props.value).toBe("Improve Git review");
    expect(JSON.stringify(renderer.toJSON())).toContain("Review these recommended files");
    expect(action("commit").props.disabled).toBe(true);
    expect(ipc.commit).not.toHaveBeenCalled();
  });

  test("Full Commit Prep bounds simultaneous patch reads and continues when a binary preview fails", async () => {
    const files = Array.from({ length: 7 }, (_, index) => ({
      path: `change-${index}.ts`, staged: true, unstaged: false,
      addedLines: 1, removedLines: 0, stagedAddedLines: 1, stagedRemovedLines: 0,
    }));
    let active = 0;
    let peak = 0;
    ipc.review.mockImplementation(async (_id, path, includeUnstaged, revision) => {
      active += 1;
      peak = Math.max(peak, active);
      await Promise.resolve();
      active -= 1;
      if (path === "change-1.ts") throw new Error("Binary diff");
      return { path, revision, includeUnstaged, contentHash: `sha-${path}`, reviewReceipt: `receipt-${path}`,
        diff: `diff --git a/${path} b/${path}\n+working patch\n` };
    });
    ipc.generate.mockResolvedValue({ message: "Update tracked files", paths: files.map((file) => file.path), rationale: "All relevant." });
    await mount(state({ files, reviewRequiredFiles: [], excludedFiles: [] }));
    await act(async () => renderer.root.findByProps({ "data-git-full-prep": true }).props.onClick());
    expect(peak).toBeGreaterThan(1);
    expect(peak).toBeLessThanOrEqual(3);
    expect(ipc.generate).toHaveBeenCalledTimes(1);
    expect(ipc.generate.mock.calls[0][1]).toContain("Exact text patch unavailable");
    expect(JSON.stringify(renderer.toJSON())).toContain("Exact patches were unavailable for 1 file(s): change-1.ts");
    expect(renderer.root.findByType("textarea").props.value).toBe("Update tracked files");
    expect(ipc.commit).not.toHaveBeenCalled();
  });

  test("AI prep keeps human-approved files selected even when its proposal omits them", async () => {
    const human = { path: "human-reviewed.ts", staged: true, unstaged: false,
      addedLines: 2, removedLines: 1, stagedAddedLines: 2, stagedRemovedLines: 1 };
    ipc.generate.mockResolvedValue({ message: "Scope verified change", paths: ["staged.ts"], rationale: "Verified file is relevant." });
    await mount(state({ files: [state().files[0]], reviewRequiredFiles: [human] }));
    await act(async () => renderer.root.findByProps({ "data-git-review-view": true }).props.onClick());
    const fileButton = renderer.root.findAllByType("button").find((node) =>
      node.props.onClick && node.findAllByType("span").some((span) => span.children.includes("human-reviewed.ts")))!;
    await act(async () => fileButton.props.onClick());
    await act(async () => renderer.root.findByProps({ "data-git-approve-exact-diff": true }).props.onClick());
    await act(async () => renderer.root.findByProps({ "data-git-prepare-view": true }).props.onClick());
    await act(async () => renderer.root.findByProps({ "data-git-full-prep": true }).props.onClick());
    expect(renderer.root.findByProps({ "data-git-selected-file-count": true }).children.join("")).toBe("2");
    expect(JSON.stringify(renderer.toJSON())).toContain("previously approved file(s) remain selected");
    await act(async () => action("commit").props.onClick());
    expect(ipc.commit).toHaveBeenCalledWith("session-a", "Scope verified change", false, "before", [],
      [{ path: "human-reviewed.ts", revision: "before", contentHash: "sha-human-reviewed.ts", reviewReceipt: "receipt-human-reviewed.ts" }], ["staged.ts"]);
  });

  test("switching staged scope removes prior exact-file approvals", async () => {
    const unverified = {
      path: "unverified.ts", staged: true, unstaged: true,
      addedLines: 3, removedLines: 1, stagedAddedLines: 1, stagedRemovedLines: 0,
    };
    await mount(state({ files: [], excludedFiles: [unverified], excludedCount: 1 }));
    await message();
    await act(async () => renderer.root.findByProps({ "data-git-review-view": true }).props.onClick());
    const button = renderer.root.findAllByType("button").find((node) =>
      node.props.onClick && node.findAllByType("span").some((span) => span.children.includes("unverified.ts")))!;
    await act(async () => button.props.onClick());
    await act(async () => renderer.root.findByProps({ "data-git-approve-exact-diff": true }).props.onClick());
    expect(action("commit").props.disabled).toBe(false);
    await act(async () => renderer.root.findByProps({ "data-git-prepare-view": true }).props.onClick());
    await act(async () => includeToggle().props.onChange({ currentTarget: { checked: true } }));
    expect(action("commit").props.disabled).toBe(true);
    expect(ipc.commit).not.toHaveBeenCalled();
  });

  test("failed AI commit-message generation reports an error without replacing the user's text", async () => {
    ipc.generate.mockRejectedValue(new Error("Commit message generation reached the model output limit before completing a subject"));
    await mount();
    await message("My reviewed commit subject");
    await act(async () => renderer.root.findByProps({ "data-git-generate-message": true }).props.onClick());
    expect(renderer.root.findByType("textarea").props.value).toBe("My reviewed commit subject");
    expect(JSON.stringify(renderer.toJSON())).toContain("Commit message generation failed");
    expect(JSON.stringify(renderer.toJSON())).toContain("model output limit");
    expect(ipc.commit).not.toHaveBeenCalled();
  });

  test("Commit and push refreshes the revision between the two actions", async () => {
    await mount(); await message();
    ipc.read.mockResolvedValue(state({ revision: "after", canPush: true }));
    await choose("commit-push");
    await act(async () => action("commit-push").props.onClick());
    expect(ipc.commit).toHaveBeenCalledWith("session-a", "Fix workspace overview", false, "before", [], [], ["staged.ts", "unstaged.ts"]);
    expect(ipc.push).toHaveBeenCalledWith("session-a", "after", "origin");
  });

  test("Commit + Push + PR creates a feature branch when currently on the base branch", async () => {
    await mount(); await message();
    await choose("commit-push-pr");
    expect(action("commit-push-pr").props.disabled).toBe(true);
    await act(async () => renderer.root.findByProps({ "data-git-pr-body": true }).props.onChange({
      currentTarget: { value: "Human-readable report\n\n<!-- code-dweller-contribution:v1 -->" },
    }));
    await act(async () => renderer.root.findByProps({ "data-git-pr-approve": true }).props.onChange({
      currentTarget: { checked: true },
    }));
    expect(action("commit-push-pr").props.disabled).toBe(false);
    const feature = "codedweller/fix-workspace-overview";
    const branchState = state({
      revision: "branch",
      status: { ...state().status, currentBranch: feature },
      pushTarget: `origin/${feature}`,
      pushTargets: [{ ...state().pushTargets[0], branch: feature, trackingBranch: null }],
    });
    const committedState = state({
      ...branchState,
      revision: "committed",
      files: [],
      canCommit: false,
      canPush: true,
      pushTargets: [{ ...branchState.pushTargets[0], canPush: true }],
    });
    const pushedState = state({
      ...committedState,
      revision: "pushed",
      canPush: false,
      pushTargets: [{ ...committedState.pushTargets[0], canPush: false }],
    });
    ipc.read
      .mockResolvedValueOnce(branchState)
      .mockResolvedValueOnce(committedState)
      .mockResolvedValueOnce(pushedState);
    ipc.createPr.mockResolvedValue({
      url: "https://github.com/example/project/pull/7",
      repository: "example/project",
      baseBranch: "main",
      headBranch: feature,
    });

    await act(async () => action("commit-push-pr").props.onClick());

    expect(ipc.createBranch).toHaveBeenCalledWith(feature, "session-a");
    expect(ipc.commit).toHaveBeenCalledWith("session-a", "Fix workspace overview", false, "branch", [], [], ["staged.ts", "unstaged.ts"]);
    expect(ipc.push).toHaveBeenCalledWith("session-a", "committed", "origin");
    expect(ipc.createPr).toHaveBeenCalledWith(
      "session-a",
      "origin",
      "main",
      "Fix workspace overview",
      "pushed",
      "Human-readable report\n\n<!-- code-dweller-contribution:v1 -->",
    );
    expect(JSON.stringify(renderer.toJSON())).toContain("https://github.com/example/project/pull/7");
    expect(closed).not.toHaveBeenCalled();
  });

  test("editing the exact PR payload revokes the approval before any commit or push", async () => {
    await mount(); await message();
    await choose("commit-push-pr");
    await act(async () => renderer.root.findByProps({ "data-git-pr-approve": true }).props.onChange({
      currentTarget: { checked: true },
    }));
    expect(action("commit-push-pr").props.disabled).toBe(false);
    await act(async () => renderer.root.findByProps({ "data-git-pr-body": true }).props.onChange({
      currentTarget: { value: "Changed description" },
    }));
    expect(action("commit-push-pr").props.disabled).toBe(true);
    await act(async () => action("commit-push-pr").props.onClick());
    expect(ipc.commit).not.toHaveBeenCalled();
    expect(ipc.createPr).not.toHaveBeenCalled();
  });

  test("a successful commit followed by denied/failed push stays visibly committed and retryable", async () => {
    await mount(); await message();
    ipc.read.mockResolvedValue(state({ revision: "after", files: [], canCommit: false, canPush: true }));
    ipc.push.mockRejectedValue({ message: "Push denied by policy" });
    await choose("commit-push");
    await act(async () => action("commit-push").props.onClick());
    expect(JSON.stringify(renderer.toJSON())).toContain("Committed, but push failed: Push denied by policy");
    expect(closed).not.toHaveBeenCalled(); expect(changed).toHaveBeenCalled();
    expect(action("commit-push").props.disabled).toBe(true);
  });

  test("read failure is shown explicitly and cannot execute Git", async () => {
    ipc.read.mockRejectedValue(new Error("Repository unavailable"));
    await act(async () => { renderer = create(<WorkspaceGitModal sessionId="session-a" onClose={() => {}} onChanged={() => {}} />); });
    expect(JSON.stringify(renderer.toJSON())).toContain("Repository unavailable");
    expect(ipc.commit).not.toHaveBeenCalled(); expect(ipc.push).not.toHaveBeenCalled();
  });

  test("the existing broker prompt is available inside the modal only for its owner session", async () => {
    const request = {
      type: "permissionRequested", requestId: "workspace-git:push-a", sessionId: "session-a",
      actionType: "run", actionClass: "external_irreversible", description: "Push main to origin",
      toolName: "run_command", origin: "user-ui", protectedBoundary: true,
      actionLabel: "Push main to origin", userFacingTitle: "Push to remote", userFacingRisk: "Publishes commits",
      appAssessmentText: "Explicit Git push requested", standingGrant: { label: null, command: "git push origin main", cwd: "E:/project" },
    } as PermissionRequestEvent;
    usePermissionStore.setState({ requestsBySession: { "session-a": [request] } });
    await mount();
    expect(renderer.root.findAllByProps({ "data-permission-prompt": "true" })).toHaveLength(1);
    expect(ipc.commit).not.toHaveBeenCalled(); expect(ipc.push).not.toHaveBeenCalled();
    await act(async () => renderer.update(<WorkspaceGitModal sessionId="session-b" onClose={() => {}} onChanged={() => {}} />));
    expect(renderer.root.findAllByProps({ "data-permission-prompt": "true" })).toHaveLength(0);
  });
});
