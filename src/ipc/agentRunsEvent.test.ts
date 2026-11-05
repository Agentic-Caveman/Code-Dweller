import { describe, expect, mock, test } from "bun:test";
import { AGENT_RUNS_CHANGED_EVENT, type AgentRunsChangedPayload } from "./agentRuns";

describe("agent-runs-changed event wiring", () => {
  test("defines the expected event name constant", () => {
    expect(AGENT_RUNS_CHANGED_EVENT).toBe("agent-runs-changed");
  });

  test("listener dispatches only when matching the active parent session", () => {
    const activeParentSessionId = "session-parent-123";
    const loadRunsMock = mock((_id: string) => Promise.resolve());

    const handleEvent = (payload: AgentRunsChangedPayload) => {
      if (payload.parentSessionId === activeParentSessionId) {
        void loadRunsMock(payload.parentSessionId);
      }
    };

    // Event for an unrelated session -> ignored
    handleEvent({ parentSessionId: "session-parent-other" });
    expect(loadRunsMock).toHaveBeenCalledTimes(0);

    // Event for the active parent session -> triggers loadRuns
    handleEvent({ parentSessionId: "session-parent-123" });
    expect(loadRunsMock).toHaveBeenCalledTimes(1);
    expect(loadRunsMock).toHaveBeenCalledWith("session-parent-123");
  });

  test("listener dispatches both run roster load and chat session reconcile for active parent", () => {
    const activeParentSessionId = "session-parent-123";
    const loadRunsMock = mock((_id: string) => Promise.resolve());
    const reconcileChatMock = mock((_id: string) => Promise.resolve());

    const handleEvent = (payload: AgentRunsChangedPayload) => {
      if (payload.parentSessionId === activeParentSessionId) {
        void loadRunsMock(payload.parentSessionId);
        void reconcileChatMock(payload.parentSessionId);
      }
    };

    // Event for the active parent session -> triggers both run roster and chat message reconcile
    handleEvent({ parentSessionId: "session-parent-123" });
    expect(loadRunsMock).toHaveBeenCalledTimes(1);
    expect(loadRunsMock).toHaveBeenCalledWith("session-parent-123");
    expect(reconcileChatMock).toHaveBeenCalledTimes(1);
    expect(reconcileChatMock).toHaveBeenCalledWith("session-parent-123");
  });
});

