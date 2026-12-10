import { beforeEach, describe, expect, mock, test } from "bun:test";

/**
 * Loading one file's body must not throw the reader out of the view they are
 * reading.
 *
 * "View diff" used to issue a file-scoped request whose response *replaced*
 * `gitDiff` wholesale, so a four-file all-changes view collapsed to one file
 * and the header still claimed "All changes". Review scope and body-loading
 * state are different things; this pins that they stay different.
 */
const requests: Array<{ kind: string; path?: string; cursor: string | null }> = [];
let nextResponse: (request: { kind: string; path?: string }, cursor: string | null) => unknown = () => ({});

const actualCodeMode = await import("../ipc/codeMode");
const workspaceStatus = { currentBranch: "main", detached: false, hasChanges: true, stagedCount: 0, unstagedCount: 2, untrackedCount: 0, addedLines: 10, removedLines: 0 };
let nextStatusResponse: () => unknown = () => workspaceStatus;
let nextTreeBranch = "main";
let treeChanged: ((event: { payload: { sessionId: string } }) => void) | undefined;
mock.module("@tauri-apps/api/event", () => ({
  listen: async (_name: string, listener: typeof treeChanged) => {
    treeChanged = listener;
    return () => {};
  },
}));

mock.module("../ipc/codeMode", () => ({
  ...actualCodeMode,
  codeModeGetWorkspaceRoot: async () => ({ root: "E:/repo", dialogAvailable: false }),
  codeModeSetEditPolicy: async () => "ledger",
  codeModeWorkspaceTree: async () => ({ root: "E:/repo", branch: nextTreeBranch, files: [], directoryStats: [], aggregateAdded: 0, aggregateRemoved: 0 }),
  codeModePendingDiffs: async () => [],
  codeModeAppliedDiffs: async () => [],
  codeModeWorkspaceGitStatus: async () => nextStatusResponse(),
  codeModeWorkspaceGitBranches: async () => nextTreeBranch ? { current: "main", local: ["main"], remote: [] } : null,
  codeModeWorkspaceGitDiff: (
    request: { kind: string; path?: string },
    page: { cursor?: string | null } | undefined,
  ) => {
    const cursor = page?.cursor ?? null;
    requests.push({ kind: request.kind, path: request.path, cursor });
    return Promise.resolve(nextResponse(request, cursor));
  },
}));

const { createCodeModeStore } = await import("./codeModeStore");

function scopeResponse() {
  return {
    scopeKind: "all",
    path: null,
    diff: "",
    fileIndex: [
      { path: "A.ts", status: "modified", addedLines: 1, removedLines: 0, summary: "", bodyOmitted: false, contentAvailable: true, contentComplete: true },
      { path: "B.ts", status: "modified", addedLines: 9, removedLines: 0, summary: "", bodyOmitted: true, contentAvailable: false, contentComplete: false },
    ],
    returnedBytes: 0,
    complete: false,
  };
}

function indexedResponse(revision = "one") {
  const response = scopeResponse();
  return {
    ...response,
    headOid: "head-one",
    fileIndex: response.fileIndex.map((file) => ({
      ...file,
      identity: { sha256: file.path === "B.ts" ? revision : "a", byteLength: 12 },
    })),
  };
}

function bodyResponse(revision = "one", diff = "old-body") {
  return { ...indexedResponse(revision), scopeKind: "file", path: "B.ts", diff, complete: true, nextCursor: null };
}

function deletedIndexedResponse(headOid = "head-one") {
  const response = indexedResponse();
  return {
    ...response,
    headOid,
    fileIndex: response.fileIndex.map((file) => file.path === "B.ts"
      ? { ...file, status: "deleted", oldPath: "B.ts", newPath: null, addedLines: 0, removedLines: 9, identity: null }
      : file),
  };
}

function deletedBodyResponse(headOid = "head-one", diff = "old-body") {
  return {
    ...deletedIndexedResponse(headOid),
    scopeKind: "file",
    path: "B.ts",
    diff,
    complete: true,
    nextCursor: null,
  };
}

function deferred<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((done) => { resolve = done; });
  return { promise, resolve };
}

async function renderedStore(deleted = false) {
  const store = createCodeModeStore("body-refresh");
  store.setState({ workspaceRoot: "E:/repo" });
  nextResponse = (request) => request.kind === "file"
    ? (deleted ? deletedBodyResponse() : bodyResponse())
    : (deleted ? deletedIndexedResponse() : indexedResponse());
  await store.getState().loadGitDiffPage({ kind: "all" });
  await store.getState().loadGitFileBody("B.ts");
  requests.length = 0;
  return store;
}

describe("loading a file body in place", () => {
  beforeEach(() => {
    requests.length = 0;
    nextStatusResponse = () => workspaceStatus;
    nextTreeBranch = "main";
  });

  test("a changed file with an empty body is not cached as a successful load", async () => {
    const store = createCodeModeStore("empty-diff-body");
    store.setState({ workspaceRoot: "E:/repo" });
    nextResponse = () => scopeResponse();
    await store.getState().loadGitDiffPage({ kind: "all" });
    nextResponse = () => ({ scopeKind: "file", path: "B.ts", diff: "", fileIndex: [], complete: true });
    await store.getState().loadGitFileBody("B.ts");
    expect(store.getState().gitFileBodies["B.ts"].error).toContain("returned no patch");
    expect(store.getState().gitFileBodies["B.ts"].complete).toBe(false);
    nextResponse = () => bodyResponse("one", "+real change");
    await store.getState().loadGitFileBody("B.ts");
    expect(store.getState().gitFileBodies["B.ts"].pages).toEqual(["+real change"]);
    expect(store.getState().gitFileBodies["B.ts"].error).toBeNull();
  });

  test("leaves the scope response and its file index untouched", async () => {
    const store = createCodeModeStore();
    store.setState({ workspaceRoot: "E:/repo", sessionId: "sess-1" });
    nextResponse = () => scopeResponse();
    await store.getState().loadGitDiffPage({ kind: "all" });
    expect(store.getState().gitDiff?.fileIndex).toHaveLength(2);

    nextResponse = () => ({
      scopeKind: "file",
      path: "B.ts",
      diff: "diff --git a/B.ts b/B.ts\n--- a/B.ts\n+++ b/B.ts\n@@ -1,1 +1,2 @@\n one\n+two\n",
      fileIndex: [],
      returnedBytes: 80,
      complete: true,
    });
    await store.getState().loadGitFileBody("B.ts");

    // The scope is still "all changes", with both files still listed.
    expect(store.getState().gitDiff?.scopeKind).toBe("all");
    expect(store.getState().gitDiff?.fileIndex).toHaveLength(2);
    // …and B's body now lives beside it.
    expect(store.getState().gitFileBodies["B.ts"].pages).toHaveLength(1);
    expect(store.getState().gitFileBodies["B.ts"].complete).toBe(true);
    expect(store.getState().gitFileBodies["A.ts"]).toBeUndefined();
  });

  test("a continuation appends a page instead of restarting the file", async () => {
    const store = createCodeModeStore();
    store.setState({ workspaceRoot: "E:/repo", sessionId: "sess-1" });
    nextResponse = (_request, cursor) =>
      cursor === null
        ? { scopeKind: "file", path: "B.ts", diff: "page-one", fileIndex: [], returnedBytes: 8, complete: false, nextCursor: "v1:abc:80:1:1" }
        : { scopeKind: "file", path: "B.ts", diff: "page-two", fileIndex: [], returnedBytes: 8, complete: true };

    await store.getState().loadGitFileBody("B.ts");
    expect(store.getState().gitFileBodies["B.ts"].nextCursor).toBe("v1:abc:80:1:1");

    await store.getState().loadGitFileBody("B.ts", "v1:abc:80:1:1");
    expect(store.getState().gitFileBodies["B.ts"].pages).toEqual(["page-one", "page-two"]);
    expect(store.getState().gitFileBodies["B.ts"].complete).toBe(true);
    expect(requests.map((entry) => entry.cursor)).toEqual([null, "v1:abc:80:1:1"]);
  });

  test("continues a file-scoped response from its already loaded first page", async () => {
    const store = createCodeModeStore();
    store.setState({ workspaceRoot: "E:/repo", sessionId: "sess-1" });
    nextResponse = (_request, cursor) =>
      cursor === null
        ? { scopeKind: "file", path: "B.ts", diff: "first-page", fileIndex: [], returnedBytes: 10, complete: false, nextCursor: "v1:hash:10:1:1" }
        : { scopeKind: "file", path: "B.ts", diff: "second-page", fileIndex: [], returnedBytes: 11, complete: true };

    await store.getState().loadGitDiffPage({ kind: "file", path: "B.ts" });
    await store.getState().loadGitFileBody("B.ts", "v1:hash:10:1:1");

    expect(store.getState().gitFileBodies["B.ts"].pages).toEqual(["first-page", "second-page"]);
    expect(requests.map((entry) => entry.cursor)).toEqual([null, "v1:hash:10:1:1"]);
  });

  test("rejects a continuation without its first page", async () => {
    const store = createCodeModeStore();
    store.setState({ workspaceRoot: "E:/repo", sessionId: "sess-1" });
    await store.getState().loadGitFileBody("B.ts", "stale-cursor");

    expect(requests).toEqual([]);
    expect(store.getState().gitFileBodies["B.ts"]?.error).toContain("Reload the diff");
  });

  test("a new scope load drops bodies whose cursors belong to the old state", async () => {
    const store = createCodeModeStore();
    store.setState({ workspaceRoot: "E:/repo", sessionId: "sess-1" });
    nextResponse = () => ({ scopeKind: "file", path: "B.ts", diff: "body", fileIndex: [], returnedBytes: 4, complete: true });
    await store.getState().loadGitFileBody("B.ts");
    expect(store.getState().gitFileBodies["B.ts"]).toBeDefined();

    nextResponse = () => scopeResponse();
    await store.getState().loadGitDiffPage({ kind: "all" });

    expect(store.getState().gitFileBodies).toEqual({});
  });

  test("a failed body load reports the error without disturbing the scope", async () => {
    const store = createCodeModeStore();
    store.setState({ workspaceRoot: "E:/repo", sessionId: "sess-1" });
    nextResponse = () => scopeResponse();
    await store.getState().loadGitDiffPage({ kind: "all" });

    nextResponse = () => {
      throw new Error("the file changed since this diff page was requested; reload the diff");
    };
    await store.getState().loadGitFileBody("B.ts");

    expect(store.getState().gitFileBodies["B.ts"].error).toContain("changed since");
    expect(store.getState().gitFileBodies["B.ts"].loading).toBe(false);
    expect(store.getState().gitDiff?.fileIndex).toHaveLength(2);
  });

  test("same-scope refresh retains rendered pages in flight and after unchanged identity arrives", async () => {
    const store = await renderedStore();
    const cached = store.getState().gitFileBodies["B.ts"];
    const reply = deferred<ReturnType<typeof indexedResponse>>();
    nextResponse = () => reply.promise;
    const refresh = store.getState().loadGitDiffPage({ kind: "all" });
    expect(store.getState().gitFileBodies["B.ts"]).toBe(cached);
    expect(store.getState().gitDiffLoading).toBe(true);
    reply.resolve(indexedResponse());
    await refresh;
    expect(store.getState().gitFileBodies["B.ts"]).toBe(cached);
    expect(requests.map((request) => request.kind)).toEqual(["all"]);
  });

  test("changed identity retains the old body until replacement atomically arrives", async () => {
    const store = await renderedStore();
    const reply = deferred<ReturnType<typeof bodyResponse>>();
    nextResponse = (request) => request.kind === "file" ? reply.promise : indexedResponse("two");
    await store.getState().loadGitDiffPage({ kind: "all" });
    expect(store.getState().gitFileBodies["B.ts"].pages).toEqual(["old-body"]);
    expect(store.getState().gitFileBodies["B.ts"].loading).toBe(true);
    await store.getState().loadGitDiffPage({ kind: "all" });
    expect(requests.filter((request) => request.kind === "file")).toHaveLength(1);
    reply.resolve(bodyResponse("two", "new-body"));
    await reply.promise;
    expect(store.getState().gitFileBodies["B.ts"].pages).toEqual(["new-body"]);
    expect(store.getState().gitFileBodies["B.ts"].loading).toBe(false);
    nextResponse = () => indexedResponse("two");
    await store.getState().loadGitDiffPage({ kind: "all" });
    expect(requests.filter((request) => request.kind === "file")).toHaveLength(1);
  });

  test.each([false, true])("a HEAD-only change refreshes the body (deleted=%p)", async (deleted) => {
    const store = await renderedStore(deleted);
    const reply = deferred<ReturnType<typeof deletedBodyResponse> | ReturnType<typeof bodyResponse>>();
    nextResponse = (request) => request.kind === "file" ? reply.promise
      : deleted ? deletedIndexedResponse("head-two") : { ...indexedResponse(), headOid: "head-two" };
    await store.getState().loadGitDiffPage({ kind: "all" });
    expect(store.getState().gitFileBodies["B.ts"].pages).toEqual(["old-body"]);
    expect(store.getState().gitFileBodies["B.ts"].loading).toBe(true);
    reply.resolve(deleted ? deletedBodyResponse("head-two", "new-baseline-body")
      : { ...bodyResponse("one", "new-baseline-body"), headOid: "head-two" });
    await reply.promise;
    expect(store.getState().gitFileBodies["B.ts"].pages).toEqual(["new-baseline-body"]);
  });

  test("removed files drop their cached body and cannot be resurrected by a late body reply", async () => {
    const store = await renderedStore();
    const reply = deferred<ReturnType<typeof bodyResponse>>();
    nextResponse = (request) => request.kind === "file" ? reply.promise : indexedResponse("two");
    await store.getState().loadGitDiffPage({ kind: "all" });
    nextResponse = () => ({ ...indexedResponse(), fileIndex: [] });
    await store.getState().loadGitDiffPage({ kind: "all" });
    expect(store.getState().gitFileBodies).toEqual({});
    reply.resolve(bodyResponse("two"));
    await reply.promise;
    expect(store.getState().gitFileBodies).toEqual({});
  });

  test("out-of-order body and scope replies cannot overwrite the latest revision", async () => {
    const store = await renderedStore();
    const olderBody = deferred<ReturnType<typeof bodyResponse>>();
    const newerBody = deferred<ReturnType<typeof bodyResponse>>();
    nextResponse = (request) => request.kind === "file" ? olderBody.promise : indexedResponse("two");
    await store.getState().loadGitDiffPage({ kind: "all" });
    const olderScope = deferred<ReturnType<typeof indexedResponse>>();
    nextResponse = () => olderScope.promise;
    const olderRefresh = store.getState().loadGitDiffPage({ kind: "all" });
    nextResponse = (request) => request.kind === "file" ? newerBody.promise : indexedResponse("three");
    await store.getState().loadGitDiffPage({ kind: "all" });
    newerBody.resolve(bodyResponse("three", "latest-body"));
    await newerBody.promise;
    olderBody.resolve(bodyResponse("two", "obsolete-body"));
    olderScope.resolve(indexedResponse("two"));
    await Promise.all([olderBody.promise, olderRefresh]);
    expect(store.getState().gitFileBodies["B.ts"].pages).toEqual(["latest-body"]);
    expect(store.getState().gitDiff?.fileIndex?.[1].identity?.sha256).toBe("three");
  });

  test("a refresh error preserves the rendered body and exposes the error", async () => {
    const store = await renderedStore();
    nextResponse = (request) => {
      if (request.kind === "file") throw new Error("body fetch failed");
      return indexedResponse("two");
    };
    await store.getState().loadGitDiffPage({ kind: "all" });
    expect(store.getState().gitFileBodies["B.ts"].pages).toEqual(["old-body"]);
    expect(store.getState().gitFileBodies["B.ts"].error).toBe("body fetch failed");
  });

  test("a non-deleted file with missing identity stays unknown across refreshes", async () => {
    const store = await renderedStore();
    const unknownScope = { ...scopeResponse(), headOid: "head-one" };
    nextResponse = (request) => request.kind === "file"
      ? { ...bodyResponse(), fileIndex: unknownScope.fileIndex, headOid: "head-one", diff: "unknown-identity-body" }
      : unknownScope;
    await store.getState().loadGitDiffPage({ kind: "all" });
    await Promise.resolve();
    expect(requests.filter((request) => request.kind === "file")).toHaveLength(1);
    expect(store.getState().gitFileBodies["B.ts"].sourceIdentity).toBeNull();
    await store.getState().loadGitDiffPage({ kind: "all" });
    await Promise.resolve();
    expect(requests.filter((request) => request.kind === "file")).toHaveLength(2);
    expect(store.getState().gitFileBodies["B.ts"].pages).toEqual(["unknown-identity-body"]);
  });

  test("inline rendered bodies survive becoming omitted and refresh from the new identity", async () => {
    const store = createCodeModeStore("inline-refresh");
    store.setState({ workspaceRoot: "E:/repo" });
    const inlineDiff = "diff --git a/B.ts b/B.ts\n--- a/B.ts\n+++ b/B.ts\n@@ -1,1 +1,2 @@\n one\n+two\n";
    nextResponse = () => ({
      ...indexedResponse(), diff: inlineDiff,
      fileIndex: indexedResponse().fileIndex.map((file) => ({ ...file, contentAvailable: true, contentComplete: true, bodyOmitted: false })),
    });
    await store.getState().loadGitDiffPage({ kind: "all" });
    const pages = store.getState().gitFileBodies["B.ts"].pages;
    expect(pages[0]).toContain("+two");
    nextResponse = () => indexedResponse();
    await store.getState().loadGitDiffPage({ kind: "all" });
    expect(store.getState().gitFileBodies["B.ts"].pages).toBe(pages);
    const reply = deferred<ReturnType<typeof bodyResponse>>();
    nextResponse = (request) => request.kind === "file" ? reply.promise : indexedResponse("two");
    await store.getState().loadGitDiffPage({ kind: "all" });
    expect(store.getState().gitFileBodies["B.ts"].pages).toBe(pages);
    expect(store.getState().gitFileBodies["B.ts"].loading).toBe(true);
    reply.resolve(bodyResponse("two", "new-inline-body"));
    await reply.promise;
    expect(store.getState().gitFileBodies["B.ts"].pages).toEqual(["new-inline-body"]);
  });

  test("changed identities invalidate continuation cursors without dropping rendered pages", async () => {
    const store = await renderedStore();
    nextResponse = () => ({ ...bodyResponse(), complete: false, nextCursor: "old-cursor" });
    await store.getState().loadGitFileBody("B.ts");
    const replacement = deferred<ReturnType<typeof bodyResponse>>();
    nextResponse = (request) => request.kind === "file" ? replacement.promise : indexedResponse("two");
    await store.getState().loadGitDiffPage({ kind: "all" });
    expect(store.getState().gitFileBodies["B.ts"].nextCursor).toBeNull();
    await store.getState().loadGitFileBody("B.ts", "old-cursor");
    expect(requests.filter((request) => request.cursor === "old-cursor")).toHaveLength(0);
    expect(store.getState().gitFileBodies["B.ts"].pages).toEqual(["old-body"]);
    replacement.resolve(bodyResponse("two", "replacement"));
    await replacement.promise;
    expect(store.getState().gitFileBodies["B.ts"].pages).toEqual(["replacement"]);
  });

  test("a body response for a different identity reports an error and keeps the last body", async () => {
    const store = await renderedStore();
    nextResponse = (request) => request.kind === "file" ? bodyResponse("three", "wrong-body") : indexedResponse("two");
    await store.getState().loadGitDiffPage({ kind: "all" });
    await Promise.resolve();
    expect(store.getState().gitFileBodies["B.ts"].pages).toEqual(["old-body"]);
    expect(store.getState().gitFileBodies["B.ts"].error).toContain("File changed while loading");
  });

  test("a replacement with no authoritative identity cannot overwrite an identified body", async () => {
    const store = await renderedStore();
    nextResponse = (request) => request.kind === "file" ? { ...bodyResponse(), fileIndex: [] } : indexedResponse("two");
    await store.getState().loadGitDiffPage({ kind: "all" });
    await Promise.resolve();
    expect(store.getState().gitFileBodies["B.ts"].pages).toEqual(["old-body"]);
    expect(store.getState().gitFileBodies["B.ts"].error).toContain("File changed while loading");
  });

  test("changing scope cancels body requests from the previous scope", async () => {
    const store = await renderedStore();
    const reply = deferred<ReturnType<typeof bodyResponse>>();
    nextResponse = () => reply.promise;
    const body = store.getState().loadGitFileBody("B.ts");
    nextResponse = () => ({ ...indexedResponse(), scopeKind: "folder", path: "src", fileIndex: [] });
    await store.getState().loadGitDiffPage({ kind: "folder", path: "src" });
    reply.resolve(bodyResponse());
    await body;
    expect(store.getState().gitFileBodies).toEqual({});
  });

  test("Git execution events reconcile cached bodies and supersede older refresh responses", async () => {
    const store = await renderedStore();
    const oldScope = deferred<ReturnType<typeof indexedResponse>>();
    nextResponse = () => oldScope.promise;
    const refresh = store.getState().loadGitDiffPage({ kind: "all" });
    const replacement = deferred<ReturnType<typeof bodyResponse>>();
    nextResponse = () => replacement.promise;
    store.getState().recordObservedRead({
      type: "codeWritten", sessionId: "body-refresh", codeModeEvent: "codeModeGitDiff",
      payload: { gitDiff: indexedResponse("two") },
    });
    expect(store.getState().gitFileBodies["B.ts"].pages).toEqual(["old-body"]);
    expect(store.getState().gitFileBodies["B.ts"].loading).toBe(true);
    replacement.resolve(bodyResponse("two", "event-body"));
    oldScope.resolve(indexedResponse());
    await Promise.all([replacement.promise, refresh]);
    expect(store.getState().gitFileBodies["B.ts"].pages).toEqual(["event-body"]);
    expect(store.getState().gitDiff?.fileIndex?.[1].identity?.sha256).toBe("two");
  });

  test.each([false, true])("repeated watcher refreshes preserve unchanged bodies and Workspace totals (deleted=%p)", async (deleted) => {
    const store = await renderedStore(deleted);
    await store.getState().loadWorkspace();
    const cached = store.getState().gitFileBodies["B.ts"];
    const status = store.getState().gitStatus;
    expect(store.getState().gitDiff?.fileIndex?.find((file) => file.path === "B.ts")?.status).toBe(deleted ? "deleted" : "modified");
    expect(status?.addedLines).toBe(10);
    const observed: string[][] = [];
    const unsubscribe = store.subscribe((state) => {
      observed.push(state.gitFileBodies["B.ts"]?.pages ?? []);
      expect(state.gitStatus?.addedLines).toBe(10);
      expect(state.gitStatus?.removedLines).toBe(0);
    });
    requests.length = 0;
    for (let i = 0; i < 3; i++) {
      treeChanged!({ payload: { sessionId: "body-refresh" } });
      treeChanged!({ payload: { sessionId: "body-refresh" } });
      await Bun.sleep(230);
    }
    unsubscribe();
    expect(requests.map((request) => request.kind)).toEqual(["all", "all", "all"]);
    expect(requests.filter((request) => request.kind === "file")).toHaveLength(0);
    expect(observed.length).toBeGreaterThan(0);
    expect(observed.every((pages) => pages[0] === "old-body")).toBe(true);
    expect(store.getState().gitFileBodies["B.ts"]).toBe(cached);
  });

  test("same-root status refresh keeps the previous +/- totals until its response arrives", async () => {
    const store = await renderedStore();
    await store.getState().refreshGitStatus();
    const previous = store.getState().gitStatus;
    const reply = deferred<typeof workspaceStatus>();
    nextStatusResponse = () => reply.promise;
    const refresh = store.getState().refreshGitStatus();
    expect(store.getState().gitStatus).toBe(previous);
    expect(store.getState().gitStatus?.addedLines).toBe(10);
    expect(store.getState().gitStatus?.removedLines).toBe(0);
    reply.resolve({ ...workspaceStatus, addedLines: 12, removedLines: 3 });
    await refresh;
    expect(store.getState().gitStatus?.addedLines).toBe(12);
    expect(store.getState().gitStatus?.removedLines).toBe(3);
  });

  test("a watcher arriving during a status read finishes with fresh totals", async () => {
    const store = await renderedStore();
    await store.getState().refresh();
    const reply = deferred<typeof workspaceStatus>();
    const statusReached = deferred<void>();
    let reads = 0;
    nextStatusResponse = () => ++reads === 1 ? reply.promise : { ...workspaceStatus, addedLines: 25 };
    const readStatus = store.getState().refreshGitStatus;
    store.setState({ refreshGitStatus: (...args) => { statusReached.resolve(); return readStatus(...args); } });
    const initial = readStatus();
    await Promise.resolve();
    const watcher = store.getState().refresh();
    await statusReached.promise;
    reply.resolve(workspaceStatus);
    await Promise.all([initial, watcher]);
    expect(store.getState().gitStatus?.addedLines).toBe(25);
  });

  test("a status reply for a previous project cannot overwrite the new project", async () => {
    const store = await renderedStore();
    const reply = deferred<typeof workspaceStatus>();
    nextStatusResponse = () => reply.promise;
    const refresh = store.getState().refreshGitStatus();
    await Promise.resolve();
    store.setState({ workspaceRoot: "E:/other", gitStatus: { ...workspaceStatus, currentBranch: "other" } });
    reply.resolve(workspaceStatus);
    await refresh;
    expect(store.getState().gitStatus?.currentBranch).toBe("other");
  });

  test("an ordinary folder has no Git errors and activates Git after repository creation", async () => {
    const store = createCodeModeStore("ordinary-folder");
    store.setState({ workspaceRoot: "E:/repo" });
    nextTreeBranch = "";
    nextStatusResponse = () => null;
    nextResponse = () => scopeResponse();
    await store.getState().refresh();
    expect(store.getState().tree?.branch).toBe("");
    expect(store.getState().gitStatus).toBeNull();
    expect(store.getState().gitStatusError).toBeNull();
    expect(store.getState().gitBranchError).toBeNull();
    expect(store.getState().gitDiffError).toBeNull();
    expect(requests).toHaveLength(0);

    nextTreeBranch = "main";
    nextStatusResponse = () => workspaceStatus;
    await store.getState().refresh();
    expect(store.getState().tree?.branch).toBe("main");
    expect(store.getState().gitStatus?.currentBranch).toBe("main");
    expect(store.getState().gitBranches?.current).toBe("main");
    expect(requests).toHaveLength(1);
  });
});
