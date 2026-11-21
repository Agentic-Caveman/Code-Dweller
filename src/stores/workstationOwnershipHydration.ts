import type { AgentRunSession } from "../ipc/agentRuns";
import { openSessionStore } from "./chatHistoryStore";
import { resolveRunOwnersFromMainRosters } from "./agentRunStore";
import { listSessionCatalog } from "./sessionCatalog";
import {
  sessionSurfaceRoutingId,
  type WorkspaceSurface,
} from "./workspaceLayoutStore";
import type { WorkstationRunIdentity } from "./workstationSurfaceLabels";

/** Read-only catalog projection of persisted Main-Agent handles. */
export async function loadCatalogMainDisplayNames(): Promise<Map<string, string>> {
  const names = new Map<string, string>();
  for (const session of await listSessionCatalog()) {
    const displayName = session.mainAgentDisplayName?.trim();
    if (displayName) names.set(session.sessionId, displayName);
  }
  return names;
}

/**
 * Recover run ownership for restored workstation surfaces without ever using an
 * unresolved run id as a parent-roster key.
 *
 * Catalog rows for delegated runs provide their immutable `parentSessionId`.
 * When that parent is a legacy pre-identity Main session, loading the parent is
 * the authoritative Task-1 migration boundary: the backend assigns its durable
 * Main handle iff the session is genuinely Main-eligible. Only a parent that
 * comes back with such a persisted handle becomes a roster candidate.
 *
 * `mainDisplayNames` is intentionally updated with any handle discovered by
 * that lazy parent hydration so the caller can derive the full hierarchy in
 * the same pass. The opened parent store also joins the normal registry, which
 * gives React callers their ordinary refresh signal.
 */
export async function resolveWorkstationSurfaceRunOwners(
  surfaces: readonly WorkspaceSurface[],
  sessionBySurface: Readonly<Record<string, string | null | undefined>>,
  mainDisplayNames: Map<string, string>,
  knownRunIdentities: ReadonlyMap<string, WorkstationRunIdentity>,
  knownPulseSessionIds: ReadonlySet<string> = new Set(),
): Promise<Map<string, AgentRunSession>> {
  const provenMainParentIds = new Set(mainDisplayNames.keys());
  for (const surface of surfaces) {
    if (surface.kind !== "main") continue;
    const id = sessionBySurface[sessionSurfaceRoutingId(surface.id)] ?? surface.resourceId;
    if (id) provenMainParentIds.add(id);
  }

  const unresolvedRunOwnerIds = new Set<string>();
  for (const surface of surfaces) {
    if (surface.kind === "subagent") {
      if (surface.resourceId && !knownRunIdentities.has(surface.resourceId)) {
        unresolvedRunOwnerIds.add(surface.resourceId);
      }
      continue;
    }
    if (surface.kind === "main" || !surface.ownerSessionId) continue;
    // Automation sessions are first-class owners, not missing Subagent runs.
    // The prefix prevents a startup race before the Pulse snapshot arrives.
    if (knownPulseSessionIds.has(surface.ownerSessionId) || surface.ownerSessionId.startsWith("sess-pulse-")) continue;
    if (!provenMainParentIds.has(surface.ownerSessionId)
      && !knownRunIdentities.has(surface.ownerSessionId)) {
      unresolvedRunOwnerIds.add(surface.ownerSessionId);
    }
  }
  if (unresolvedRunOwnerIds.size === 0) return new Map();

  // Geometry changes do not require reading every session from disk. Only
  // unresolved owners need the catalog, including legacy parent migration.
  const catalog = await listSessionCatalog();
  for (const session of catalog) {
    const displayName = session.mainAgentDisplayName?.trim();
    if (displayName) {
      mainDisplayNames.set(session.sessionId, displayName);
      provenMainParentIds.add(session.sessionId);
      unresolvedRunOwnerIds.delete(session.sessionId);
    }
  }
  if (unresolvedRunOwnerIds.size === 0) return new Map();

  const catalogById = new Map(catalog.map((session) => [session.sessionId, session]));
  for (const runSessionId of unresolvedRunOwnerIds) {
    const parentSessionId = catalogById.get(runSessionId)?.run?.parentSessionId?.trim();
    if (!parentSessionId || provenMainParentIds.has(parentSessionId)) continue;
    try {
      const parentStore = await openSessionStore(parentSessionId);
      const displayName = parentStore.getState().mainAgentDisplayName?.trim();
      if (!displayName) continue;
      mainDisplayNames.set(parentSessionId, displayName);
      provenMainParentIds.add(parentSessionId);
    } catch {
      // A missing/non-Main parent cannot establish workstation ownership.
    }
  }

  return resolveRunOwnersFromMainRosters(unresolvedRunOwnerIds, provenMainParentIds);
}
