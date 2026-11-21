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
  | {
      kind: "backgroundTask";
      sessionId: string;
      jobId: string;
      requestId?: string;
      parentSessionId?: string;
    }
  | { kind: "runSurface"; parentSessionId: string; runId: string }
  | { kind: "chat"; sessionId: string };

export function routeForAttention(record: AttentionRecord): AttentionRoute {
  const backgroundJobId = record.attentionId.startsWith("background-job:")
    ? record.attentionId.slice("background-job:".length).trim()
    : "";
  if (backgroundJobId) {
    const requestId = record.owner.requestId?.trim() || undefined;
    const parentSessionId = record.owner.parentSessionId?.trim() || undefined;
    return {
      kind: "backgroundTask",
      sessionId: record.owner.sessionId,
      jobId: backgroundJobId,
      ...(requestId ? { requestId } : {}),
      ...(parentSessionId ? { parentSessionId } : {}),
    };
  }
  const runId = record.owner.runId?.trim() || record.owner.subagentId?.trim() || "";
  const parentSessionId = record.owner.parentSessionId?.trim() || "";
  if (runId.length > 0 && parentSessionId.length > 0) {
    return { kind: "runSurface", parentSessionId, runId };
  }
  return { kind: "chat", sessionId: record.owner.sessionId };
}

export interface BackgroundTaskRouteCandidate {
  sessionId: string;
  jobId: string;
  handle: string;
  requestId: string;
}

/** Resolves an attention job only inside the trusted owner session. */
export function backgroundTaskForRoute(
  route: AttentionRoute,
  jobs: BackgroundTaskRouteCandidate[],
): BackgroundTaskRouteCandidate | null {
  if (route.kind !== "backgroundTask") return null;
  return jobs.find((job) =>
    job.sessionId === route.sessionId
    && job.jobId === route.jobId
    && (!route.requestId || job.requestId === route.requestId)
    && job.handle.trim().length > 0,
  ) ?? null;
}
