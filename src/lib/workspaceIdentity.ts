/**
 * P9.1 identity rules: physical worker paths are legitimate operational and
 * diagnostic data, but they must never become the user's primary ownership
 * identity or normal UI detail. Takeover custody legitimately reroutes a
 * parent chat's workspace root into the run's private checkout; when that
 * happens the primary label is the run's backend display name and the physical
 * worker root is withheld from ordinary UI surfaces.
 */

/** A workspace root as a human should read it: the final path segment. */
export function rootLabel(path: string): string {
  const parts = path.split(/[\\/]/).filter(Boolean);
  return parts.length > 0 ? parts[parts.length - 1] : path;
}

export interface WorkspacePrimaryIdentity {
  /** The visible primary identity text — always logical, never a raw path. */
  label: string;
  /** User-owned project root for normal tooltip detail; null for private worker roots. */
  physicalPath: string | null;
}

/**
 * Primary identity for a workspace whose root may be a private worker
 * checkout. `takenOverRunDisplayName` comes from the backend-owned custody
 * marker plus the run's durable display name; when present, the run is the
 * identity and the internal worker root is withheld. Without it, the user's
 * own project keeps its readable leaf label and may expose its project path as
 * ordinary tooltip detail.
 */
export function workspacePrimaryLabel(
  workspaceRoot: string | null | undefined,
  takenOverRunDisplayName: string | null | undefined,
): WorkspacePrimaryIdentity {
  if (workspaceRoot && takenOverRunDisplayName) {
    return {
      label: `${takenOverRunDisplayName} — private workspace (taken over)`,
      // Internal worker roots are not normal UI identity/detail. Keep them out
      // of hover text too; diagnostics can retrieve physical roots elsewhere.
      physicalPath: null,
    };
  }
  if (workspaceRoot) {
    return { label: rootLabel(workspaceRoot), physicalPath: workspaceRoot };
  }
  return { label: "No project folder", physicalPath: null };
}
