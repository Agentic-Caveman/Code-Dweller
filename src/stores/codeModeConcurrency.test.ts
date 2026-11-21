import { beforeEach, describe, expect, mock, test } from "bun:test";

/**
 * Two sessions using Code Mode at the same time must not invalidate each other.
 *
 * `gitDiffRequestSequence` used to be a module global, so session B starting a
 * git diff bumped the counter session A was comparing its own reply against.
 * A's completed result was then discarded as stale and its Live Diff stayed
 * empty — a race that only appeared when two surfaces were actually in use.
 */
const gitDiffCalls: string[] = [];
const resolvers = new Map<string, (value: unknown) => void>();

const actualCodeMode = await import("../ipc/codeMode");

mock.module("../ipc/codeMode", () => ({
  ...actualCodeMode,
  codeModeWorkspaceGitDiff: (_request: unknown, _page: unknown, sessionId: string | null) => {
    gitDiffCalls.push(sessionId ?? "null");
    return new Promise((resolve) => {
      resolvers.set(sessionId ?? "null", resolve as (value: unknown) => void);
    });
  },
  codeModeAppliedDiffs: async () => [],
}));

const { createCodeModeStore } = await import("./codeModeStore");

function completeFor(sessionId: string, scopeKind: string) {
  const resolve = resolvers.get(sessionId);
  if (!resolve) throw new Error(`no in-flight git diff for ${sessionId}`);
  resolve({ scopeKind, path: null, files: [`${sessionId}.ts`], truncated: false });
  resolvers.delete(sessionId);
}

describe("concurrent Code Mode git diffs stay independent", () => {
  beforeEach(() => {
    gitDiffCalls.length = 0;
    resolvers.clear();
  });

  test("A and B both accept their own result when interleaved", async () => {
    const a = createCodeModeStore("gd-a");
    const b = createCodeModeStore("gd-b");
    a.setState({ workspaceRoot: "E:/gd-a" });
    b.setState({ workspaceRoot: "E:/gd-b" });

    // A starts, then B starts — the interleaving that used to poison A.
    const aDone = a.getState().loadGitDiffPage({ kind: "all" });
    const bDone = b.getState().loadGitDiffPage({ kind: "all" });
    expect(gitDiffCalls).toEqual(["gd-a", "gd-b"]);

    completeFor("gd-a", "all");
    await aDone;
    completeFor("gd-b", "all");
    await bDone;

    expect(a.getState().gitDiff?.files).toEqual(["gd-a.ts"]);
    expect(b.getState().gitDiff?.files).toEqual(["gd-b.ts"]);
    expect(a.getState().gitDiffLoading).toBe(false);
    expect(b.getState().gitDiffLoading).toBe(false);
  });

  test("each instance counts its own requests", async () => {
    const a = createCodeModeStore("gd-seq-a");
    const b = createCodeModeStore("gd-seq-b");
    a.setState({ workspaceRoot: "E:/a" });
    b.setState({ workspaceRoot: "E:/b" });

    const aDone = a.getState().loadGitDiffPage({ kind: "all" });
    expect(a.getState().gitDiffRequestSequence).toBe(1);
    // B's request must leave A's counter alone.
    const bDone = b.getState().loadGitDiffPage({ kind: "all" });
    expect(a.getState().gitDiffRequestSequence).toBe(1);
    expect(b.getState().gitDiffRequestSequence).toBe(1);

    completeFor("gd-seq-a", "all");
    completeFor("gd-seq-b", "all");
    await Promise.all([aDone, bDone]);

    expect(a.getState().gitDiff?.files).toEqual(["gd-seq-a.ts"]);
    expect(b.getState().gitDiff?.files).toEqual(["gd-seq-b.ts"]);
  });

  test("a session's own newer request still supersedes its older one", async () => {
    const a = createCodeModeStore("gd-super");
    a.setState({ workspaceRoot: "E:/super" });

    const first = a.getState().loadGitDiffPage({ kind: "all" });
    const finishFirst = resolvers.get("gd-super")!;
    const second = a.getState().loadGitDiffPage({ kind: "all" });
    expect(a.getState().gitDiffRequestSequence).toBe(2);

    completeFor("gd-super", "all");
    await second;
    finishFirst({ scopeKind: "all", path: null, files: ["obsolete.ts"], diff: "", fileIndex: [], complete: true });
    await first;

    expect(a.getState().gitDiff?.files).toEqual(["gd-super.ts"]);
  });

  test("switching the selected diff view rejects a late response from the previous view", async () => {
    const a = createCodeModeStore("gd-views");
    a.setState({ workspaceRoot: "E:/views" });
    const first = a.getState().loadGitDiffPage({ kind: "all" });
    const finishFirst = resolvers.get("gd-views")!;
    a.getState().setDiffView("staged");
    expect(a.getState().diffView).toBe("staged");
    expect(a.getState().gitDiff).toBeNull();
    const finishStaged = resolvers.get("gd-views")!;
    finishStaged({
      scopeKind: "all", view: "staged", path: null, files: ["staged.ts"],
      diff: "", fileIndex: [], complete: true,
    });
    await Promise.resolve();
    await Promise.resolve();
    finishFirst({
      scopeKind: "all", view: "uncommitted", path: null, files: ["old.ts"],
      diff: "", fileIndex: [], complete: true,
    });
    await first;
    expect(a.getState().gitDiff?.view).toBe("staged");
    expect(a.getState().gitDiff?.files).toEqual(["staged.ts"]);
  });
});
