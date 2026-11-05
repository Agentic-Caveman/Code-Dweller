import type { PlanArtifact, PlanArtifactSlice } from "../stores/planArtifactStore";
import type { PlanTask } from "../ipc/planGate";

export interface PlanResumeCandidate {
  plan: PlanArtifact;
  tasks: PlanTask[];
}

function planIdSuffix(planId: string): string {
  return planId.length <= 8 ? planId : `…${planId.slice(-7)}`;
}

function relativeTime(value?: string): string {
  if (!value) return "unknown time";
  const age = Date.now() - Date.parse(value);
  if (!Number.isFinite(age) || age < 0) return "just now";
  const minutes = Math.floor(age / 60_000);
  if (minutes < 1) return "just now";
  if (minutes < 60) return `${minutes}m ago`;
  const hours = Math.floor(minutes / 60);
  if (hours < 24) return `${hours}h ago`;
  return `${Math.floor(hours / 24)}d ago`;
}

function currentTask(candidate: PlanResumeCandidate): string {
  const task = candidate.tasks.find((item) => item.id === candidate.plan.currentTaskId);
  return task?.label ?? (candidate.plan.currentTaskId ? candidate.plan.currentTaskId : "not started");
}

function interruptionReason(plan: PlanArtifact): string {
  return plan.interruption?.failureMessage || plan.interruption?.failureClass || "run stopped unexpectedly";
}

export function resumablePlanCandidates(
  projections: Record<string, PlanArtifactSlice>,
  sessionId: string | null,
): PlanResumeCandidate[] {
  if (!sessionId) return [];
  return Object.values(projections)
    .flatMap((projection) => {
      const plan = projection.current;
      if (
        !plan ||
        plan.sessionId !== sessionId ||
        plan.status !== "interrupted" ||
        plan.interrupted !== true ||
        plan.interruption?.state !== "ready" ||
        !plan.interruption.checkpointId
      ) {
        return [];
      }
      return [{ plan, tasks: projection.tasks }];
    })
    .sort((left, right) => {
      const leftTime = Date.parse(left.plan.updatedAt ?? "") || 0;
      const rightTime = Date.parse(right.plan.updatedAt ?? "") || 0;
      return rightTime - leftTime || right.plan.revision - left.plan.revision;
    });
}

export function PlanResumeSelector({
  candidates,
  selected,
  onSelect,
  onResume,
  resuming = false,
  compact = false,
  resumeError = null,
}: {
  candidates: PlanResumeCandidate[];
  selected: PlanResumeCandidate | null;
  onSelect: (candidate: PlanResumeCandidate) => void;
  onResume: () => void;
  resuming?: boolean;
  compact?: boolean;
  resumeError?: string | null;
}) {
  if (candidates.length === 0) return null;
  const selectedPlan = selected ?? (candidates.length === 1 ? candidates[0] : null);
  const selectedTasks = selectedPlan?.tasks ?? [];
  const doneCount = selectedTasks.filter((task) => task.status === "done").length;

  return (
    <div
      className={compact
        ? "border-t border-[var(--glass-border)] bg-[rgba(16,16,18,0.88)] p-2.5"
        : "border-t border-[var(--glass-border)] bg-[rgba(16,16,18,0.85)] p-3 backdrop-blur"}
      data-testid="plan-resume-selector"
    >
      {candidates.length > 1 ? (
        <div className="mb-2 rounded-md border border-[var(--glass-border)] bg-[rgba(28,28,32,0.42)] p-2" data-plan-resume-options>
          <div className="mb-1.5 text-meta font-semibold uppercase tracking-wider text-[var(--text-muted)]">
            Interrupted plans in this session
          </div>
          <div className="grid gap-1">
            {candidates.map((candidate) => {
              const plan = candidate.plan;
              const isSelected = selectedPlan?.plan.planId === plan.planId && selectedPlan.plan.revision === plan.revision;
              return (
                <button
                  key={`${plan.planId}:r${plan.revision}`}
                  type="button"
                  data-plan-resume-option={plan.planId}
                  data-selected={isSelected}
                  onClick={() => onSelect(candidate)}
                  className={`rounded px-2 py-1.5 text-left text-meta hover:bg-[rgba(231,229,224,0.07)] ${isSelected ? "bg-[rgba(var(--mode-accent-rgb),0.12)] text-[var(--text-primary)]" : "text-[var(--text-secondary)]"}`}
                >
                  <span className="block truncate font-semibold">{plan.title || "Implementation plan"}</span>
                  <span className="block truncate text-[var(--text-muted)]">
                    {planIdSuffix(plan.planId)} · revision {plan.revision} · {relativeTime(plan.updatedAt)}
                  </span>
                </button>
              );
            })}
          </div>
        </div>
      ) : null}
      <div className="mb-2 text-ui leading-relaxed text-[var(--text-secondary)]">
        {selectedPlan ? (
          <>
            <div className="font-semibold text-[var(--text-primary)]">{selectedPlan.plan.title || "Implementation plan"}</div>
            <div>
              {planIdSuffix(selectedPlan.plan.planId)} · revision {selectedPlan.plan.revision} · updated {relativeTime(selectedPlan.plan.updatedAt)}
            </div>
            <div>Current: {currentTask(selectedPlan)}</div>
            <div>Interrupted: {interruptionReason(selectedPlan.plan)}</div>
            <div>{doneCount} of {selectedTasks.length} tasks done. Finished tasks will not be redone.</div>
          </>
        ) : (
          "Select an interrupted plan to resume it."
        )}
      </div>
      {resumeError ? (
        <div
          className="mb-2 rounded-md border border-[rgba(217,83,79,0.35)] bg-[rgba(217,83,79,0.08)] px-2 py-1.5 text-meta leading-relaxed text-[var(--accent-red,#d9534f)]"
          data-testid="plan-resume-error"
        >
          {resumeError}
        </div>
      ) : null}
      <button
        type="button"
        disabled={resuming || !selectedPlan}
        onClick={onResume}
        className="rounded-md border border-[rgba(var(--mode-accent-rgb),0.5)] bg-[rgba(var(--mode-accent-rgb),0.14)] px-3 py-1.5 text-xs font-semibold text-[var(--accent-orange,#e8863c)] disabled:opacity-40"
        data-testid={compact ? "plan-tasks-resume" : "plan-resume"}
      >
        {resuming ? "Resuming…" : "Resume plan"}
      </button>
    </div>
  );
}
