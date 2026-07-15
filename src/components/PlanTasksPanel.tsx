import { CircleCheck, Circle, ListChecks, Loader2, X } from "lucide-react";
import { usePlanArtifactStore } from "../stores/planArtifactStore";

// PLAN-GATE-001: glass checklist showing the accepted plan's tasks as the model
// knocks them out (screenshot-inspired "Up next / In progress / Done"
// sections). Appears on planTaskListCreated, live-updates on planTaskUpdated,
// dismissible; collapses to summary state once the run's
// implementationSummaryCreated arrives (summary shown in the Artifacts tab).
//
// Anchored to the top-right of the chat shell (inside `--chat-reflow-right`, the
// same inset the composer reflows to), so it sits at the chat's right border and
// never overlaps a docked viewport/browser panel. It does NOT contribute to the
// reflow inset, so — unlike the task board / viewport panels — it never pushes
// the composer further left.

export function PlanTasksPanel() {
  const tasks = usePlanArtifactStore((state) => state.tasks);
  const visible = usePlanArtifactStore((state) => state.tasksPanelVisible);
  const dismiss = usePlanArtifactStore((state) => state.dismissTasksPanel);

  if (!visible || tasks.length === 0) return null;

  const inProgress = tasks.filter((task) => task.status === "in_progress");
  const upNext = tasks.filter((task) => task.status === "pending");
  const done = tasks.filter((task) => task.status === "done");
  const complete = done.length === tasks.length;

  const section = (label: string, items: typeof tasks, icon: (taskId: string) => React.ReactNode) =>
    items.length === 0 ? null : (
      <div key={label}>
        <div className="px-3 pb-1 pt-2.5 text-[10px] font-semibold uppercase tracking-wider text-[var(--text-secondary)]">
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
      className="pointer-events-auto fixed top-16 z-40 flex max-h-[calc(100vh-5rem)] w-[320px] flex-col overflow-hidden rounded-[18px] border border-[var(--glass-border)] bg-[rgba(18,18,21,0.82)] shadow-2xl backdrop-blur-xl"
      style={{ right: "calc(var(--chat-reflow-right, 0px) + 16px)" }}
      data-testid="plan-tasks-panel"
      data-plan-tasks-anchor="chat-shell"
    >
      <div className="flex shrink-0 items-center gap-2 border-b border-[var(--glass-border)] bg-[rgba(18,18,21,0.92)] px-3 py-2">
        <ListChecks size={14} className="text-[var(--accent-orange,#e8863c)]" />
        <span className="text-xs font-semibold text-[var(--text-primary)]">
          Plan tasks
        </span>
        <span className="text-[10px] text-[var(--text-secondary)]">
          {done.length}/{tasks.length} done
        </span>
        {complete ? (
          <span className="rounded border border-[rgba(94,186,125,0.4)] bg-[rgba(94,186,125,0.12)] px-1.5 py-0.5 text-[9px] font-semibold text-[var(--accent-green,#5eba7d)]">
            COMPLETE
          </span>
        ) : null}
        <button
          type="button"
          onClick={dismiss}
          className="ml-auto rounded p-1 text-[var(--text-secondary)] hover:bg-[rgba(231,229,224,0.08)]"
          aria-label="Dismiss plan tasks panel"
          data-testid="plan-tasks-dismiss"
        >
          <X size={13} />
        </button>
      </div>
      <div className="min-h-0 flex-1 overflow-y-auto pb-2">
        {section("In progress", inProgress, (id) => (
          <Loader2 key={id} size={14} className="mt-px shrink-0 animate-spin text-[var(--accent-blue,#4f9dd9)]" />
        ))}
        {section("Up next", upNext, (id) => (
          <Circle key={id} size={14} className="mt-px shrink-0 text-[var(--text-secondary)]" />
        ))}
        {section("Done", done, (id) => (
          <CircleCheck key={id} size={14} className="mt-px shrink-0 text-[var(--accent-green,#5eba7d)]" />
        ))}
      </div>
    </div>
  );
}
