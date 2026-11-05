import { beforeEach, describe, expect, mock, test } from "bun:test";

/**
 * The bug this migration started from, driven through the real event path.
 *
 * A Code Dweller edit emitted `codeModeDiffApplied`, the transcript drew a diff
 * card, and the card's Keep/Undo state came from `appliedDiffs` — which only
 * refreshed when the filesystem watcher noticed the write the app had just made
 * itself. The card sat in the wrong state until that arrived.
 *
 * The fix is ownership, not timing: the event names the session whose workspace
 * changed, so that session refreshes its own ledger immediately. These cases go
 * through `ingestExecutionEvent`, the function the live subscription calls, so
 * they exercise decoding and routing rather than re-stating the intent.
 */
const appliedDiffFetches: string[] = [];
let appliedDiffReply: unknown[] = [];

const actualCodeModeIpc = await import("../ipc/codeMode");

mock.module("../ipc/codeMode", () => ({
  ...actualCodeModeIpc,
  codeModeAppliedDiffs: async (sessionId: string | null) => {
    appliedDiffFetches.push(sessionId ?? "null");
    return appliedDiffReply;
  },
}));

const { createCodeModeStore } = await import("./codeModeStore");
const { ingestExecutionEvent } = await import("./toolTimelineStore");

/** The shape the backend actually emits for an applied Code Dweller edit. */
function diffAppliedEvent(sessionId: string, path: string) {
  return {
    type: "codeWritten",
    codeModeEvent: "codeModeDiffApplied",
    sessionId,
    payload: { path, added: 3, removed: 1 },
  } as never;
}

describe("the real diff event refreshes only its owner", () => {
  beforeEach(() => {
    appliedDiffFetches.length = 0;
    appliedDiffReply = [];
  });

  test("an event for B refreshes B while A is also mounted", async () => {
    const a = createCodeModeStore("evt-a");
    const b = createCodeModeStore("evt-b");
    a.setState({ workspaceRoot: "E:/evt-a" });
    b.setState({ workspaceRoot: "E:/evt-b" });
    appliedDiffReply = [{ path: "b-file.ts", originalContent: "v1" }];

    // The live subscription's own entry point, with a real backend event.
    ingestExecutionEvent(diffAppliedEvent("evt-b", "b-file.ts"));
    await Promise.resolve();
    await Promise.resolve();

    // The backend fetch happened, and only for B.
    expect(appliedDiffFetches).toEqual(["evt-b"]);
    expect(b.getState().appliedDiffs.map((diff) => diff.path)).toEqual(["b-file.ts"]);
    // A was mounted throughout and is untouched.
    expect(a.getState().appliedDiffs).toEqual([]);
  });

  test("no codeModeTreeChanged event is required", async () => {
    const store = createCodeModeStore("evt-direct");
    store.setState({ workspaceRoot: "E:/direct" });
    appliedDiffReply = [{ path: "direct.ts", originalContent: "v1" }];

    ingestExecutionEvent(diffAppliedEvent("evt-direct", "direct.ts"));
    await Promise.resolve();
    await Promise.resolve();

    // Undo state is already correct with only the diff event delivered.
    expect(appliedDiffFetches).toEqual(["evt-direct"]);
    expect(store.getState().appliedDiffs.map((diff) => diff.path)).toEqual(["direct.ts"]);
  });

  test("an event for a session no surface owns refreshes nothing", async () => {
    const mounted = createCodeModeStore("evt-mounted");
    mounted.setState({ workspaceRoot: "E:/mounted", appliedDiffs: [{ path: "kept.ts" } as never] });

    ingestExecutionEvent(diffAppliedEvent("evt-not-open", "orphan.ts"));
    await Promise.resolve();
    await Promise.resolve();

    // The old lookup would have handed this to whatever was mounted.
    expect(appliedDiffFetches).toEqual([]);
    expect(mounted.getState().appliedDiffs.map((diff) => diff.path)).toEqual(["kept.ts"]);
  });

  test("the ledger comes from the backend, not the event payload", async () => {
    const store = createCodeModeStore("evt-collapse");
    store.setState({ workspaceRoot: "E:/collapse" });
    // The backend collapses repeat edits of one file to the earliest snapshot so
    // undo returns to the session's original version. The event describes a
    // single write and knows nothing about that collapse.
    appliedDiffReply = [{ path: "file.ts", originalContent: "v1" }];

    ingestExecutionEvent(diffAppliedEvent("evt-collapse", "file.ts"));
    await Promise.resolve();
    await Promise.resolve();
    ingestExecutionEvent(diffAppliedEvent("evt-collapse", "file.ts"));
    await Promise.resolve();
    await Promise.resolve();

    // Two writes, two fetches, and still one entry pinned to the first version —
    // which inserting the second event's payload would have overwritten.
    expect(appliedDiffFetches).toEqual(["evt-collapse", "evt-collapse"]);
    expect(store.getState().appliedDiffs).toHaveLength(1);
    expect(store.getState().appliedDiffs[0]).toMatchObject({ originalContent: "v1" });
  });

  test("an undo event refreshes its own session's ledger too", async () => {
    const store = createCodeModeStore("evt-undone");
    store.setState({ workspaceRoot: "E:/undone", appliedDiffs: [{ path: "gone.ts" } as never] });
    appliedDiffReply = [];

    ingestExecutionEvent({
      type: "codeWritten",
      codeModeEvent: "codeModeDiffUndone",
      sessionId: "evt-undone",
      payload: { path: "gone.ts" },
    } as never);
    await Promise.resolve();
    await Promise.resolve();

    expect(appliedDiffFetches).toEqual(["evt-undone"]);
    expect(store.getState().appliedDiffs).toEqual([]);
  });
});
