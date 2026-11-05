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
}));
vi.mock("../ipc/codeMode", () => ({
  codeModeWorkspaceGitActionState: ipc.read,
  codeModeWorkspaceGitCommit: ipc.commit,
  codeModeWorkspaceGitPush: ipc.push,
  codeModeWorkspaceGitCreateAndCheckoutBranch: ipc.createBranch,
  codeModeWorkspaceGitCreatePr: ipc.createPr,
}));
vi.mock("../ipc/sessions", () => ({
  inferGitCommitMessage: ipc.generate,
}));

const state = (overrides: Partial<WorkspaceGitActionState> = {}): WorkspaceGitActionState => ({
  status: { currentBranch: "main", detached: false, hasChanges: true, stagedCount: 1, unstagedCount: 1, untrackedCount: 0, ahead: 0, behind: 0, addedLines: 147, removedLines: 44 },
  files: [
    { path: "staged.ts", staged: true, unstaged: false, addedLines: 100, removedLines: 40, stagedAddedLines: 100, stagedRemovedLines: 40 },
    { path: "unstaged.ts", staged: false, unstaged: true, addedLines: 47, removedLines: 4, stagedAddedLines: 0, stagedRemovedLines: 0 },
  ],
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
    usePermissionStore.setState({ requestsBySession: {} });
    vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  });

  test("opening only reads state, shows the branch/live totals and staged scope", async () => {
    await mount();
    expect(ipc.read).toHaveBeenCalledWith("session-a");
    expect(ipc.commit).not.toHaveBeenCalled();
    expect(ipc.push).not.toHaveBeenCalled();
    const text = JSON.stringify(renderer.toJSON());
    expect(text).toContain("main"); expect(text).toContain("+147"); expect(text).toContain("-44");
    expect(text).toContain("staged.ts"); expect(text).not.toContain("unstaged.ts");
    expect(action("commit").props.disabled).toBe(true);
  });

  test("unstaged inclusion changes the review scope and is passed only on explicit commit", async () => {
    await mount(); await message();
    expect(action("commit").props.disabled).toBe(false);
    await act(async () => includeToggle().props.onChange({ currentTarget: { checked: true } }));
    expect(JSON.stringify(renderer.toJSON())).toContain("unstaged.ts");
    expect(ipc.commit).not.toHaveBeenCalled();
    await act(async () => action("commit").props.onClick());
    expect(ipc.commit).toHaveBeenCalledWith("session-a", "Fix workspace overview", true, "before");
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
    expect(JSON.stringify(renderer.toJSON())).toContain("unstaged.ts");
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

  test("other workspace changes are explicitly excluded from the reviewed session scope", async () => {
    await mount(state({
      excludedCount: 2,
      excludedFiles: [
        { path: "other-a.ts", staged: false, unstaged: true, addedLines: 3, removedLines: 1, stagedAddedLines: 0, stagedRemovedLines: 0 },
        { path: "other-b.ts", staged: true, unstaged: false, addedLines: 2, removedLines: 0, stagedAddedLines: 2, stagedRemovedLines: 0 },
      ],
    }));
    const text = JSON.stringify(renderer.toJSON());
    expect(text).toContain("not owned by this session");
    expect(text).toContain("other-a.ts");
    expect(text).toContain("other-b.ts");
  });

  test("AI generation describes all session-owned changes without changing commit selection", async () => {
    ipc.generate.mockResolvedValue({ message: "Refine workspace Git controls" });
    await mount();
    await act(async () => renderer.root.findByProps({ "data-git-generate-message": true }).props.onClick());
    expect(ipc.generate).toHaveBeenCalledTimes(1);
    expect(ipc.generate.mock.calls[0][0]).toBe("session-a");
    expect(ipc.generate.mock.calls[0][1]).toContain("staged.ts (+100 -40; staged)");
    expect(ipc.generate.mock.calls[0][1]).toContain("unstaged.ts (+47 -4; unstaged)");
    expect(includeToggle().props.checked).toBe(false);
    expect(renderer.root.findByType("textarea").props.value).toBe("Refine workspace Git controls");
    expect(ipc.commit).not.toHaveBeenCalled();
    expect(ipc.push).not.toHaveBeenCalled();
  });

  test("Commit and push refreshes the revision between the two actions", async () => {
    await mount(); await message();
    ipc.read.mockResolvedValue(state({ revision: "after", canPush: true }));
    await choose("commit-push");
    await act(async () => action("commit-push").props.onClick());
    expect(ipc.commit).toHaveBeenCalledWith("session-a", "Fix workspace overview", false, "before");
    expect(ipc.push).toHaveBeenCalledWith("session-a", "after", "origin");
  });

  test("Commit + Push + PR creates a feature branch when currently on the base branch", async () => {
    await mount(); await message();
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

    await choose("commit-push-pr");
    await act(async () => action("commit-push-pr").props.onClick());

    expect(ipc.createBranch).toHaveBeenCalledWith(feature, "session-a");
    expect(ipc.commit).toHaveBeenCalledWith("session-a", "Fix workspace overview", false, "branch");
    expect(ipc.push).toHaveBeenCalledWith("session-a", "committed", "origin");
    expect(ipc.createPr).toHaveBeenCalledWith(
      "session-a",
      "origin",
      "main",
      "Fix workspace overview",
      "pushed",
    );
    expect(JSON.stringify(renderer.toJSON())).toContain("https://github.com/example/project/pull/7");
    expect(closed).not.toHaveBeenCalled();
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
