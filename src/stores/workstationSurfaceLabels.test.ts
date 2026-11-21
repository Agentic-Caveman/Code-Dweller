import { describe, expect, test } from "vitest";
import {
  createWorkspaceTabGroup,
  moveWorkspaceSurface,
  openWorkspaceSurface,
  workspaceGroups,
  workspaceSurfaces,
  type WorkspaceSurface,
} from "./workspaceLayoutStore";
import {
  workstationOwnerDisplayName,
  workstationPanelLabel,
  workstationSurfaceDisplayName,
} from "./workstationSurfaceLabels";

const mainNames = new Map([
  ["sess-a", "CAVEMAN 1"],
  ["sess-b", "CAVEMAN 2"],
]);
const runs = new Map([
  ["run-a", { parentSessionId: "sess-b", displayName: "CODING 3" }],
  ["run-b", { parentSessionId: "sess-a", displayName: "CODING 3" }],
]);

describe("workstation ownership labels", () => {
  test("each configured Pulse keeps a separate label for every owned panel", () => {
    const names = new Map([...mainNames, ["sess-pulse-one", "Pulse 1"], ["sess-pulse-two", "Pulse 2"]]);
    for (const kind of ["browser", "artifacts", "files", "diff"] as const) {
      for (const [id, ordinal] of [["sess-pulse-one", 1], ["sess-pulse-two", 2]] as const) {
        expect(workstationSurfaceDisplayName({ id: `${id}:${kind}`, kind, title: "Old label", ownerSessionId: id }, null, names, runs))
          .toBe(`Pulse ${ordinal} · ${workstationPanelLabel(kind)}`);
      }
    }
  });
  test("main tabs use persisted Main Agent identity instead of conversation title", () => {
    const first: WorkspaceSurface = {
      id: "session:sess-a",
      kind: "main",
      resourceId: "sess-a",
      title: "First unrelated conversation title",
    };
    const second: WorkspaceSurface = {
      id: "session:sess-b",
      kind: "main",
      resourceId: "sess-b",
      title: "Some old conversation title",
    };
    expect(workstationSurfaceDisplayName(first, "sess-a", mainNames, runs)).toBe("CAVEMAN 1");
    expect(workstationSurfaceDisplayName(second, "sess-b", mainNames, runs)).toBe("CAVEMAN 2");
  });

  test("ordinary panels use canonical kind labels and never persisted title provenance", () => {
    const labels = {
      diff: "Diff",
      files: "Files",
      artifacts: "Artifacts",
      browser: "Browser",
      console: "Console",
      agents: "Subagents",
      projectRoot: "Project Folder",
    } as const;
    for (const [kind, label] of Object.entries(labels)) {
      const panel: WorkspaceSurface = {
        id: `sess-b:${kind}`,
        kind: kind as WorkspaceSurface["kind"],
        ownerSessionId: "sess-b",
        title: "CAVEMAN 99 · Wrong Persisted Provenance",
      };
      expect(workstationPanelLabel(kind as Exclude<WorkspaceSurface["kind"], "main" | "subagent">)).toBe(label);
      expect(workstationSurfaceDisplayName(panel, null, mainNames, runs)).toBe(`CAVEMAN 2 · ${label}`);
    }
  });

  test("subagent tabs and subagent-owned panels retain the full hierarchy", () => {
    const worker: WorkspaceSurface = {
      id: "sess-b:subagent:run-a",
      kind: "subagent",
      ownerSessionId: "sess-b",
      resourceId: "run-a",
      title: "CODING 3",
    };
    const sameSoulOtherParent: WorkspaceSurface = {
      id: "sess-a:subagent:run-b",
      kind: "subagent",
      ownerSessionId: "sess-a",
      resourceId: "run-b",
      title: "CODING 3",
    };
    const artifact: WorkspaceSurface = {
      id: "run-a:artifacts",
      kind: "artifacts",
      ownerSessionId: "run-a",
      title: "CAVEMAN 1 · CODING 99 · Browser",
    };
    expect(workstationSurfaceDisplayName(worker, null, mainNames, runs)).toBe("CAVEMAN 2 · CODING 3");
    expect(workstationSurfaceDisplayName(sameSoulOtherParent, null, mainNames, runs)).toBe("CAVEMAN 1 · CODING 3");
    expect(workstationSurfaceDisplayName(artifact, null, mainNames, runs)).toBe("CAVEMAN 2 · CODING 3 · Artifacts");
  });

  test("moving panels between tab groups cannot change their immutable owner labels", () => {
    const main: WorkspaceSurface = {
      id: "session:sess-a",
      kind: "main",
      resourceId: "sess-a",
      title: "Conversation A",
    };
    const browser: WorkspaceSurface = {
      id: "sess-a:browser",
      kind: "browser",
      ownerSessionId: "sess-a",
      title: "Browser",
    };
    const project: WorkspaceSurface = {
      id: "sess-b:projectRoot",
      kind: "projectRoot",
      ownerSessionId: "sess-b",
      title: "CAVEMAN 1 · Browser",
    };
    let layout = createWorkspaceTabGroup([main]);
    layout = openWorkspaceSurface(layout, browser);
    layout = openWorkspaceSurface(layout, project);
    const mainGroup = workspaceGroups(layout).find((group) => group.tabs.some((tab) => tab.id === main.id))!;

    const before = workspaceSurfaces(layout).find((surface) => surface.id === project.id)!;
    expect(workstationSurfaceDisplayName(before, null, mainNames, runs)).toBe("CAVEMAN 2 · Project Folder");

    layout = moveWorkspaceSurface(layout, project.id, mainGroup.id, "center");
    const after = workspaceSurfaces(layout).find((surface) => surface.id === project.id)!;
    expect(after.ownerSessionId).toBe("sess-b");
    expect(workstationSurfaceDisplayName(after, null, mainNames, runs)).toBe("CAVEMAN 2 · Project Folder");
  });

  test("missing hydration falls back without inventing ownership", () => {
    expect(workstationOwnerDisplayName("missing", mainNames, runs)).toBeNull();
    const surface: WorkspaceSurface = {
      id: "missing:browser",
      kind: "browser",
      ownerSessionId: "missing",
      title: "CAVEMAN 99 · Project Root",
    };
    expect(workstationSurfaceDisplayName(surface, null, mainNames, runs)).toBe("Browser");
  });
});
