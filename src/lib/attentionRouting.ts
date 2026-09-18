import type { AttentionRecord } from "../ipc/sessionAttention";

/**
 * B2: where an attention record's "Open" action should take the user.
 *
 * Run-owned records (a delegated run raised the attention) route to the run's
 * split-screen surface through the `workspace-open-subagent` event. They must
 * never be opened with `loadSessionById` — a run session is not a chat-list
 * session, and treating it as one produced the phantom empty session.
 *
 * A record qualifies as run-owned only when the backend wrote the trusted
 * pair: the delegated run's id AND its parent (CAVEMAN) session. Records from
 * before `parentSessionId` existed, and non-run records, keep the chat route.
 */
export type AttentionRoute =
  | { kind: "runSurface"; parentSessionId: string; runId: string }
  | { kind: "chat"; sessionId: string };

export function routeForAttention(record: AttentionRecord): AttentionRoute {
  const runId = record.owner.runId?.trim() || record.owner.subagentId?.trim() || "";
  const parentSessionId = record.owner.parentSessionId?.trim() || "";
  if (runId.length > 0 && parentSessionId.length > 0) {
    return { kind: "runSurface", parentSessionId, runId };
  }
  return { kind: "chat", sessionId: record.owner.sessionId };
}
