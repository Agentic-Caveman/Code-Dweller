import { afterEach, describe, expect, test } from "bun:test";
import { sessionUiSnapshotForSession, useSessionUiStore } from "./sessionUiStore";

afterEach(() => {
  useSessionUiStore.getState().setActiveSessionId(null);
});

describe("session-owned panel state", () => {
  test("restores each session's panel layout independently", () => {
    const store = useSessionUiStore;
    store.getState().setActiveSessionId("session-a");
    store.getState().setPanelMode("viewport", "docked");

    store.getState().setActiveSessionId("session-b");
    expect(store.getState().panels.viewport.mode).toBe("closed");
    store.getState().setPanelMode("agents", "docked");

    store.getState().setActiveSessionId("session-a");
    expect(store.getState().panels.viewport.mode).toBe("docked");
    expect(store.getState().panels.agents.mode).toBe("closed");

    store.getState().setActiveSessionId("session-b");
    expect(store.getState().panels.viewport.mode).toBe("closed");
    expect(store.getState().panels.agents.mode).toBe("docked");
  });

  test("restores the plan DAG open state with the owning session", () => {
    const store = useSessionUiStore;
    store.getState().setActiveSessionId("session-a");
    store.getState().setPlanDagOpen(true);

    store.getState().setActiveSessionId("session-b");
    expect(store.getState().planDagOpen).toBe(false);
    store.getState().setPlanDagOpen(true);

    store.getState().setActiveSessionId("session-a");
    expect(store.getState().planDagOpen).toBe(true);
    store.getState().setActiveSessionId("session-b");
    expect(store.getState().planDagOpen).toBe(true);
  });

  test("updates detached always-on-top state for an inactive owner only", () => {
    const store = useSessionUiStore;
    store.getState().setActiveSessionId("session-a");
    store.getState().setPanelAlwaysOnTopForSession("session-a", "viewport", true);

    store.getState().setActiveSessionId("session-b");
    expect(store.getState().panels.viewport.alwaysOnTop).toBe(false);
    store.getState().setPanelAlwaysOnTopForSession("session-a", "viewport", false);
    store.getState().setActiveSessionId("session-a");
    expect(store.getState().panels.viewport.alwaysOnTop).toBe(false);
  });

  test("hydrates durable panel mode and dock order into the named session", () => {
    const store = useSessionUiStore;
    store.getState().setActiveSessionId("session-b");
    store.getState().hydratePanelStateForSession("session-a", {
      panels: {
        ...store.getState().panels,
        viewport: {
          ...store.getState().panels.viewport,
          mode: "detached",
          alwaysOnTop: true,
        },
        agents: {
          ...store.getState().panels.agents,
          mode: "docked",
        },
      },
      dockOrder: ["agents", "viewport"],
      planDagOpen: true,
    });

    expect(store.getState().panels.viewport.mode).toBe("closed");
    store.getState().setActiveSessionId("session-a");
    expect(store.getState().panels.viewport.mode).toBe("detached");
    expect(store.getState().panels.viewport.alwaysOnTop).toBe(true);
    expect(store.getState().panels.agents.mode).toBe("docked");
    expect(store.getState().dockOrder).toEqual(["agents"]);
    expect(store.getState().planDagOpen).toBe(true);
  });

  test("reasoning suppression can change in a mounted inactive session without changing Main Agent", () => {
    const store = useSessionUiStore;
    store.getState().setActiveSessionId("main-session");
    store.getState().toggleNoThinkForSession("subagent-session");

    expect(sessionUiSnapshotForSession(store.getState(), "main-session").noThink).toBe(false);
    expect(sessionUiSnapshotForSession(store.getState(), "subagent-session").noThink).toBe(true);
  });
});
