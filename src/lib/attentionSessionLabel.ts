import type { SessionMetadata } from "../ipc/sessions";
import type { OwnerIdentity } from "./sessionIdentity";

export interface AttentionLabelSources {
  /** Full session catalog, including run rows with their durable run identity. */
  getCatalog: () => Promise<SessionMetadata[]>;
}

/**
 * P9.1: attention toasts headline a logical session label. Raw session ids
 * stay internal/diagnostic and are never the normal headline. Run-owned
 * records compose the backend ownership label ("CAVEMAN 2 · CODING 3") the
 * same way the backend composes full display names; main agents use their
 * durable Main Agent display name. Unknown sessions and catalog failures
 * project absence (null) rather than a raw id — the toast then falls back to
 * its internal id rendering, which is a degraded diagnostic, not a claim.
 */
export async function attentionSessionLabel(
  owner: OwnerIdentity,
  sources: AttentionLabelSources,
): Promise<string | null> {
  let catalog: SessionMetadata[];
  try {
    catalog = await sources.getCatalog();
  } catch {
    return null;
  }
  const row = catalog.find((session) => session.sessionId === owner.sessionId);
  if (!row) return null;
  if (row.run) {
    const parent = catalog.find(
      (session) => session.sessionId === row.run?.parentSessionId,
    );
    const parentLabel = parent?.mainAgentDisplayName ?? null;
    return parentLabel ? `${parentLabel} · ${row.run.displayName}` : row.run.displayName;
  }
  return row.mainAgentDisplayName ?? row.title ?? null;
}
