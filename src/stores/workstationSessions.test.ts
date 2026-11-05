import { beforeEach, describe, expect, test, vi } from "vitest";
import { create } from "zustand";

const fixtures = vi.hoisted(() => ({
  stores: new Map<string, any>(),
  ordinal: 0,
  creates: vi.fn(),
  loads: vi.fn(),
}));
vi.mock("./chatHistoryStore", () => ({
  createChatHistoryStore: () => {
    const store = create<any>((set) => ({
      sessionId: null,
      sessionTitle: "",
      messages: [],
      createNewSession: async () => {
        fixtures.creates();
        const id = `created-${++fixtures.ordinal}`;
        set({ sessionId: id, sessionTitle: id });
        fixtures.stores.set(id, store);
      },
    }));
    return store;
  },
  openSessionStore: async (id: string) => {
    if (!fixtures.stores.has(id)) {
      fixtures.loads(id);
      fixtures.stores.set(id, create(() => ({ sessionId: id, sessionTitle: id, messages: [id] })));
    }
    return fixtures.stores.get(id);
  },
  findChatHistoryStore: (id: string) => fixtures.stores.get(id) ?? null,
  allChatHistoryStores: () => [...fixtures.stores.values()],
  subscribeToChatHistoryRegistry: () => () => undefined,
}));
vi.mock("./codeModeStore", () => ({ createCodeModeStore: () => create(() => ({})) }));

import { focusedSessionId, useSurfaceFocusStore } from "./surfaceFocusStore";
import { useSessionUiStore } from "./sessionUiStore";
import { closeWorkstationView, createSessionInCleanWorkstation, createSessionInWorkstation, focusWorkstationView, initializeWorkstation, openSessionInCleanWorkstation, openSessionInWorkstation } from "./workstationSessions";
import {
  WORKSTATION_LAYOUT_ID,
  defaultWorkspaceLayout,
  openSessionWorkspaceSurface,
  sessionSurfaceRoutingId,
  useWorkspaceLayoutStore,
  workspaceGroups,
  workspaceSurfaces,
} from "./workspaceLayoutStore";

const layout = () => useWorkspaceLayoutStore.getState().layoutsBySession[WORKSTATION_LAYOUT_ID];
const mainViews = () => workspaceSurfaces(layout()).filter((surface) => surface.kind === "main");

beforeEach(async () => {
  const storage = new Map<string, string>();
  vi.stubGlobal("window", { localStorage: {
    getItem: (key: string) => storage.get(key) ?? null,
    setItem: (key: string, value: string) => storage.set(key, value),
  } });
  await initializeWorkstation();
  for (const id of Object.keys(useSurfaceFocusStore.getState().sessionBySurface)) {
    useSurfaceFocusStore.getState().releaseSurface(id);
  }
  fixtures.stores.clear();
  fixtures.creates.mockClear();
  fixtures.loads.mockClear();
  fixtures.ordinal = 0;
  useWorkspaceLayoutStore.setState({ layoutsBySession: { [WORKSTATION_LAYOUT_ID]: defaultWorkspaceLayout() } });
  useSurfaceFocusStore.getState().setSurfaceSession("surface-1", "original");
});

describe("ordinary workstation session views", () => {
  test("repeated new-session actions add independent panels beyond two", async () => {
    await createSessionInWorkstation();
    await createSessionInWorkstation();
    await createSessionInWorkstation();
    // Each gets its own space; where it tiles is placement, not identity.
    expect(mainViews().map((surface) => surface.resourceId).sort()).toEqual(["created-1", "created-2", "created-3", "original"]);
    expect(workspaceGroups(layout()).every((group) => group.tabs.length === 1)).toBe(true);
    expect(new Set(mainViews().map((surface) => surface.id)).size).toBe(4);
    expect(fixtures.creates).toHaveBeenCalledTimes(3);
    expect(useSurfaceFocusStore.getState().sessionBySurface["surface-1"]).toBe("original");
  });

  test("clean new-chat action replaces the whole workspace with only the new session", async () => {
    await openSessionInWorkstation("saved");
    openSessionWorkspaceSurface("saved", { id: "artifacts", kind: "artifacts", title: "Artifacts" });
    const artifacts = workspaceSurfaces(layout()).find((surface) => surface.kind === "artifacts")!;
    focusWorkstationView(artifacts);
    const savedStore = fixtures.stores.get("saved");

    await createSessionInCleanWorkstation();

    expect(workspaceSurfaces(layout())).toHaveLength(1);
    expect(mainViews()).toHaveLength(1);
    expect(mainViews()[0]).toMatchObject({
      id: "main",
      kind: "main",
      resourceId: "created-1",
      title: "created-1",
    });
    expect(useSurfaceFocusStore.getState().sessionBySurface).toEqual({ "surface-1": "created-1" });
    expect(useSurfaceFocusStore.getState().focusedSurfaceId).toBe("surface-1");
    expect(useSessionUiStore.getState().activeSessionId).toBe("created-1");
    expect(fixtures.stores.get("saved")).toBe(savedStore);
    expect(savedStore.getState().messages).toEqual(["saved"]);
    expect(fixtures.creates).toHaveBeenCalledTimes(1);
  });

  test("clean saved-session action replaces the whole workspace without changing saved session data", async () => {
    await openSessionInWorkstation("saved");
    openSessionWorkspaceSurface("saved", { id: "browser", kind: "browser", title: "Browser" });
    const savedStore = fixtures.stores.get("saved");

    await openSessionInCleanWorkstation("target");

    expect(workspaceSurfaces(layout())).toHaveLength(1);
    expect(mainViews()).toHaveLength(1);
    expect(mainViews()[0]).toMatchObject({
      id: "main",
      kind: "main",
      resourceId: "target",
      title: "target",
    });
    expect(useSurfaceFocusStore.getState().sessionBySurface).toEqual({ "surface-1": "target" });
    expect(useSurfaceFocusStore.getState().focusedSurfaceId).toBe("surface-1");
    expect(useSessionUiStore.getState().activeSessionId).toBe("target");
    expect(fixtures.stores.get("saved")).toBe(savedStore);
    expect(savedStore.getState().messages).toEqual(["saved"]);
    expect(fixtures.loads).toHaveBeenCalledWith("target");
  });

  test("existing-session opens hydrate once, focus their tab and never create or clone", async () => {
    await Promise.all([openSessionInWorkstation("saved"), openSessionInWorkstation("saved")]);
    const saved = mainViews().find((surface) => surface.resourceId === "saved")!;
    const group = workspaceGroups(layout()).find((candidate) => candidate.tabs.some((tab) => tab.id === "main"))!;
    useWorkspaceLayoutStore.getState().moveSurface(WORKSTATION_LAYOUT_ID, saved.id, group.id, "center");
    useWorkspaceLayoutStore.getState().activateSurface(WORKSTATION_LAYOUT_ID, "main");
    await openSessionInWorkstation("saved");
    expect(mainViews()).toHaveLength(2);
    expect(workspaceGroups(layout())[0].activeId).toBe(saved.id);
    expect(useSurfaceFocusStore.getState().focusedSurfaceId).toBe(saved.id);
    expect(fixtures.loads).toHaveBeenCalledTimes(1);
    expect(fixtures.creates).not.toHaveBeenCalled();
  });

  test("closing the original panel collapses splits and preserves the remaining session", async () => {
    await openSessionInWorkstation("saved");
    const store = fixtures.stores.get("saved");
    closeWorkstationView(mainViews().find((surface) => surface.id === "main")!);
    expect(workspaceGroups(layout())).toHaveLength(1);
    expect(mainViews().map((surface) => surface.resourceId)).toEqual(["saved"]);
    expect(useSurfaceFocusStore.getState().sessionBySurface["surface-1"]).toBeUndefined();
    expect(useSessionUiStore.getState().activeSessionId).toBe("saved");
    expect(fixtures.stores.get("saved")).toBe(store);
    expect(store.getState().messages).toEqual(["saved"]);
  });

  test("closing a selected session in a tab group activates the remaining tab", async () => {
    await openSessionInWorkstation("saved");
    const saved = mainViews().find((surface) => surface.resourceId === "saved")!;
    const mainGroup = workspaceGroups(layout()).find((group) => group.tabs.some((tab) => tab.id === "main"))!;
    useWorkspaceLayoutStore.getState().moveSurface(WORKSTATION_LAYOUT_ID, saved.id, mainGroup.id, "center");
    closeWorkstationView(saved);
    expect(workspaceGroups(layout())).toHaveLength(1);
    expect(workspaceGroups(layout())[0].activeId).toBe("main");
    expect(useSurfaceFocusStore.getState().focusedSurfaceId).toBe("surface-1");
    expect(fixtures.stores.get("saved").getState().messages).toEqual(["saved"]);
    await openSessionInWorkstation("saved");
    expect(fixtures.loads).toHaveBeenCalledTimes(1);
  });

  test("closing a session leaves other panels and their named owners intact", async () => {
    await openSessionInWorkstation("saved");
    openSessionWorkspaceSurface("saved", { id: "files", kind: "files", title: "Files" });
    const files = workspaceSurfaces(layout()).find((surface) => surface.kind === "files")!;
    closeWorkstationView(mainViews().find((surface) => surface.resourceId === "saved")!);
    expect(workspaceSurfaces(layout())).toContainEqual(files);
    expect(files.ownerSessionId).toBe("saved");
    expect(fixtures.stores.get("saved").getState().messages).toEqual(["saved"]);
  });

  test("a surviving session-owned panel can focus its owner after that session's main tab closes", async () => {
    await openSessionInWorkstation("saved");
    openSessionWorkspaceSurface("saved", { id: "files", kind: "files", title: "Files" });
    const savedMain = mainViews().find((surface) => surface.resourceId === "saved")!;
    const files = workspaceSurfaces(layout()).find((surface) => surface.kind === "files")!;
    closeWorkstationView(savedMain);
    expect(focusedSessionId()).toBe("original");

    focusWorkstationView(files);

    expect(focusedSessionId()).toBe("saved");
    expect(useSessionUiStore.getState().activeSessionId).toBe("saved");
  });

  test("a restored subagent tab can establish and focus its worker route before rendering", () => {
    openSessionWorkspaceSurface("original", {
      id: "subagent:worker-a",
      kind: "subagent",
      title: "Worker A",
      resourceId: "worker-a",
    });
    const worker = workspaceSurfaces(layout()).find((surface) => surface.kind === "subagent")!;

    focusWorkstationView(worker);

    expect(useSurfaceFocusStore.getState().sessionBySurface["run:worker-a"]).toBe("worker-a");
    expect(focusedSessionId()).toBe("worker-a");
  });

  test("closing an unfocused main session does not steal focus from another session", async () => {
    await openSessionInWorkstation("second");
    await openSessionInWorkstation("third");
    const third = mainViews().find((surface) => surface.resourceId === "third")!;
    focusWorkstationView(third);
    expect(focusedSessionId()).toBe("third");

    closeWorkstationView(mainViews().find((surface) => surface.id === "main")!);

    expect(focusedSessionId()).toBe("third");
    expect(useSessionUiStore.getState().activeSessionId).toBe("third");
  });

  test("closing the final session returns to a blank view without deleting saved data", async () => {
    await openSessionInWorkstation("saved");
    closeWorkstationView(mainViews().find((surface) => surface.id === "main")!);
    closeWorkstationView(mainViews()[0]);
    expect(mainViews()).toHaveLength(1);
    expect(mainViews()[0].resourceId).toBeUndefined();
    expect(useSurfaceFocusStore.getState().sessionBySurface[sessionSurfaceRoutingId(mainViews()[0].id)]).toBeNull();
    expect(fixtures.stores.get("saved").getState().messages).toEqual(["saved"]);
  });

  test("resetting geometry keeps all session views and routing identities", async () => {
    await openSessionInWorkstation("second");
    await openSessionInWorkstation("third");
    const ids = mainViews().map((surface) => surface.id);
    useWorkspaceLayoutStore.getState().resetLayout(WORKSTATION_LAYOUT_ID);
    expect(mainViews().map((surface) => surface.id)).toEqual(ids);
    expect(Object.values(useSurfaceFocusStore.getState().sessionBySurface)).toEqual(["original", "second", "third"]);
  });
});
