import { beforeEach, describe, expect, test, vi } from "vitest";

const { invoke } = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock("../diagnostics/transitionInstrumentation", () => ({ invoke }));
vi.mock("@tauri-apps/api/event", () => ({ listen: async () => () => undefined }));

import {
  SESSION_COMMANDS,
  WORKSPACE_REFUSAL_CODES,
  discardMainWorktree,
  integrateMainChanges,
  sessionWorkspaceStatus,
  setSessionWorkspacePolicy,
  type SessionSaveInput,
} from "./sessions";

// Four-mode plan §11 (F1): the workspace policy and assignment are backend-owned.
// The renderer reads them through a dedicated status command and may change the
// two flags only through the dedicated policy command — never through a save.
describe("session workspace policy IPC contract", () => {
  beforeEach(() => {
    invoke.mockReset();
    invoke.mockResolvedValue({ sessionId: "sess-a", resolution: "rootless" });
  });

  test("reads the authoritative status through its own command", async () => {
    await sessionWorkspaceStatus("sess-a");
    expect(SESSION_COMMANDS.workspaceStatus).toBe("session_workspace_status");
    expect(invoke).toHaveBeenCalledWith("session_workspace_status", { sessionId: "sess-a" });
  });

  test("changes the two flags only with the revision the caller read", async () => {
    await setSessionWorkspacePolicy({
      sessionId: "sess-a",
      expectedRevision: 4,
      isolateMainAgent: true,
      isolateMutatingSubagents: false,
    });
    expect(SESSION_COMMANDS.setWorkspacePolicy).toBe("set_session_workspace_policy");
    expect(invoke).toHaveBeenCalledWith("set_session_workspace_policy", {
      sessionId: "sess-a",
      expectedRevision: 4,
      isolateMainAgent: true,
      isolateMutatingSubagents: false,
    });
    expect(WORKSPACE_REFUSAL_CODES).toEqual({
      policyAlreadyBound: "policy_already_bound",
      workspaceAlreadyBound: "workspace_already_bound",
      stalePolicyRevision: "stale_policy_revision",
    });
  });

  test("a renderer save input cannot name backend-owned workspace fields", () => {
    const save: SessionSaveInput = {
      sessionId: "sess-a",
      messages: [],
      tokenCount: 0,
      contextSize: 0,
      compactBoundaryMessageCount: 0,
      title: "Chat",
      interactionMode: "caveman",
      // @ts-expect-error the policy is backend-owned and not part of a save
      workspacePolicy: { isolateMainAgent: false, isolateMutatingSubagents: false },
    };
    expect(Object.keys(save)).not.toContain("workspaceAssignment");
  });

  test("Main finalization uses the dedicated Main commands and never fabricates a worker run id", async () => {
    await integrateMainChanges("sess-a");
    expect(invoke).toHaveBeenLastCalledWith("integrate_main_changes", { sessionId: "sess-a" });

    await discardMainWorktree("sess-a");
    expect(invoke).toHaveBeenLastCalledWith("discard_main_worktree", { sessionId: "sess-a" });
  });
});
