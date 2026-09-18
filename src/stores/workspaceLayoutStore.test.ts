import { describe, expect, test } from "vitest";
import {
  MAIN_WORKSPACE_SURFACE,
  activateWorkspaceSurface,
  closeWorkspaceSurface,
  defaultWorkspaceLayout,
  moveWorkspaceSurface,
  openWorkspaceSurface,
  resizeWorkspaceSplit,
  sanitizeWorkspaceLayout,
  workspaceLayoutGeometry,
  workspaceGroups,
  workspaceSurfaces,
  useWorkspaceLayoutStore,
  type WorkspaceSurface,
} from "./workspaceLayoutStore";

const research: WorkspaceSurface = { id: "subagent:r1", kind: "subagent", resourceId: "r1", title: "RESEARCH 1" };
const coding: WorkspaceSurface = { id: "subagent:c1", kind: "subagent", resourceId: "c1", title: "CODING 1" };
const diff: WorkspaceSurface = { id: "diff", kind: "diff", title: "Diff" };

describe("parent-owned workspace layout", () => {
  test("opens Subagents as right-side tabs without replacing Main Agent", () => {
    let layout = openWorkspaceSurface(defaultWorkspaceLayout(), research);
    layout = openWorkspaceSurface(layout, coding);
    expect(workspaceSurfaces(layout).map((surface) => surface.id)).toEqual(["main", "subagent:r1", "subagent:c1"]);
    const secondary = workspaceGroups(layout).find((group) => !group.tabs.some((tab) => tab.id === "main"));
    expect(secondary?.tabs.map((tab) => tab.id)).toEqual(["subagent:r1", "subagent:c1"]);
    expect(secondary?.activeId).toBe("subagent:c1");
  });

  test("closing a tab removes only its view and reopening restores the same identity", () => {
    let layout = openWorkspaceSurface(defaultWorkspaceLayout(), research);
    layout = closeWorkspaceSurface(layout, research.id);
    expect(workspaceSurfaces(layout)).toEqual([MAIN_WORKSPACE_SURFACE]);
    layout = openWorkspaceSurface(layout, research);
    expect(workspaceSurfaces(layout).find((surface) => surface.id === research.id)?.resourceId).toBe("r1");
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
