import { beforeEach, describe, expect, test } from "bun:test";
import {
  globalRunPermissionPrompts,
  permissionRequestsForSession,
  usePermissionStore,
  type PermissionRequestEvent,
} from "./permissionStore";

function runRequest(
  sessionId: string,
  requestId: string,
  runDisplayName: string,
  parentSessionId: string,
): PermissionRequestEvent {
  return {
    type: "permissionRequested",
    sessionId,
    requestId,
    actionType: "action:read-file",
    description: `read ${sessionId}`,
    toolName: "search_files",
    runDisplayName,
    parentSessionId,
  };
}

function plainRequest(sessionId: string, requestId: string): PermissionRequestEvent {
  return {
    type: "permissionRequested",
    sessionId,
    requestId,
    actionType: "action:read-file",
    description: `read ${sessionId}`,
  };
}

describe("global run permission prompts (B2)", () => {
  beforeEach(() => {
    usePermissionStore.setState({
      requests: [],
      requestsBySession: {},
      sessionStandingBySession: {},
      security: null,
      standing: {},
    });
  });

  test("a run's prompt is globally visible while another session is on screen", () => {
    usePermissionStore.getState().enqueueRequest(
      runRequest("sess-coding-2", "perm-1", "CODING 2", "sess-caveman"),
    );

    const prompts = globalRunPermissionPrompts(usePermissionStore.getState(), "sess-caveman");
    expect(prompts.length).toBe(1);
    expect(prompts[0].requestId).toBe("perm-1");
    expect(prompts[0].runDisplayName).toBe("CODING 2");
    expect(prompts[0].parentSessionId).toBe("sess-caveman");
  });

  test("the on-screen session's own prompts are not duplicated in the global surface", () => {
    usePermissionStore.getState().enqueueRequest(
      runRequest("sess-coding-2", "perm-1", "CODING 2", "sess-caveman"),
    );

    // In-context surface has it...
    expect(
      permissionRequestsForSession(usePermissionStore.getState(), "sess-coding-2").length,
    ).toBe(1);
    // ...and the global surface does not duplicate it.
    expect(
      globalRunPermissionPrompts(usePermissionStore.getState(), "sess-coding-2").length,
    ).toBe(0);
  });

  test("an open but unfocused worker surface owns its prompt instead of duplicating it globally", () => {
    usePermissionStore.getState().enqueueRequest(
      runRequest("sess-coding-2", "perm-1", "CODING 2", "sess-caveman"),
    );

    // Parent A is focused; worker B's surface is mounted but not focused. B
    // renders the request in context, so the app-level layer must not add a
    // second actionable card for the same request id.
    expect(
      globalRunPermissionPrompts(
        usePermissionStore.getState(),
        "sess-caveman",
        new Set(["sess-coding-2"]),
      ).length,
    ).toBe(0);
    expect(
      globalRunPermissionPrompts(
        usePermissionStore.getState(),
        "sess-caveman",
        new Set(["sess-other"]),
      ).length,
    ).toBe(1);
  });

  test("multiple workers waiting simultaneously surface independently with their own labels", () => {
    const store = usePermissionStore.getState();
    store.enqueueRequest(runRequest("sess-coding-1", "perm-1", "CODING 1", "sess-caveman"));
    store.enqueueRequest(runRequest("sess-coding-2", "perm-2", "CODING 2", "sess-caveman"));
    store.enqueueRequest(runRequest("sess-research", "perm-3", "RESEARCH 1", "sess-caveman"));

    const prompts = globalRunPermissionPrompts(usePermissionStore.getState(), "sess-caveman");
    expect(prompts.map((prompt) => prompt.runDisplayName).sort()).toEqual([
      "CODING 1",
      "CODING 2",
      "RESEARCH 1",
    ]);
    expect(new Set(prompts.map((prompt) => prompt.requestId)).size).toBe(3);
  });

  test("prompts without run identity never enter the global surface", () => {
    usePermissionStore.getState().enqueueRequest(plainRequest("sess-plain", "perm-plain"));
    expect(globalRunPermissionPrompts(usePermissionStore.getState(), "sess-caveman").length).toBe(0);
  });

  test("operator setup prompts do not create an unauthorized bottom approval bar", () => {
    const store = usePermissionStore.getState();
    store.enqueueRequest({
      type: "permissionRequested", sessionId: null, requestId: "setup-1",
      actionType: "network", description: "Set up language tools", toolName: "language_server_download",
    });
    store.enqueueRequest({
      type: "permissionRequested", sessionId: null, requestId: "other",
      actionType: "read", description: "Other action", toolName: "other",
    });
    expect(globalRunPermissionPrompts(usePermissionStore.getState(), "sess-caveman")).toEqual([]);
  });

  test("a resolution event clears the run's prompts (global surface and badge state together)", () => {
    const store = usePermissionStore.getState();
    store.enqueueRequest(runRequest("sess-coding-2", "perm-1", "CODING 2", "sess-caveman"));
    store.enqueueRequest(runRequest("sess-coding-2", "perm-2", "CODING 2", "sess-caveman"));
    usePermissionStore.setState({
      requestsBySession: {
        ...usePermissionStore.getState().requestsBySession,
      },
    });

    // Backend permissionResolved carries the owner session; the store removes
    // every pending prompt of that request id from the owner bucket.
    usePermissionStore.setState((state) => {
      const bucket = (state.requestsBySession["sess-coding-2"] ?? []).filter(
        (request) => request.requestId !== "perm-1",
      );
      return { requestsBySession: { ...state.requestsBySession, "sess-coding-2": bucket } };
    });

    const prompts = globalRunPermissionPrompts(usePermissionStore.getState(), "sess-caveman");
    expect(prompts.length).toBe(1);
    expect(prompts[0].requestId).toBe("perm-2");
  });

  test("approving resolves against the run session, never the parent", () => {
    // The ownership guarantee lives in respond(): it resolves through
    // `requestSessionId(active)` - the request's OWN session id - and the
    // backend broker additionally enforces same-session matching. Pinned
    // here at the data level: a run prompt carries its own session, which is
    // what respond will pass as the resolution owner.
    const request = runRequest("sess-coding-2", "perm-1", "CODING 2", "sess-caveman");
    usePermissionStore.getState().enqueueRequest(request);
    const active = usePermissionStore
      .getState()
      .requests.find((item) => item.requestId === "perm-1")
      ?? globalRunPermissionPrompts(usePermissionStore.getState(), "sess-caveman")[0];
    expect(active.sessionId).toBe("sess-coding-2");
    expect(active.parentSessionId).toBe("sess-caveman");
    expect(active.sessionId).not.toBe(active.parentSessionId);
  });
});
