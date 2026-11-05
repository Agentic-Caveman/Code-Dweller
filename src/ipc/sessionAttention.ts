import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { invoke } from "../diagnostics/transitionInstrumentation";
import { isOwnedEventEnvelope, type OwnedEventEnvelope } from "../lib/sessionIdentity";

export type AttentionKind = "workCompleted" | "workWaiting" | "workFailed" | "permissionRequired";

export interface AttentionRecord {
  attentionId: string;
  owner: OwnedEventEnvelope<unknown>["owner"];
  kind: AttentionKind;
  title: string;
  bodyPreview: string;
  targetPanel?: string | null;
  createdAt: string;
  readAt?: string | null;
  resolvedAt?: string | null;
}

export const SESSION_ATTENTION_UPDATED_EVENT = "session-attention-updated";

export function listSessionAttention(sessionId: string): Promise<AttentionRecord[]> {
  return invoke<AttentionRecord[]>("session_attention_list", { sessionId });
}

/** Seeds many sessions in one round-trip; see `session_attention_list_many`. */
export function listSessionAttentionMany(
  sessionIds: string[],
): Promise<Record<string, AttentionRecord[]>> {
  return invoke<Record<string, AttentionRecord[]>>("session_attention_list_many", { sessionIds });
}

export function markSessionAttentionRead(sessionId: string, attentionId: string): Promise<boolean> {
  return invoke<boolean>("session_attention_read", { sessionId, attentionId });
}

export function listenSessionAttention(
  handler: (envelope: OwnedEventEnvelope<AttentionRecord>) => void,
): Promise<UnlistenFn> {
  return listen<unknown>(SESSION_ATTENTION_UPDATED_EVENT, (event) => {
    if (!isOwnedEventEnvelope(event.payload)) return;
    const envelope = event.payload as OwnedEventEnvelope<AttentionRecord>;
    if (!isAttentionRecord(envelope.payload)) return;
    handler(envelope);
  });
}

function isAttentionRecord(value: unknown): value is AttentionRecord {
  if (!value || typeof value !== "object") return false;
  const record = value as Record<string, unknown>;
  return (
    typeof record.attentionId === "string" &&
    record.attentionId.trim().length > 0 &&
    typeof record.title === "string" &&
    typeof record.bodyPreview === "string" &&
    typeof record.createdAt === "string" &&
    ["workCompleted", "workWaiting", "workFailed", "permissionRequired"].includes(String(record.kind))
  );
}
