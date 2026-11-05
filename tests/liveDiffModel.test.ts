import { describe, expect, test } from "bun:test";
import type { PendingDiff, WorkspaceGitDiff } from "../src/ipc/codeMode";
import { buildLiveDiffRenderState } from "../src/lib/liveDiffModel";

function pending(path: string): PendingDiff {
  return {
    path,
    oldContent: "one\nold\n",
    newContent: "one\nnew\n",
    added: 1,
    removed: 1,
    registeredAt: "2026-06-10T00:00:00Z",
  };
}

function gitDiff(scopeKind: WorkspaceGitDiff["scopeKind"], path: string | null): WorkspaceGitDiff {
  return {
    scopeKind,
    path,
    diff: [
      "diff --git a/src/App.tsx b/src/App.tsx",
      "--- a/src/App.tsx",
      "+++ b/src/App.tsx",
      "@@ -1 +1 @@",
      "-old",
      "+new",
    ].join("\n"),
  };
}

describe("buildLiveDiffRenderState", () => {
  test("renders git diff body for a selected file when no pending diff exists there", () => {
    const state = buildLiveDiffRenderState({
      pendingDiffs: [],
      scope: { kind: "file", path: "src/App.tsx" },
      gitDiff: gitDiff("file", "src/App.tsx"),
      gitDiffLoading: false,
      gitDiffError: null,
    });

    expect(state.kind).toBe("git");
    expect(state.kind === "git" && state.lines.map((line) => line.type)).toContain("add");
    expect(state.kind === "git" && state.files.map((file) => file.path)).toEqual(["src/App.tsx"]);
    expect(state.kind === "git" && state.scopeLabel).toBe("src/App.tsx");
  });

  test("renders git diff body for selected folders and the project root", () => {
    const folderState = buildLiveDiffRenderState({
      pendingDiffs: [],
      scope: { kind: "folder", path: "src" },
      gitDiff: gitDiff("folder", "src"),
      gitDiffLoading: false,
      gitDiffError: null,
    });
    const rootState = buildLiveDiffRenderState({
      pendingDiffs: [],
      scope: null,
      gitDiff: gitDiff("all", null),
      gitDiffLoading: false,
      gitDiffError: null,
    });

    expect(folderState.kind).toBe("git");
    expect(folderState.kind === "git" && folderState.scopeLabel).toBe("src/");
    expect(rootState.kind).toBe("git");
    expect(rootState.kind === "git" && rootState.scopeLabel).toBe("All changes");
  });

  test("renders a user-facing empty state when git has no diff body", () => {
    const state = buildLiveDiffRenderState({
      pendingDiffs: [],
      scope: { kind: "folder", path: "src" },
      gitDiff: { scopeKind: "folder", path: "src", diff: "" },
      gitDiffLoading: false,
      gitDiffError: null,
    });

    expect(state).toEqual({
      kind: "empty",
      message: "No pending or git changes in src/.",
    });
  });

  test("keeps pending agent diffs ahead of git working-tree diffs for the selected scope", () => {
    const state = buildLiveDiffRenderState({
      pendingDiffs: [pending("src/App.tsx")],
      scope: { kind: "folder", path: "src" },
      gitDiff: gitDiff("folder", "src"),
      gitDiffLoading: false,
      gitDiffError: null,
    });

    expect(state.kind).toBe("pending");
    expect(state.kind === "pending" && state.scopedDiffs.map((diff) => diff.path)).toEqual(["src/App.tsx"]);
  });

  test("keeps the last valid git snapshot visible while a refresh is in flight or reports an error", () => {
    const refreshing = buildLiveDiffRenderState({
      pendingDiffs: [],
      scope: null,
      gitDiff: gitDiff("all", null),
      gitDiffLoading: true,
      gitDiffError: null,
    });
    const failedRefresh = buildLiveDiffRenderState({
      pendingDiffs: [],
      scope: null,
      gitDiff: gitDiff("all", null),
      gitDiffLoading: false,
      gitDiffError: "refresh failed",
    });

    expect(refreshing.kind).toBe("git");
    expect(refreshing.kind === "git" && refreshing.refreshing).toBe(true);
    expect(failedRefresh.kind).toBe("git");
  });
  // The empty scope needs the same treatment the populated one gets above:
  // once a scope has answered, a re-poll must not flip the message back to
  // "Loading". The workspace watcher fires on any build output or git
  // operation, so this reads as a flicker rather than a single flash.
  test("an already-loaded empty scope stays empty while a refresh is in flight", () => {
    const empty: WorkspaceGitDiff = { scopeKind: "all", path: null, diff: "" };
    const refreshing = buildLiveDiffRenderState({
      pendingDiffs: [],
      scope: null,
      gitDiff: empty,
      gitDiffLoading: true,
      gitDiffError: null,
    });

    expect(refreshing.kind).toBe("empty");
    expect(refreshing.kind === "empty" && refreshing.message).toBe(
      "No pending or git changes in All changes.",
    );
  });

  test("still reports loading when nothing is known for the scope yet", () => {
    // A genuine first load, and a scope switch (the store drops the previous
    // result when it belongs to a different scope) must both still say so.
    const firstLoad = buildLiveDiffRenderState({
      pendingDiffs: [],
      scope: null,
      gitDiff: null,
      gitDiffLoading: true,
      gitDiffError: null,
    });

    expect(firstLoad.kind).toBe("loading");
  });

  test("keeps a large-file index visible without pretending its body was loaded", () => {
    const state = buildLiveDiffRenderState({
      pendingDiffs: [],
      scope: null,
      gitDiff: {
        scopeKind: "all",
        path: null,
        diff: "",
        fileIndex: [{
          path: "large.json",
          status: "added",
          addedLines: 100_000,
          removedLines: 0,
          sizeBytes: 100_000,
          diffBytes: null,
          summary: "added file: 100000 bytes; +100000 -0 lines. Exact diff text is available through file-scoped bounded pages.",
          bodyOmitted: true,
          contentAvailable: false,
          contentComplete: false,
        }],
        complete: false,
        returnedBytes: 0,
      },
      gitDiffLoading: false,
      gitDiffError: null,
    });

    expect(state.kind).toBe("git");
    expect(state.kind === "git" && state.complete).toBe(false);
    expect(state.kind === "git" && state.files[0]).toMatchObject({
      path: "large.json",
      bodyOmitted: true,
      contentAvailable: false,
    });
  });
});
