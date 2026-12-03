import { useEffect, useMemo, useState } from "react";
import { agentRunRosterFor, agentRunsFor, useAgentRunStore } from "../../stores/agentRunStore";
import { permissionRequestsForSession, usePermissionStore } from "../../stores/permissionStore";
import { classifyRun, toWorkspaceRunInput } from "../../lib/workspacePanelProjection";
import {
  isActivelyRunningRun,
  isPausedRun,
  isTerminalRun,
  needsParent,
  runStatusLabel,
  type AgentRunSession,
} from "../../ipc/agentRuns";

/** How many finished runs stay visible before the rest collapse. */
const COLLAPSED_LIMIT = 6;

function statusTone(session: AgentRunSession): string {
  const { status } = session.run;
  if (status === "failed") return "var(--status-red)";
  if (needsParent(status)) return "var(--accent-gold)";
  if (isPausedRun(status)) return "var(--text-muted)";
  if (isTerminalRun(status)) return "var(--text-muted)";
  return "rgb(var(--mode-accent-rgb))";
}

function elapsed(since: string): string {
  const started = Date.parse(since);
  if (Number.isNaN(started)) return "";
  const seconds = Math.max(0, Math.round((Date.now() - started) / 1000));
  if (seconds < 60) return `${seconds}s`;
  const minutes = Math.floor(seconds / 60);
  if (minutes < 60) return `${minutes}m ${seconds % 60}s`;
  return `${Math.floor(minutes / 60)}h ${minutes % 60}m`;
}

/**
 * The Subagents section of the environment rail.
 *
 * Every row is a real Subagent session. Clicking one opens that session, not a
 * reconstruction of it. The list stays compact and grows only as runs appear:
 * finished runs collapse rather than disappearing, so a completed run remains
 * readable for as long as its session exists.
 */
export function AgentRunRail({
  parentSessionId,
  onOpenRun,
  showHeading = true,
  compactHistory,
}: {
  parentSessionId: string;
  onOpenRun: (runId: string) => void;
  showHeading?: boolean;
  /**
   * Completed, fully resolved runs sit behind one "N completed" control rather
   * than beside live and actionable work. The open state is the caller's, so
   * it can be the session's remembered disclosure choice.
   */
  compactHistory?: { open: boolean; onToggle: (open: boolean) => void };
}) {
  // The parent whose roster this lists is a prop; the rail renders inside a
  // surface and inside the dashboard, and only the caller knows which.
  const runs = useAgentRunStore((state) => agentRunsFor(state, parentSessionId));
  const error = useAgentRunStore((state) => agentRunRosterFor(state, parentSessionId).lastError);
  const pendingPermissions = usePermissionStore((state) => state.requestsBySession);
  const [expanded, setExpanded] = useState(false);
  // B2: derived from the same pending-permission state the prompt surfaces
  // use (live permission events) - no polling loop, no second source of truth.
  const pendingApprovalByRun = useMemo(() => {
    const byRun = new Map<string, number>();
    for (const session of runs) {
      const count = permissionRequestsForSession({ requestsBySession: pendingPermissions }, session.sessionId).length;
      if (count > 0) byRun.set(session.sessionId, count);
    }
    return byRun;
  }, [runs, pendingPermissions]);

  // A working run's elapsed time has to keep moving; nothing else here ticks.
  const [, setTick] = useState(0);
  const anyLive = runs.some((session) => isActivelyRunningRun(session.run.status));
  useEffect(() => {
    if (!anyLive) return undefined;
    const timer = window.setInterval(() => setTick((value) => value + 1), 1000);
    return () => window.clearInterval(timer);
  }, [anyLive]);

  const historical = useMemo(
    () => (compactHistory
      ? runs.filter((session) => classifyRun(toWorkspaceRunInput(session)).lifecycle === "historical")
      : []),
    [compactHistory, runs],
  );
  const { shown, hidden } = useMemo(() => {
    if (compactHistory) {
      // Live and actionable work leads; history follows only when asked for.
      const live = runs.filter((session) => !historical.includes(session));
      return { shown: compactHistory.open ? [...live, ...historical] : live, hidden: 0 };
    }
    if (expanded || runs.length <= COLLAPSED_LIMIT) {
      return { shown: runs, hidden: 0 };
    }
    const live = runs.filter((session) => isActivelyRunningRun(session.run.status));
    const finished = runs.filter((session) => !isActivelyRunningRun(session.run.status));
    const room = Math.max(0, COLLAPSED_LIMIT - live.length);
    return { shown: [...live, ...finished.slice(0, room)], hidden: finished.length - room };
  }, [compactHistory, expanded, historical, runs]);

  if (runs.length === 0) {
    return null;
  }

  return (
    <section data-agent-run-rail="true" data-parent-session-id={parentSessionId} data-run-count={runs.length} className="flex flex-col">
      {showHeading && (
        <div className="px-1 pb-1.5 text-label font-semibold uppercase tracking-wide text-[var(--text-muted)]">
          Subagents
        </div>
      )}
      {error && <div className="px-1 pb-1 text-label text-[var(--status-red)]">{error}</div>}
      <div className="flex flex-col">
        {shown.map((session) => (
          <button
            key={session.sessionId}
            type="button"
            data-agent-run={session.sessionId}
            data-run-status={session.run.status}
            onClick={() => onOpenRun(session.sessionId)}
            className="group flex items-center gap-2 rounded-control px-1.5 py-1 text-left hover:bg-[rgba(255,255,255,0.04)]"
          >
            <span
              aria-hidden
              className="size-2 shrink-0 rounded-full"
              style={{ background: statusTone(session) }}
            />
            <span className="min-w-0 flex-1 truncate text-ui text-[var(--text-primary)]">
              {session.run.displayName}
            </span>
            <span className="shrink-0 text-label text-[var(--text-muted)]">
              {runStatusLabel(session.run)}
            </span>
            {(pendingApprovalByRun.get(session.sessionId) ?? 0) > 0 && (
              <span
                data-run-pending-permission={session.sessionId}
                title="Waiting for your approval"
                className="mono shrink-0 rounded-[var(--r-sm)] border border-[rgba(var(--mode-accent-rgb),0.4)] bg-[rgba(var(--mode-accent-rgb),0.12)] px-1.5 py-0.5 text-micro font-semibold text-[var(--mode-accent)]"
              >
                {pendingApprovalByRun.get(session.sessionId)} approval{(pendingApprovalByRun.get(session.sessionId) ?? 0) === 1 ? "" : "s"}
              </span>
            )}
            {/* P9.3: blocking operational truth surfaces in the rail itself,
                straight from the backend projection — fallout must be
                impossible to miss and failed cleanup must not hide behind a
                log file. */}
            {session.run.fallout?.disposition === "unresolved" && (
              <span
                data-run-fallout={session.sessionId}
                title="Unresolved command effects remain in the result history; private workspace release is tracked separately"
                className="shrink-0 rounded-[var(--r-sm)] border border-[rgba(201,76,76,0.55)] bg-[rgba(120,32,32,0.25)] px-1.5 py-0.5 text-micro font-semibold text-[var(--status-red)]"
              >
                fallout
              </span>
            )}
            {session.run.cleanup?.status === "failed" && (
              <span
                data-run-cleanup-failed={session.sessionId}
                title="Workspace cleanup failed — the private workspace is retained for retry"
                className="shrink-0 rounded-[var(--r-sm)] border border-[rgba(201,168,76,0.5)] bg-[rgba(201,168,76,0.12)] px-1.5 py-0.5 text-micro font-semibold text-[var(--accent-gold)]"
              >
                cleanup
              </span>
            )}
            {isActivelyRunningRun(session.run.status) && (
              <span className="mono shrink-0 text-micro text-[var(--text-muted)]">
                {elapsed(session.run.lastActivityAt)}
              </span>
            )}
          </button>
        ))}
      </div>
      {compactHistory && historical.length > 0 && (
        <button
          type="button"
          data-agent-run-history-toggle
          aria-expanded={compactHistory.open}
          onClick={() => compactHistory.onToggle(!compactHistory.open)}
          className="px-1.5 py-1 text-left text-label text-[var(--text-muted)] hover:text-[var(--text-secondary)]"
        >
          {compactHistory.open ? "Hide completed" : `${historical.length} completed`}
        </button>
      )}
      {hidden > 0 && (
        <button
          type="button"
          onClick={() => setExpanded(true)}
          className="px-1.5 py-1 text-left text-label text-[var(--text-muted)] hover:text-[var(--text-secondary)]"
        >
          Show {hidden} more
        </button>
      )}
      {expanded && runs.length > COLLAPSED_LIMIT && (
        <button
          type="button"
          onClick={() => setExpanded(false)}
          className="px-1.5 py-1 text-left text-label text-[var(--text-muted)] hover:text-[var(--text-secondary)]"
        >
          Show less
        </button>
      )}
    </section>
  );
}
