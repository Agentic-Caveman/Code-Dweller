import { invoke } from "../diagnostics/transitionInstrumentation";

// SEC-PERSIST-001 (Phase 4): typed host-persistence broker IPC. The broker is the
// authority for persistence approval/execution; this is only the thin renderer
// bridge that lists pending reviews and relays the user's approve/deny decision.

export type PersistenceKind = "scheduled-task" | "service" | "startup-entry" | "registry-run";

export interface PendingPersistence {
  requestId: string;
  sessionId?: string | null;
  kind: PersistenceKind;
  name: string;
  command: string;
  trigger?: string | null;
  location?: string | null;
  justification: string;
  origin: string;
  createdAt: string;
}

export interface PersistenceResolveView {
  requestId: string;
  approved: boolean;
  executed: boolean;
  ok: boolean;
  detail: string;
}

const HOST_PERSISTENCE_COMMANDS = {
  listPending: "host_persistence_list_pending",
  resolve: "host_persistence_resolve",
} as const;

/** Persistence requests awaiting explicit user review. */
export async function hostPersistenceListPending(sessionId?: string | null): Promise<PendingPersistence[]> {
  return invoke<PendingPersistence[]>(HOST_PERSISTENCE_COMMANDS.listPending, {
    sessionId: sessionId ?? null,
  });
}

/**
 * Resolve a pending persistence review. Approval establishes the trusted
 * `UserApprovedBroker` origin in the backend and runs the broker-owned executor;
 * denial records the decision. The renderer never executes persistence itself.
 */
export async function hostPersistenceResolve(
  requestId: string,
  approved: boolean,
  sessionId?: string | null,
): Promise<PersistenceResolveView> {
  return invoke<PersistenceResolveView>(HOST_PERSISTENCE_COMMANDS.resolve, {
    requestId,
    approved,
    sessionId: sessionId ?? null,
  });
}
