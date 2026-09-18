import { expect, test, vi } from "vitest";
import { create } from "zustand";

test("restoring a tab group focuses the session whose tab was visibly active", async () => {
  vi.resetModules();
  const persisted = {
    type: "tabs",
    id: "restored-tabs",
    tabs: [
      { id: "main", kind: "main", title: "First", resourceId: "first" },
      { id: "session:second", kind: "main", title: "Second", resourceId: "second" },
    ],
    activeId: "session:second",
  };
  const storage = new Map<string, string>([
    ["codedweller.workspace.layout.v1:__workstation__", JSON.stringify(persisted)],
  ]);
  vi.stubGlobal("window", {
    localStorage: {
      getItem: (key: string) => storage.get(key) ?? null,
      setItem: (key: string, value: string) => storage.set(key, value),
    },
  });

  const stores = new Map<string, any>();
  vi.doMock("./chatHistoryStore", () => ({
    createChatHistoryStore: () => create(() => ({ sessionId: null, sessionTitle: "" })),
    openSessionStore: async (id: string) => {
      if (!stores.has(id)) stores.set(id, create(() => ({
        sessionId: id,
        sessionTitle: id,
        mainAgentDisplayName: id === "parent-b" ? "CAVEMAN 2" : null,
        messages: [],
      })));
      return stores.get(id);
    },
    findChatHistoryStore: (id: string) => stores.get(id) ?? null,
    allChatHistoryStores: () => [...stores.values()],
    subscribeToChatHistoryRegistry: () => () => undefined,
  }));
  vi.doMock("./codeModeStore", () => ({ createCodeModeStore: () => create(() => ({})) }));

  const { initializeWorkstation } = await import("./workstationSessions");
  const { focusedSessionId } = await import("./surfaceFocusStore");

  await initializeWorkstation();

  expect(focusedSessionId()).toBe("second");
});

test("a lone restored run-owned panel keeps immutable focus while parent identity hydrates", async () => {
  vi.resetModules();
  const persisted = {
    type: "split",
    id: "restored-split",
    axis: "row",
    ratio: 0.5,
    first: {
      type: "tabs",
      id: "child-panel-tabs",
      tabs: [{
        id: "run-3:artifacts",
        kind: "artifacts",
        title: "CAVEMAN 99 · CODING 8 · Browser",
        ownerSessionId: "run-3",
      }],
      activeId: "run-3:artifacts",
    },
    second: {
      type: "tabs",
      id: "blank-main-tabs",
      tabs: [{ id: "main", kind: "main", title: "Main Agent" }],
      activeId: "main",
    },
  };
  const storage = new Map<string, string>([
    ["codedweller.workspace.layout.v1:__workstation__", JSON.stringify(persisted)],
  ]);
  vi.stubGlobal("window", {
    localStorage: {
      getItem: (key: string) => storage.get(key) ?? null,
      setItem: (key: string, value: string) => storage.set(key, value),
    },
  });

  const stores = new Map<string, any>();
  vi.doMock("./chatHistoryStore", () => ({
    createChatHistoryStore: () => create(() => ({ sessionId: null, sessionTitle: "" })),
    openSessionStore: async (id: string) => {
      if (!stores.has(id)) stores.set(id, create(() => ({
        sessionId: id,
        sessionTitle: id,
        mainAgentDisplayName: id === "parent-b" ? "CAVEMAN 2" : null,
        messages: [],
      })));
      return stores.get(id);
    },
    findChatHistoryStore: (id: string) => stores.get(id) ?? null,
    allChatHistoryStores: () => [...stores.values()],
    subscribeToChatHistoryRegistry: () => () => undefined,
  }));
  vi.doMock("./codeModeStore", () => ({ createCodeModeStore: () => create(() => ({})) }));
  vi.doMock("./sessionCatalog", () => ({
    listSessionCatalog: async () => [
      {
        sessionId: "parent-b",
        mainAgentDisplayName: null,
        createdAt: "2026-09-08T00:00:00Z",
        updatedAt: "2026-09-08T00:00:00Z",
        messageCount: 0,
        preview: "",
        title: "legacy parent conversation title",
        tokenCount: 0,
        contextSize: 0,
        interactionMode: "caveman",
        pinned: false,
        archived: false,
      },
      {
        sessionId: "run-3",
        createdAt: "2026-09-08T00:00:00Z",
        updatedAt: "2026-09-08T00:00:00Z",
        messageCount: 0,
        preview: "",
        title: "worker",
        tokenCount: 0,
        contextSize: 0,
        interactionMode: "caveman",
        pinned: false,
        archived: false,
        run: {
          parentSessionId: "parent-b",
          soulId: "CODING",
          ordinal: 3,
          displayName: "CODING 3",
          objective: "work",
          status: "stopped",
          correctionRound: 0,
          lastActivityAt: "2026-09-08T00:00:00Z",
        },
      },
    ],
    useSessionListRefreshToken: () => 0,
  }));
  const listCalls: string[] = [];
  vi.doMock("../ipc/agentRuns", () => ({
    listAgentRuns: async (parentSessionId: string) => {
      listCalls.push(parentSessionId);
      if (parentSessionId !== "parent-b") return [];
      return [{
        sessionId: "run-3",
        run: {
          parentSessionId: "parent-b",
          soulId: "CODING",
          ordinal: 3,
          displayName: "CODING 3",
          objective: "work",
          status: "stopped",
          correctionRound: 0,
          lastActivityAt: "2026-09-08T00:00:00Z",
        },
      }];
    },
    listenAgentRunsChanged: async () => () => undefined,
  }));

  const { initializeWorkstation, focusWorkstationView } = await import("./workstationSessions");
  const { focusedSessionId, useSurfaceFocusStore } = await import("./surfaceFocusStore");
  const { WORKSTATION_LAYOUT_ID, useWorkspaceLayoutStore, workspaceGroups, workspaceSurfaces } = await import("./workspaceLayoutStore");
  const {
    loadCatalogMainDisplayNames,
    resolveWorkstationSurfaceRunOwners,
  } = await import("./workstationOwnershipHydration");
  const { workstationSurfaceDisplayName } = await import("./workstationSurfaceLabels");

  await initializeWorkstation();
  const restored = useWorkspaceLayoutStore.getState().layoutsBySession[WORKSTATION_LAYOUT_ID];
  const artifact = workspaceSurfaces(restored).find((surface) => surface.id === "run-3:artifacts")!;
  expect(focusedSessionId()).toBe("run-3");
  expect(artifact.ownerSessionId).toBe("run-3");

  const names = await loadCatalogMainDisplayNames();
  const resolved = await resolveWorkstationSurfaceRunOwners(
    workspaceSurfaces(restored),
    useSurfaceFocusStore.getState().sessionBySurface,
    names,
    new Map(),
  );
  expect(listCalls).toEqual(["parent-b"]);
  expect(listCalls).not.toContain("run-3");
  const run = resolved.get("run-3")!;
  const runIdentities = new Map([["run-3", {
    parentSessionId: run.run.parentSessionId,
    displayName: run.run.displayName,
  }]]);
  expect(workstationSurfaceDisplayName(artifact, null, names, runIdentities)).toBe("CAVEMAN 2 · CODING 3 · Artifacts");

  const blank = workspaceSurfaces(restored).find((surface) => surface.kind === "main")!;
  focusWorkstationView(blank);
  focusWorkstationView(artifact);
  expect(focusedSessionId()).toBe("run-3");
  expect(artifact.ownerSessionId).toBe("run-3");
  expect(workstationSurfaceDisplayName(artifact, null, names, runIdentities)).toBe("CAVEMAN 2 · CODING 3 · Artifacts");

  const blankGroup = workspaceGroups(restored).find((group) => group.tabs.some((surface) => surface.kind === "main"))!;
  useWorkspaceLayoutStore.getState().moveSurface(WORKSTATION_LAYOUT_ID, artifact.id, blankGroup.id, "center");
  const moved = workspaceSurfaces(useWorkspaceLayoutStore.getState().layoutsBySession[WORKSTATION_LAYOUT_ID])
    .find((surface) => surface.id === artifact.id)!;
  expect(moved.ownerSessionId).toBe("run-3");
  expect(workstationSurfaceDisplayName(moved, null, names, runIdentities)).toBe("CAVEMAN 2 · CODING 3 · Artifacts");
});
