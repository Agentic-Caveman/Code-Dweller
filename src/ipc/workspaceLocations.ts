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
  return invoke<AdditionalWritableLocation>(WORKSPACE_LOCATIONS_COMMANDS.add, {
    workspaceRoot,
    path,
  });
}

export async function removeAdditionalWritableLocation(
  workspaceRoot: string,
  path: string,
): Promise<boolean> {
  return invoke<boolean>(WORKSPACE_LOCATIONS_COMMANDS.remove, {
    workspaceRoot,
    path,
  });
}
