import { beforeEach, describe, expect, test } from "bun:test";
import {
  permissionRequestsForSession,
  usePermissionStore,
  type PermissionRequestEvent,
} from "./permissionStore";

function request(sessionId: string, requestId: string): PermissionRequestEvent {
  return {
    type: "permissionRequested",
    sessionId,
    requestId,
    actionType: "action:read-file",
    description: `read ${sessionId}`,
  };
}

describe("session-owned permission prompts", () => {
  beforeEach(() => {
    usePermissionStore.setState({
      requests: [],
      requestsBySession: {},
      security: null,
      standing: {},
      sessionStandingBySession: {},
    });
  });

  test("each session's prompts are addressed by id, with no cursor to move", () => {
    const store = usePermissionStore.getState();
    store.enqueueRequest(request("session-a", "permission-a"));
    store.enqueueRequest(request("session-b", "permission-b"));

    const state = usePermissionStore.getState();
    expect(permissionRequestsForSession(state, "session-a").map((item) => item.requestId)).toEqual(["permission-a"]);
    expect(permissionRequestsForSession(state, "session-b").map((item) => item.requestId)).toEqual(["permission-b"]);

    // Reading one session cannot change what another session reads. Under the
    // cursor this was the failure mode: selecting A emptied B's live list.
    expect(permissionRequestsForSession(usePermissionStore.getState(), "session-b").map((item) => item.requestId))
      .toEqual(["permission-b"]);
  });

  test("an uncorrelated request never appears in a named session", () => {
    usePermissionStore.getState().enqueueRequest({
      type: "permissionRequested",
      requestId: "permission-unscoped",
      actionType: "action:read-file",
      description: "unscoped",
    });
    expect(permissionRequestsForSession(usePermissionStore.getState(), "session-a")).toEqual([]);
  });

  test("standing grants belong to the session that asked for them", () => {
    usePermissionStore.setState({
      sessionStandingBySession: {
        "session-a": [{ grantKey: "grant-a" } as never],
        "session-b": [{ grantKey: "grant-b" } as never],
      },
    });
    const state = usePermissionStore.getState();
    expect(state.sessionStandingBySession["session-a"]).toHaveLength(1);
    expect(state.sessionStandingBySession["session-b"]?.[0]).toMatchObject({ grantKey: "grant-b" });
  });

  test("two mounted ChatSurfaces can read their own prompt queues simultaneously", () => {
    const store = usePermissionStore.getState();
    store.enqueueRequest(request("main-session", "permission-main"));
    store.enqueueRequest(request("subagent-session", "permission-subagent"));

    expect(permissionRequestsForSession(usePermissionStore.getState(), "main-session").map((item) => item.requestId)).toEqual(["permission-main"]);
    expect(permissionRequestsForSession(usePermissionStore.getState(), "subagent-session").map((item) => item.requestId)).toEqual(["permission-subagent"]);
  });

  test("an empty session prompt bucket has a stable selector identity", () => {
    const state = usePermissionStore.getState();
    expect(permissionRequestsForSession(state, "session-a")).toBe(permissionRequestsForSession(state, "session-a"));
  });
});
