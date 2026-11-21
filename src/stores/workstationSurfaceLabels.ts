import type { WorkspaceSurface, WorkspaceSurfaceKind } from "./workspaceLayoutStore";

export type WorkstationRunIdentity = {
  parentSessionId: string;
  displayName: string;
};

export type WorkstationPanelKind = Exclude<WorkspaceSurfaceKind, "main" | "subagent">;

const WORKSTATION_PANEL_LABELS: Record<WorkstationPanelKind, string> = {
  diff: "Diff",
  files: "Files",
  artifacts: "Artifacts",
  browser: "Browser",
  console: "Console",
  agents: "Subagents",
  backgroundTasks: "Background Tasks",
  projectRoot: "Project Folder",
};

export function workstationPanelLabel(kind: WorkstationPanelKind): string {
  return WORKSTATION_PANEL_LABELS[kind];
}

export function workstationOwnerDisplayName(
  sessionId: string | null | undefined,
  mainDisplayNames: ReadonlyMap<string, string>,
  runsBySessionId: ReadonlyMap<string, WorkstationRunIdentity>,
): string | null {
  if (!sessionId) return null;
  const main = mainDisplayNames.get(sessionId);
  if (main) return main;
  const run = runsBySessionId.get(sessionId);
  if (!run) return null;
  const parent = mainDisplayNames.get(run.parentSessionId);
  return parent ? `${parent} · ${run.displayName}` : run.displayName;
}

/**
 * Presentation only. Persisted layout titles remain generic labels/conversation
 * titles; ownership is derived from immutable session/run ids at render time so
 * moving/restoring a tab can never leave stale provenance behind.
 */
export function workstationSurfaceDisplayName(
  surface: WorkspaceSurface,
  mainSessionId: string | null,
  mainDisplayNames: ReadonlyMap<string, string>,
  runsBySessionId: ReadonlyMap<string, WorkstationRunIdentity>,
): string {
  if (surface.kind === "main") {
    return workstationOwnerDisplayName(mainSessionId, mainDisplayNames, runsBySessionId) ?? surface.title;
  }

  if (surface.kind === "subagent") {
    return workstationOwnerDisplayName(surface.resourceId, mainDisplayNames, runsBySessionId) ?? surface.title;
  }

  const owner = workstationOwnerDisplayName(surface.ownerSessionId, mainDisplayNames, runsBySessionId);
  const panel = workstationPanelLabel(surface.kind);
  return owner ? `${owner} · ${panel}` : panel;
}
