export interface OwnerIdentity {
  sessionId: string;
  projectId?: string | null;
  requestId?: string | null;
  runId?: string | null;
  subagentId?: string | null;
  serverId?: string | null;
  /** B2: for run-owned records, the parent (CAVEMAN) session. Routing
   *  metadata only - ownership stays with `sessionId` (the run session). */
  parentSessionId?: string | null;
}

export interface OwnedEventEnvelope<T> {
  messageId: string;
  correlationId: string;
  causationId?: string | null;
  owner: OwnerIdentity;
  occurredAt: string;
  payload: T;
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null;
}

function isOptionalString(value: unknown): value is string | null | undefined {
  return value === undefined || value === null || typeof value === "string";
}

export function isOwnedEventEnvelope(value: unknown): value is OwnedEventEnvelope<unknown> {
  if (!isRecord(value) || !isRecord(value.owner)) return false;
  const owner = value.owner;
  if (typeof owner.sessionId !== "string" || owner.sessionId.trim().length === 0) return false;
  if (typeof value.messageId !== "string" || value.messageId.trim().length === 0) return false;
  if (typeof value.correlationId !== "string" || value.correlationId.trim().length === 0) return false;
  if (typeof value.occurredAt !== "string" || value.occurredAt.trim().length === 0) return false;
  if (!("payload" in value)) return false;

  return [
    owner.projectId,
    owner.requestId,
    owner.runId,
    owner.subagentId,
    owner.serverId,
  ].every(isOptionalString) && isOptionalString(value.causationId);
}
