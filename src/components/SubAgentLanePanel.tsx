import { useEffect } from "react";
import { ChevronRight, Rows3 } from "lucide-react";
import { useTaskBoardStore } from "../stores/taskBoardStore";
import type { AgentLaneRecord } from "../ipc/subAgents";

function laneStatusLabel(status: AgentLaneRecord["status"]) {
  return status.replace(/_/g, " ").toUpperCase();
}

export function SubAgentLanePanel() {
  const lanes = useTaskBoardStore((state) => state.subAgentLanes);
  const loaded = useTaskBoardStore((state) => state.subAgentLoaded);
  const loading = useTaskBoardStore((state) => state.loading);
  const error = useTaskBoardStore((state) => state.lastError);
  const planSummary = useTaskBoardStore((state) => state.subAgentPlanSummary);
  const load = useTaskBoardStore((state) => state.loadSubAgentSnapshot);
  const completedCollapsed = lanes
    .filter((lane) => lane.status === "completed")
    .every((lane) => lane.collapsed);
  const activePreserved = lanes.some((lane) => lane.status === "active" && !lane.collapsed);
  const labelsCorrect = lanes.every((lane) => lane.soulLabel.endsWith(".md"));

  useEffect(() => {
    void load().catch(() => undefined);
  }, [load]);

  return (
    <section
      data-sub-agent-lane-panel="true"
      data-loaded={loaded}
      data-lane-count={lanes.length}
      data-labels-correct={labelsCorrect}
      data-completed-collapsed={completedCollapsed}
      data-active-preserved={activePreserved}
      data-plan-summary={Boolean(planSummary)}
      className="rounded-[8px] border border-[var(--glass-border)] bg-[rgba(22,22,25,0.42)] p-3.5"
    >
      <div className="mb-3 flex items-center justify-between gap-3">
        <div className="flex items-center gap-2">
          <Rows3 size={15} className="text-[var(--accent-blue)]" />
          <div>
            <div className="text-[13px] font-semibold text-[var(--text-primary)]">Sub-Agent Lanes</div>
            <div className="mono mt-0.5 text-[9.5px] text-[var(--text-muted)]">{lanes.length} lanes</div>
          </div>
        </div>
        <button
          type="button"
          title="Refresh sub-agent lanes"
          onClick={() => void load().catch(() => undefined)}
          className="rounded-[6px] border border-[var(--border)] px-2 py-1 text-[10.5px] font-semibold text-[var(--text-secondary)]"
        >
          Refresh
        </button>
      </div>
      {loading && <div className="py-2 text-[11px] text-[var(--text-muted)]">Loading...</div>}
      {error && <div className="py-2 text-[11px] text-[var(--status-red)]">{error}</div>}
      {!loading && lanes.length === 0 && (
        <div className="py-2 text-[11px] text-[var(--text-muted)]">No delegated lanes yet.</div>
      )}
      <div className="flex flex-col gap-2">
        {lanes.map((lane) => (
          <article
            key={`${lane.agentId}-${lane.taskId}`}
            data-sub-agent-lane={lane.agentId}
            data-soul-label={lane.soulLabel}
            data-lane-status={lane.status}
            data-collapsed={lane.collapsed}
            className="rounded-[7px] border border-[rgba(79,157,217,0.24)] bg-[rgba(17,17,20,0.38)] px-3 py-2.5"
          >
            <div className="flex items-center gap-2">
              <ChevronRight size={13} className={lane.collapsed ? "text-[var(--text-muted)]" : "text-[var(--accent-blue)]"} />
              <span className="mono min-w-0 flex-1 truncate text-[10.5px] font-semibold text-[var(--text-primary)]">
                {lane.soulLabel}
              </span>
              <span className="mono text-[8.5px] font-semibold text-[var(--text-secondary)]">
                {laneStatusLabel(lane.status)}
              </span>
            </div>
            {!lane.collapsed && (
              <div className="mono mt-1.5 truncate pl-5 text-[9.5px] text-[var(--text-muted)]">{lane.taskId}</div>
            )}
          </article>
        ))}
      </div>
      {planSummary && (
        <div className="mt-3 line-clamp-3 rounded-[7px] border border-[rgba(201,168,76,0.22)] bg-[rgba(201,168,76,0.06)] px-3 py-2 text-[11px] font-semibold leading-[1.45] text-[var(--accent-gold)]">
          {planSummary}
        </div>
      )}
    </section>
  );
}
