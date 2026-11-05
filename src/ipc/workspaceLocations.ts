import { invoke } from "../diagnostics/transitionInstrumentation";

/**
 * Additional writable locations: user-selected folders the agent may write
 * to on top of the effective workspace. These are filesystem capabilities
 * only — never project roots, never workspace composition (no R/M/Wi, git
 * integration, or ownership change). The store is backend-owned; the UI can
 * only add/remove through these commands.
 */
export const WORKSPACE_LOCATIONS_COMMANDS = {
  list: "additional_writable_locations_list",
  add: "additional_writable_locations_add",
  remove: "additional_writable_locations_remove",
} as const;

export interface AdditionalWritableLocation {
  path: string;
  addedAt: string;
}

export const WRITABLE_LOCATIONS_CHANGED = "codedweller:writable-locations-changed";

function notifyLocationsChanged(workspaceRoot: string) {
  if (typeof window !== "undefined") {
    window.dispatchEvent(new CustomEvent(WRITABLE_LOCATIONS_CHANGED, { detail: workspaceRoot }));
  }
}

export async function listAdditionalWritableLocations(
  workspaceRoot: string,
): Promise<AdditionalWritableLocation[]> {
  return invoke<AdditionalWritableLocation[]>(WORKSPACE_LOCATIONS_COMMANDS.list, {
    workspaceRoot,
  });
}

export async function addAdditionalWritableLocation(
  workspaceRoot: string,
  path: string,
): Promise<AdditionalWritableLocation> {
  const location = await invoke<AdditionalWritableLocation>(WORKSPACE_LOCATIONS_COMMANDS.add, {
    workspaceRoot,
    path,
  });
  notifyLocationsChanged(workspaceRoot);
  return location;
}

export async function removeAdditionalWritableLocation(
  workspaceRoot: string,
  path: string,
): Promise<boolean> {
  const removed = await invoke<boolean>(WORKSPACE_LOCATIONS_COMMANDS.remove, {
    workspaceRoot,
    path,
  });
  notifyLocationsChanged(workspaceRoot);
  return removed;
}
