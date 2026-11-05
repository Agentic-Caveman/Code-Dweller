import type { AgentRunSession, TakeoverDependencyBlocker } from "../ipc/agentRuns";

/** A failed review can be settled only when the backend identifies the child
 * as an actual shared member/pending result of the current takeover epoch.
 * The backend revalidates this on mutation; this is strictly a UI projection. */
export function failedSharedTakeoverChildren(
  runs: AgentRunSession[],
  blockers: TakeoverDependencyBlocker[],
  takeoverRunId: string,
): AgentRunSession[] {
  const blocked = new Set(blockers
    .filter((blocker) => blocker.kind === "shared_member" || blocker.kind === "pending_shared_result")
    .map((blocker) => blocker.ownerSessionId)
    .filter((id): id is string => Boolean(id)));
  return runs.filter((run) => run.sessionId !== takeoverRunId
    && (run.run.status === "failed" || run.run.status === "stopped")
    && blocked.has(run.sessionId));
}

interface TakeoverGroup {
  group: { id: string; activeId: string; tabs: Array<{ id: string; kind: string; resourceId?: string | null }> };
}

/** At most one tile receives a run's error, even when two groups mirror it. */
export function takeoverActionErrorGroupId(groups: TakeoverGroup[], runId: string | null): string | null {
  if (!runId) return null;
  for (const { group } of groups) {
    const active = group.tabs.find((tab) => tab.id === group.activeId) ?? group.tabs[0];
    if (active?.kind === "subagent" && active.resourceId === runId) return group.id;
  }
  return null;
}
