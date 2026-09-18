import { CircleCheck, Circle, CircleAlert, CircleX, ListChecks, Loader2, X } from "lucide-react";
import { planProjectionForSession, usePlanArtifactStore, type PlanArtifactSlice } from "../stores/planArtifactStore";
import { useFocusedSessionId, useFocusedSessionStore } from "../stores/surfaceFocusStore";
import { PlanResumeSelector, resumablePlanCandidates, type PlanResumeCandidate } from "./PlanResumeSelector";
import { useState } from "react";

// PLAN-GATE-001: glass checklist showing the accepted plan's tasks as the model
// knocks them out (screenshot-inspired "Up next / In progress / Done"
// sections). Appears on planTaskListCreated, live-updates on planTaskUpdated,
// dismissible; collapses to summary state once the run's
// implementationSummaryCreated arrives (summary shown in the Artifacts tab).
//
// Anchored to the top-right of the chat shell (inside `--chat-reflow-right`, the
// same inset the composer reflows to), so it sits at the chat's right border and
// never overlaps a docked viewport/browser panel. It does NOT contribute to the
// reflow inset, so — unlike the Subagents / viewport panels — it never pushes
// the composer further left.

export interface PlanTasksPanelViewProps {
  active?: boolean;
  current: PlanArtifactSlice["current"];
  tasks: PlanArtifactSlice["tasks"];
  projections: Record<string, PlanArtifactSlice>;
  activeSessionId: string | null;
  selectPlan: (sessionId: string | null, planId: string, revision?: number) => void;
  visible: boolean;
  dismiss: (sessionId: string | null) => void;
  resumePlan: (planId: string) => Promise<boolean>;
  resumeError?: string | null;
}

export function PlanTasksPanelView({
  active = true,
  current,
  tasks,
  projections,
  activeSessionId,
  selectPlan,
  visible,
  dismiss,
  resumePlan,
  resumeError = null,
}: PlanTasksPanelViewProps) {
  const [resuming, setResuming] = useState(false);

  if (!active || !visible || tasks.length === 0) return null;

  const inProgress = tasks.filter((task) => task.status === "in_progress");
  const upNext = tasks.filter((task) => task.status === "pending");
  const blocked = tasks.filter((task) => task.status === "blocked");
  const errored = tasks.filter((task) => task.status === "error");
  const done = tasks.filter((task) => task.status === "done");
  const needsReview = tasks.filter(
    (task) => !["in_progress", "pending", "blocked", "error", "done"].includes(task.status),
  );
  const complete = done.length === tasks.length;

  const section = (label: string, items: typeof tasks, icon: (taskId: string) => React.ReactNode) =>
    items.length === 0 ? null : (
      <div key={label}>
        <div className="px-3 pb-1 pt-2.5 text-meta font-semibold uppercase tracking-wider text-[var(--text-secondary)]">
          {label}
        </div>
        {items.map((task) => (
          <div
            key={task.id}
            className="flex items-start gap-2.5 px-3 py-1.5 text-xs text-[var(--text-primary)]"
            data-testid={`plan-task-${task.id}`}
            data-status={task.status}
          >
            {icon(task.id)}
            {/* Clamp long task descriptions so a row is only as tall as its text
                needs, capped at two lines (full text on hover); a short task
                stays a single line instead of every row ballooning. */}
            <span
              title={task.label}
              className={`line-clamp-2 leading-snug ${task.status === "done" ? "text-[var(--text-secondary)] line-through decoration-[rgba(231,229,224,0.35)]" : ""}`}
            >
              {task.label}
            </span>
          </div>
        ))}
      </div>
    );

  return (
    <div
      // Pin the top only and cap the height, so the panel is only as tall as its
      // tasks need — a short list ends after the last row, a long one grows to
      // the cap (same bottom inset as a docked panel: top 4rem + 1rem gap) and
      // the list scrolls inside.
      className="pointer-events-auto fixed top-16 z-40 flex h-[calc(100vh-5rem)] max-h-[calc(100vh-5rem)] w-[320px] flex-col overflow-hidden rounded-overlay border border-[var(--glass-border)] bg-[rgba(18,18,21,0.82)] shadow-2xl backdrop-blur-xl"
      style={{ right: "calc(var(--chat-reflow-right, 0px) + 16px)" }}
      data-testid="plan-tasks-panel"
      data-plan-tasks-anchor="chat-shell"
      data-plan-session-id={current?.sessionId ?? undefined}
      data-plan-id={current?.planId ?? undefined}
      data-plan-revision={current?.revision ?? undefined}
      data-plan-status={current?.status ?? undefined}
    >
      <div className="flex shrink-0 items-center gap-2 border-b border-[var(--glass-border)] bg-[rgba(18,18,21,0.92)] px-3 py-2">
        <ListChecks size={14} className="text-[var(--accent-orange,#e8863c)]" />
        <span className="text-xs font-semibold text-[var(--text-primary)]">
          Plan tasks
        </span>
        <span className="text-meta text-[var(--text-secondary)]">
          {done.length}/{tasks.length} done
        </span>
        {complete ? (
          <span className="rounded border border-[rgba(94,186,125,0.4)] bg-[rgba(94,186,125,0.12)] px-1.5 py-0.5 text-label font-semibold text-[var(--accent-green,#5eba7d)]">
            COMPLETE
          </span>
        ) : null}
        <button
          type="button"
          onClick={() => dismiss(activeSessionId)}
          className="ml-auto rounded p-1 text-[var(--text-secondary)] hover:bg-[rgba(231,229,224,0.08)]"
          aria-label="Dismiss plan tasks panel"
          data-testid="plan-tasks-dismiss"
        >
          <X size={13} />
        </button>
      </div>
      <div className="plan-task-list min-h-0 flex-1 overflow-y-scroll pb-2" data-testid="plan-task-list">
        {section("In progress", inProgress, (id) => (
          <Loader2 key={id} size={14} className="mt-px shrink-0 animate-spin text-[var(--accent-blue,#4f9dd9)]" />
        ))}
        {section("Blocked", blocked, (id) => (
          <CircleAlert key={id} size={14} className="mt-px shrink-0 text-[var(--accent-orange,#e8863c)]" />
        ))}
        {section("Error", errored, (id) => (
          <CircleX key={id} size={14} className="mt-px shrink-0 text-[var(--accent-red,#d9534f)]" />
        ))}
        {section("Needs review", needsReview, (id) => (
          <CircleAlert key={id} size={14} className="mt-px shrink-0 text-[var(--text-secondary)]" />
        ))}
        {section("Up next", upNext, (id) => (
          <Circle key={id} size={14} className="mt-px shrink-0 text-[var(--text-secondary)]" />
        ))}
        {section("Done", done, (id) => (
          <CircleCheck key={id} size={14} className="mt-px shrink-0 text-[var(--accent-green,#5eba7d)]" />
        ))}
      </div>
      {(() => {
        const candidates = resumablePlanCandidates(projections, activeSessionId);
        const selected: PlanResumeCandidate | null = candidates.find(
          (candidate) => candidate.plan.planId === current?.planId && candidate.plan.revision === current?.revision,
        ) ?? (candidates.length === 1 ? candidates[0] : null);
        return (
          <PlanResumeSelector
            candidates={candidates}
            selected={selected}
            compact
            onSelect={(candidate) => selectPlan(activeSessionId, candidate.plan.planId, candidate.plan.revision)}
            onResume={() => {
              if (!selected) return;
              selectPlan(activeSessionId, selected.plan.planId, selected.plan.revision);
              setResuming(true);
              void resumePlan(selected.plan.planId).finally(() => setResuming(false));
            }}
            resuming={resuming}
            resumeError={resumeError}
          />
        );
      })()}
    </div>
  );
}

export function PlanTasksPanel({ active = true }: { active?: boolean }) {
  const activeSessionId = useFocusedSessionId();
  const projection = usePlanArtifactStore((state) => planProjectionForSession(state, activeSessionId));
  const current = projection.current;
  const tasks = projection.tasks;
  const projections = usePlanArtifactStore((state) => state.projections);
  const selectPlan = usePlanArtifactStore((state) => state.selectPlan);
  const visible = projection.tasksPanelVisible;
  const dismiss = usePlanArtifactStore((state) => state.dismissTasksPanel);
  const focusedStore = useFocusedSessionStore();
  const resumePlan = focusedStore((state) => state.resumePlan);
  const resumeError = focusedStore((state) => state.lastError);

  return (
    <PlanTasksPanelView
      active={active}
      current={current}
      tasks={tasks}
      projections={projections}
      activeSessionId={activeSessionId}
      selectPlan={selectPlan}
      visible={visible}
      dismiss={dismiss}
      resumePlan={resumePlan}
      resumeError={resumeError}
    />
  );
}
