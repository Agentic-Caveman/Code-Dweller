import { describe, expect, test, vi } from "vitest";
import {
  MAIN_WORKSPACE_SURFACE,
  activateWorkspaceSurface,
  balancedWorkspaceLayout,
  closeWorkspaceSurface,
  defaultWorkspaceLayout,
  moveWorkspaceSurface,
  openWorkspaceSurface,
  openSessionWorkspaceSurface,
  prospectiveBrowserSurfaceRect,
  removeLegacyPulseBrowserSurfaces,
  resizeWorkspaceSplit,
  sanitizeWorkspaceLayout,
  sessionPanelSurfaceId,
  WORKSTATION_LAYOUT_ID,
  workspaceLayoutGeometry,
  workspaceGroups,
  workspaceSurfaces,
  useWorkspaceLayoutStore,
  type WorkspaceSurface,
} from "./workspaceLayoutStore";

const research: WorkspaceSurface = { id: "subagent:r1", kind: "subagent", resourceId: "r1", title: "RESEARCH 1" };
const coding: WorkspaceSurface = { id: "subagent:c1", kind: "subagent", resourceId: "c1", title: "CODING 1" };
const diff: WorkspaceSurface = { id: "diff", kind: "diff", title: "Diff" };
const projectRoot: WorkspaceSurface = { id: "projectRoot", kind: "projectRoot", title: "Project Root" };

function rectsAreValid(layout: ReturnType<typeof defaultWorkspaceLayout>) {
  const { groups } = workspaceLayoutGeometry(layout);
  const total = groups.reduce((sum, placement) => sum + placement.rect.width * placement.rect.height, 0);
  expect(total).toBeCloseTo(1);
  for (const { rect } of groups) {
    expect(rect.width).toBeGreaterThan(0);
    expect(rect.height).toBeGreaterThan(0);
    expect(rect.x + rect.width).toBeLessThanOrEqual(1 + 1e-9);
    expect(rect.y + rect.height).toBeLessThanOrEqual(1 + 1e-9);
  }
}

describe("parent-owned workspace layout", () => {
  test("restoration removes only legacy auto-opened Pulse browsers, once", () => {
    const storage = new Map<string, string>();
    const localStorage = {
      getItem: (key: string) => storage.get(key) ?? null,
      setItem: (key: string, value: string) => { storage.set(key, value); },
    };
    vi.stubGlobal("window", { localStorage });
    try {
      let before = defaultWorkspaceLayout();
      before = openWorkspaceSurface(before, {
        id: "sess-pulse-old:browser", kind: "browser", title: "Browser", ownerSessionId: "sess-pulse-old",
      });
      before = openWorkspaceSurface(before, {
        id: "sess-pulse-old:artifacts", kind: "artifacts", title: "Artifacts", ownerSessionId: "sess-pulse-old",
      });
      before = openWorkspaceSurface(before, {
        id: "sess-main:browser", kind: "browser", title: "Browser", ownerSessionId: "sess-main",
      });
      const cleaned = removeLegacyPulseBrowserSurfaces(before);
      expect(workspaceSurfaces(cleaned).map((surface) => surface.id).sort())
        .toEqual(["main", "sess-main:browser", "sess-pulse-old:artifacts"]);
      storage.set("codedweller.workspace.layout.v1:__workstation__", JSON.stringify(before));
      const store = useWorkspaceLayoutStore;
      store.setState({ layoutsBySession: {}, restorePolicy: "restore" });
      const restored = store.getState().restoreWorkstation();
      expect(workspaceSurfaces(restored).map((surface) => surface.id).sort())
        .toEqual(["main", "sess-main:browser", "sess-pulse-old:artifacts"]);
      expect(storage.get("codedweller.workspace.legacy-pulse-browser-cleanup.v1")).toBe("done");
      // A subsequent user-opened Pulse Browser is not removed on later restore.
      openSessionWorkspaceSurface("sess-pulse-old", { id: "browser", kind: "browser", title: "Browser" });
      expect(workspaceSurfaces(store.getState().restoreWorkstation())
        .some((surface) => surface.id === "sess-pulse-old:browser")).toBe(true);
    } finally {
      vi.unstubAllGlobals();
      useWorkspaceLayoutStore.setState({ layoutsBySession: {} });
    }
  });
  test("a session-owned panel docks into the shared workstation layout, not a private session layout", () => {
    const store = useWorkspaceLayoutStore;
    let currentWorkspace = openWorkspaceSurface(defaultWorkspaceLayout(), {
      id: "main-2",
      kind: "main",
      title: "Main 2",
      resourceId: "sess-2",
    });
    currentWorkspace = openWorkspaceSurface(currentWorkspace, {
      id: "main-3",
      kind: "main",
      title: "Main 3",
      resourceId: "sess-3",
    });
    store.setState({ layoutsBySession: { [WORKSTATION_LAYOUT_ID]: currentWorkspace } });

    openSessionWorkspaceSurface("sess-1", { id: "diff", kind: "diff", title: "Diff" });

    const workstation = store.getState().layoutsBySession[WORKSTATION_LAYOUT_ID];
    const panel = workspaceSurfaces(workstation).find(
      (surface) => surface.id === sessionPanelSurfaceId("sess-1", "diff"),
    );
    expect(panel).toMatchObject({ kind: "diff", ownerSessionId: "sess-1" });
    // Parent 1 does not need to be visible or reinserted just because its
    // popped-out Diff returned. The workspace keeps its existing 2/3 layout
    // and gains only the child panel owned by 1.
    expect(workspaceSurfaces(workstation).some((surface) => surface.resourceId === "sess-1")).toBe(false);
    expect(workspaceSurfaces(workstation).filter((surface) => surface.kind === "main").map((surface) => surface.resourceId)).toEqual([
      undefined,
      "sess-2",
      "sess-3",
    ]);
    expect(store.getState().layoutsBySession["sess-1"]).toBeUndefined();
  });

  test("background tasks dock only on demand and are not restored as an open panel", () => {
    const store = useWorkspaceLayoutStore;
    store.setState({ layoutsBySession: { [WORKSTATION_LAYOUT_ID]: defaultWorkspaceLayout() } });
    openSessionWorkspaceSurface("sess-1", {
      id: "backgroundTasks", kind: "backgroundTasks", title: "Background Tasks",
    });
    let layout = store.getState().layoutsBySession[WORKSTATION_LAYOUT_ID];
    expect(workspaceSurfaces(layout).some((surface) => surface.kind === "backgroundTasks")).toBe(true);
    layout = store.getState().restoreWorkstation();
    expect(workspaceSurfaces(layout).some((surface) => surface.kind === "backgroundTasks")).toBe(false);
    expect(workspaceSurfaces(layout).some((surface) => surface.kind === "main")).toBe(true);
  });

  test("a brand-new surface gets a space of its own beside Main", () => {
    const layout = openWorkspaceSurface(defaultWorkspaceLayout(), research);
    expect(workspaceGroups(layout).map((group) => group.tabs.map((tab) => tab.id))).toEqual([["main"], ["subagent:r1"]]);
    expect(layout.type === "split" && layout.axis).toBe("row");
  });
  test("background Browser default uses the actual would-be visible Browser rectangle", () => {
    let layout = defaultWorkspaceLayout();
    for (const additional of [[], [research], [research, coding]] as WorkspaceSurface[][]) {
      layout = additional.reduce((node, surface) => openWorkspaceSurface(node, surface), defaultWorkspaceLayout());
      const preview = prospectiveBrowserSurfaceRect(layout);
      const opened = openWorkspaceSurface(layout, { id: "preview-browser", kind: "browser", title: "Browser" });
      const actual = workspaceLayoutGeometry(opened).groups.find(({group}) => group.tabs.some((tab) => tab.id === "preview-browser"))?.rect;
      expect(preview).toEqual(actual);
    }
  });

  test("second and later brand-new surfaces also get their own spaces rather than auto-tabbing", () => {
    let layout = openWorkspaceSurface(defaultWorkspaceLayout(), research);
    layout = openWorkspaceSurface(layout, coding);
    layout = openWorkspaceSurface(layout, diff);
    expect(workspaceGroups(layout).every((group) => group.tabs.length === 1)).toBe(true);
    expect(workspaceGroups(layout)).toHaveLength(4);
    expect(workspaceSurfaces(layout).map((surface) => surface.id).sort()).toEqual(["diff", "main", "subagent:c1", "subagent:r1"]);
    rectsAreValid(layout);
  });

  test("placement splits along the long side, so spaces stay usable rectangles", () => {
    let layout = openWorkspaceSurface(defaultWorkspaceLayout(), research);
    // Main | research are both half-width columns — taller than wide on a
    // wide screen — so the next one stacks under the latest.
    layout = openWorkspaceSurface(layout, coding);
    const geometry = workspaceLayoutGeometry(layout);
    const codingRect = geometry.groups.find(({ group }) => group.tabs[0].id === coding.id)!.rect;
    const researchRect = geometry.groups.find(({ group }) => group.tabs[0].id === research.id)!.rect;
    expect(codingRect.x).toBeCloseTo(researchRect.x);
    expect(codingRect.y).toBeGreaterThan(researchRect.y);
  });

  test("many spaces are permitted and every automatic placement stays geometrically valid", () => {
    let layout = defaultWorkspaceLayout();
    for (let index = 0; index < 24; index += 1) {
      layout = openWorkspaceSurface(layout, { id: `surface-${index}`, kind: "subagent", title: `RUN ${index}` });
      rectsAreValid(layout);
    }
    expect(workspaceGroups(layout)).toHaveLength(25);
  });

  test("opening an already-open surface focuses it where it is, without duplicating it", () => {
    let layout = openWorkspaceSurface(defaultWorkspaceLayout(), research);
    layout = openWorkspaceSurface(layout, coding);
    const researchGroup = workspaceGroups(layout).find((group) => group.tabs.some((tab) => tab.id === research.id))!;
    layout = moveWorkspaceSurface(layout, coding.id, researchGroup.id, "center");
    const before = workspaceGroups(layout).length;
    layout = openWorkspaceSurface(layout, research);
    expect(workspaceGroups(layout)).toHaveLength(before);
    expect(workspaceSurfaces(layout).filter((surface) => surface.id === research.id)).toHaveLength(1);
    expect(workspaceGroups(layout).find((group) => group.tabs.some((tab) => tab.id === research.id))?.activeId).toBe(research.id);
  });

  test("a centre drop still combines tabs and an edge drop still splits", () => {
    let layout = openWorkspaceSurface(defaultWorkspaceLayout(), research);
    layout = openWorkspaceSurface(layout, coding);
    const researchGroup = workspaceGroups(layout).find((group) => group.tabs.some((tab) => tab.id === research.id))!;
    const combined = moveWorkspaceSurface(layout, coding.id, researchGroup.id, "center");
    expect(workspaceGroups(combined).find((group) => group.id === researchGroup.id)?.tabs.map((tab) => tab.id)).toEqual([research.id, coding.id]);
    const mainGroup = workspaceGroups(combined).find((group) => group.tabs.some((tab) => tab.id === "main"))!;
    const split = moveWorkspaceSurface(combined, coding.id, mainGroup.id, "bottom");
    expect(workspaceGroups(split).find((group) => group.tabs.some((tab) => tab.id === coding.id))?.tabs).toHaveLength(1);
  });

  test("reset uses its own balanced policy: one space per surface, Main first", () => {
    const store = useWorkspaceLayoutStore;
    let layout = openWorkspaceSurface(defaultWorkspaceLayout(), research);
    layout = openWorkspaceSurface(layout, coding);
    const researchGroup = workspaceGroups(layout).find((group) => group.tabs.some((tab) => tab.id === research.id))!;
    layout = moveWorkspaceSurface(layout, coding.id, researchGroup.id, "center");
    store.setState({ layoutsBySession: { __workstation__: layout } });
    store.getState().resetLayout("__workstation__");
    const reset = store.getState().layoutsBySession.__workstation__;
    expect(workspaceGroups(reset).map((group) => group.tabs.map((tab) => tab.id))).toEqual([["main"], [research.id], [coding.id]]);
    expect(balancedWorkspaceLayout(workspaceSurfaces(reset))).toMatchObject({ type: "split" });
    rectsAreValid(reset);
  });

  test("closing a tab removes only its view and reopening restores the same identity", () => {
    let layout = openWorkspaceSurface(defaultWorkspaceLayout(), research);
    layout = closeWorkspaceSurface(layout, research.id);
    expect(workspaceSurfaces(layout)).toEqual([MAIN_WORKSPACE_SURFACE]);
    layout = openWorkspaceSurface(layout, research);
    expect(workspaceSurfaces(layout).find((surface) => surface.id === research.id)?.resourceId).toBe("r1");
  });

  test("opens Project Root at the minimum allowed right-side width", () => {
    const layout = openWorkspaceSurface(defaultWorkspaceLayout(), projectRoot);
    expect(layout.type).toBe("split");
    if (layout.type !== "split") throw new Error("expected Project Root split");
    expect(layout.axis).toBe("row");
    expect(layout.ratio).toBe(0.8);
    const placement = workspaceLayoutGeometry(layout).groups.find(({ group }) =>
      group.tabs.some((surface) => surface.kind === "projectRoot"));
    expect(placement?.rect.width).toBeCloseTo(0.2);
  });

  test("moves compatible surfaces into tabs or edge splits and resizes safely", () => {
    let layout = openWorkspaceSurface(defaultWorkspaceLayout(), research);
    layout = openWorkspaceSurface(layout, diff);
    const mainGroup = workspaceGroups(layout).find((group) => group.tabs.some((tab) => tab.id === "main"))!;
    layout = moveWorkspaceSurface(layout, diff.id, mainGroup.id, "left");
    expect(workspaceGroups(layout)).toHaveLength(3);
    expect(workspaceSurfaces(layout).map((surface) => surface.id).sort()).toEqual(["diff", "main", "subagent:r1"]);
    const splitId = layout.type === "split" ? layout.id : "missing";
    const resized = resizeWorkspaceSplit(layout, splitId, 0.95);
    expect(resized.type === "split" && resized.ratio).toBe(0.8);
    const geometry = workspaceLayoutGeometry(resized);
    expect(geometry.groups).toHaveLength(3);
    expect(geometry.groups.reduce((sum, placement) => sum + placement.rect.width * placement.rect.height, 0)).toBeCloseTo(1);
  });

  test("activation and restore sanitization preserve valid durable resources", () => {
    let layout = openWorkspaceSurface(defaultWorkspaceLayout(), research);
    layout = openWorkspaceSurface(layout, coding);
    layout = activateWorkspaceSurface(layout, research.id);
    expect(workspaceGroups(layout).find((group) => group.tabs.some((tab) => tab.id === research.id))?.activeId).toBe(research.id);
    const valid = new Set(["main", coding.id]);
    const restored = sanitizeWorkspaceLayout(layout, valid);
    expect(workspaceSurfaces(restored).map((surface) => surface.id)).toEqual(["main", coding.id]);
  });

  test("revalidating an unchanged session layout does not replace its snapshot", () => {
    const store = useWorkspaceLayoutStore;
    store.setState({ layoutsBySession: {} });
    const valid = new Set(["main"]);
    store.getState().ensureSession("session-a", valid);
    const first = store.getState().layoutsBySession["session-a"];
    store.getState().ensureSession("session-a", valid);
    expect(store.getState().layoutsBySession["session-a"]).toBe(first);
  });
});
