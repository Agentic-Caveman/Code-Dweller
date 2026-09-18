import { beforeEach, describe, expect, test } from "bun:test";
import {
  allChatHistoryStores,
  createChatHistoryStore,
  findChatHistoryStore,
  registerChatHistoryStore,
} from "./chatHistoryStore";
import {
  codeModeStoreForSessionId,
  createCodeModeStore,
  findCodeModeStore,
  forgetCodeModeSession,
} from "./codeModeStore";
import { usePermissionStore, permissionRequestsForSession } from "./permissionStore";
import { planProjectionForSession, usePlanArtifactStore } from "./planArtifactStore";
import { useViewportSessionEventStore, viewportEventsForSession } from "./viewportSessionEventStore";
import { sessionUiSnapshotForSession, useSessionUiStore } from "./sessionUiStore";
import { useSurfaceFocusStore } from "./surfaceFocusStore";

/**
 * These prove isolation, not reachability.
 *
 * Every case sets up two sessions and asserts that touching one leaves the
 * other unchanged. A test that only checked "A returns something" passed
 * throughout the era this migration ends, because the lookup answered every
 * question with the same store.
 */
describe("one session, one store", () => {
  test("two surfaces hold different chat state at the same time", () => {
    const a = createChatHistoryStore();
    const b = createChatHistoryStore();
    a.setState({ sessionId: "sess-a", sessionTitle: "A" });
    b.setState({ sessionId: "sess-b", sessionTitle: "B" });

    expect(a.getState().sessionTitle).toBe("A");
    expect(b.getState().sessionTitle).toBe("B");
    expect(a.getState().sessionId).not.toBe(b.getState().sessionId);
  });

  test("different surfaces resolve different store instances", () => {
    const a = createChatHistoryStore();
    const b = createChatHistoryStore();
    registerChatHistoryStore(a, "sess-resolve-a");
    registerChatHistoryStore(b, "sess-resolve-b");

    expect(findChatHistoryStore("sess-resolve-a")).toBe(a);
    expect(findChatHistoryStore("sess-resolve-b")).toBe(b);
    expect(findChatHistoryStore("sess-resolve-a")).not.toBe(findChatHistoryStore("sess-resolve-b"));
  });

  test("an unknown session resolves to nothing, never to another session store", () => {
    const a = createChatHistoryStore();
    registerChatHistoryStore(a, "sess-known");

    expect(findChatHistoryStore("sess-never-opened")).toBeNull();
    expect(findChatHistoryStore(null)).toBeNull();
    // The specific regression: the old lookup returned a module-scope store, so
    // a caller asking about an unopened session was handed a real one. There is
    // no module-scope store left to hand out.
    expect(findChatHistoryStore("sess-never-opened")).toBeNull();
  });

  test("every store is one instance among many, with none privileged", () => {
    const a = createChatHistoryStore();
    registerChatHistoryStore(a, "sess-plain");
    expect(allChatHistoryStores()).toContain(a);
    expect(findChatHistoryStore("sess-plain")).toBe(a);
  });
});

describe("Code Mode is owned by a session surface", () => {
  test("two sessions can hold different workspace roots", () => {
    const a = createCodeModeStore("cm-a");
    const b = createCodeModeStore("cm-b");
    a.setState({ workspaceRoot: "E:/project-a" });
    b.setState({ workspaceRoot: "E:/project-b" });

    expect(a.getState().workspaceRoot).toBe("E:/project-a");
    expect(b.getState().workspaceRoot).toBe("E:/project-b");
  });

  test("Code Mode state for A cannot appear in B", () => {
    const a = createCodeModeStore("cm-iso-a");
    const b = createCodeModeStore("cm-iso-b");
    a.setState({
      pendingDiffs: [{ path: "a.ts" } as never],
      observedReads: { "a.ts": { path: "a.ts" } as never },
    });

    expect(b.getState().tree).toBeNull();
    expect(b.getState().pendingDiffs).toEqual([]);
    expect(b.getState().observedReads).toEqual({});
  });

  test("applied diffs and their Undo state do not leak between sessions", () => {
    const a = createCodeModeStore("cm-undo-a");
    const b = createCodeModeStore("cm-undo-b");
    a.setState({ appliedDiffs: [{ path: "only-in-a.ts" } as never] });

    expect(a.getState().appliedDiffs.map((diff) => diff.path)).toEqual(["only-in-a.ts"]);
    expect(b.getState().appliedDiffs).toEqual([]);
  });

  test("an unknown session Code Mode resolves to nothing", () => {
    createCodeModeStore("cm-registered");
    expect(findCodeModeStore("cm-not-open")).toBeNull();
    expect(findCodeModeStore(null)).toBeNull();
  });

  test("a session keeps its Code Mode store when a surface moves off it", () => {
    // Re-pointing a surface used to repoint its Code Mode container, which
    // discarded the old session's workspace. The store belongs to the session,
    // so moving a surface just renders a different one.
    const a = codeModeStoreForSessionId("cm-move-a");
    a.setState({ workspaceRoot: "E:/a", appliedDiffs: [{ path: "a.ts" } as never] });
    const b = codeModeStoreForSessionId("cm-move-b");

    expect(a).not.toBe(b);
    expect(a.getState().workspaceRoot).toBe("E:/a");
    expect(a.getState().appliedDiffs.map((diff) => diff.path)).toEqual(["a.ts"]);
    expect(b.getState().workspaceRoot).toBeNull();
    expect(findCodeModeStore("cm-move-a")).toBe(a);
    expect(findCodeModeStore("cm-move-b")).toBe(b);
  });

  test("two surfaces showing one session share that session's Code Mode store", () => {
    const first = codeModeStoreForSessionId("cm-shared");
    const second = codeModeStoreForSessionId("cm-shared");
    expect(second).toBe(first);
    expect(findCodeModeStore("cm-shared")).toBe(first);
  });

  test("forgetting a session drops only its own registration", () => {
    const keep = codeModeStoreForSessionId("cm-keep");
    codeModeStoreForSessionId("cm-drop");
    forgetCodeModeSession("cm-drop");

    expect(findCodeModeStore("cm-drop")).toBeNull();
    expect(findCodeModeStore("cm-keep")).toBe(keep);
  });
});

describe("session-owned state is not selected by focus", () => {
  beforeEach(() => {
    usePermissionStore.setState({ requests: [], requestsBySession: {}, sessionStandingBySession: {} });
    usePlanArtifactStore.setState({ projections: {}, activeProjectionBySession: {} });
    useViewportSessionEventStore.setState({ eventsBySession: {} });
    useSurfaceFocusStore.setState({ sessionBySurface: {}, focusedSurfaceId: null });
  });

  test("permission prompts for one session are unaffected by another becoming focused", () => {
    usePermissionStore.getState().enqueueRequest({
      type: "permissionRequested",
      sessionId: "focus-a",
      requestId: "req-a",
      actionType: "action:read-file",
      description: "read",
    });

    const before = permissionRequestsForSession(usePermissionStore.getState(), "focus-a");
    useSurfaceFocusStore.getState().setSurfaceSession("probe-surface", "focus-b");
    const after = permissionRequestsForSession(usePermissionStore.getState(), "focus-a");

    expect(before.map((item) => item.requestId)).toEqual(["req-a"]);
    expect(after.map((item) => item.requestId)).toEqual(["req-a"]);
  });

  test("plan projections are read per session and survive a focus change", () => {
    usePlanArtifactStore.setState({
      projections: {
        "plan-a:p1:1": { current: { planId: "p1", sessionId: "plan-a" }, tasks: [{ id: "t" }] } as never,
      },
      activeProjectionBySession: { "plan-a": "plan-a:p1:1" },
    });

    useSurfaceFocusStore.getState().setSurfaceSession("probe-surface", "plan-b");
    const state = usePlanArtifactStore.getState();
    expect(planProjectionForSession(state, "plan-a").current?.planId).toBe("p1");
    // B has no plan of its own; it must not inherit the one A is showing.
    expect(planProjectionForSession(state, "plan-b").current).toBeNull();
    expect(planProjectionForSession(state, "plan-b").tasks).toEqual([]);
  });

  test("viewport events belong to the session that produced them", () => {
    useViewportSessionEventStore.getState().ingestEvent(
      { type: "toolStarted", sessionId: "vp-a", toolName: "read_file" } as never,
      1,
    );
    const state = useViewportSessionEventStore.getState();
    expect(viewportEventsForSession(state, "vp-a").length).toBe(1);
    expect(viewportEventsForSession(state, "vp-b")).toEqual([]);
  });

  test("panel UI for one session is not rewritten by another becoming focused", () => {
    useSessionUiStore.getState().setActiveSessionId("ui-a");
    useSessionUiStore.getState().setPanelModeForSession("ui-a", "viewport", "docked");
    useSurfaceFocusStore.getState().setSurfaceSession("probe-surface", "ui-b");

    const state = useSessionUiStore.getState();
    expect(sessionUiSnapshotForSession(state, "ui-a").panels.viewport.mode).toBe("docked");
    expect(sessionUiSnapshotForSession(state, "ui-b").panels.viewport.mode).not.toBe("docked");
  });
});
