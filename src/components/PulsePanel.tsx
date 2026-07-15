import { useEffect, useMemo, useState } from "react";
import { Clock, Pause, Play, Plus, RotateCw, Trash2 } from "lucide-react";
import { ensurePulseSubscription, usePulseStore } from "../stores/pulseStore";
import type { Pulse, PulseBehaviorId, PulseRunStatus } from "../ipc/pulse";

const STATUS_LABELS: Record<PulseRunStatus, string> = {
  queued: "queued",
  skipped_busy: "skipped",
  deferred: "deferred",
  running: "running",
  completed: "completed",
  failed: "failed",
  needs_review: "review",
  cancelled: "cancelled",
};

function formatTime(value: string | null) {
  if (!value) return "-";
  const date = new Date(value);
  if (Number.isNaN(date.getTime())) return value;
  return date.toLocaleString([], { month: "short", day: "numeric", hour: "numeric", minute: "2-digit" });
}

function intervalLabel(pulse: Pulse) {
  return `${pulse.intervalCount} ${pulse.intervalUnit}`;
}

function statusTone(status: PulseRunStatus) {
  if (status === "failed") return "var(--status-red)";
  if (status === "deferred" || status === "skipped_busy") return "var(--status-amber)";
  if (status === "completed" || status === "needs_review") return "var(--status-green)";
  return "var(--accent-blue)";
}

export function PulsePanel() {
  const { pulses, runs, behaviors, loaded, loading, lastError, loadSnapshot, createPulse, setEnabled, deletePulse, runNow } =
    usePulseStore();
  const [creating, setCreating] = useState(false);
  const [title, setTitle] = useState("Custom pulse");
  const [description, setDescription] = useState("");
  const [busy, setBusy] = useState<string | null>(null);

  useEffect(() => {
    ensurePulseSubscription();
  }, []);

  const availableBehavior = useMemo(
    () => behaviors.find((behavior) => behavior.id === "custom_task") ?? behaviors.find((behavior) => behavior.available),
    [behaviors],
  );
  const runningCount = pulses.filter((pulse) => pulse.enabled).length;

  async function submitCreate() {
    const behavior = availableBehavior?.id as PulseBehaviorId | undefined;
    if (!behavior || !description.trim()) return;
    setBusy("create");
    try {
      const result = await createPulse({
        title,
        behavior,
        intervalCount: 1,
        intervalUnit: "hours",
        startAtHour: new Date().getHours(),
        startAtMinute: 0,
        missedRunBehavior: "run_on_startup",
        taskDescription: description,
        deferWhenBusy: true,
        failureThreshold: 3,
        enabled: true,
      });
      if (result.ok) {
        setCreating(false);
        setDescription("");
      }
    } finally {
      setBusy(null);
    }
  }

  return (
    <section
      data-pulse-panel="true"
      data-loaded={loaded}
      data-pulses={pulses.length}
      data-runs={runs.length}
      data-running={runningCount}
      data-custom-task-type={behaviors.some((behavior) => behavior.id === "custom_task" && behavior.available)}
      className="rounded-[8px] border border-[var(--glass-border)] bg-[rgba(255,255,255,0.025)] p-4"
    >
      <div className="mb-3 flex items-center gap-2">
        <Clock size={14} className="text-[var(--accent-blue)]" />
        <div className="min-w-0 flex-1">
          <div className="text-[13px] font-semibold text-[var(--text-primary)]">Pulse</div>
          <div className="mono text-[10.5px] text-[var(--text-muted)]">
            {runningCount} running · {runs.length} ticks
          </div>
        </div>
        <button
          type="button"
          title="Refresh"
          onClick={() => void loadSnapshot()}
          className="flex h-7 w-7 items-center justify-center rounded-[7px] border border-[rgba(var(--mode-accent-rgb),0.28)] text-[var(--mode-accent)]"
        >
          <RotateCw size={13} />
        </button>
        <button
          type="button"
          title="New pulse"
          onClick={() => setCreating((value) => !value)}
          className="flex h-7 w-7 items-center justify-center rounded-[7px] border border-[rgba(var(--mode-accent-rgb),0.28)] text-[var(--mode-accent)]"
        >
          <Plus size={14} />
        </button>
      </div>

      {lastError && <div className="mb-2 text-[11px] text-[var(--status-red)]">{lastError}</div>}
      {loading && !loaded && <div className="text-[11px] text-[var(--text-muted)]">loading...</div>}

      {creating && (
        <div className="mb-3 space-y-2 border-b border-[var(--glass-border)] pb-3">
          <input
            value={title}
            onChange={(event) => setTitle(event.target.value)}
            className="w-full rounded-[7px] border border-[var(--glass-border)] bg-[rgba(255,255,255,0.035)] px-2 py-1.5 text-[12px] text-[var(--text-primary)] outline-none"
          />
          <textarea
            value={description}
            onChange={(event) => setDescription(event.target.value)}
            rows={3}
            className="w-full resize-none rounded-[7px] border border-[var(--glass-border)] bg-[rgba(255,255,255,0.035)] px-2 py-1.5 text-[12px] text-[var(--text-primary)] outline-none"
          />
          <div className="flex justify-end gap-2">
            <button
              type="button"
              onClick={() => setCreating(false)}
              className="rounded-[7px] border border-[var(--glass-border)] px-3 py-1 text-[11px] text-[var(--text-muted)]"
            >
              Cancel
            </button>
            <button
              type="button"
              onClick={() => void submitCreate()}
              disabled={!description.trim() || busy === "create"}
              className="rounded-[7px] border border-[rgba(var(--mode-accent-rgb),0.34)] px-3 py-1 text-[11px] font-semibold text-[var(--mode-accent)] disabled:opacity-40"
            >
              Save
            </button>
          </div>
        </div>
      )}

      <div className="space-y-2">
        {pulses.length === 0 ? (
          <div className="text-[11px] text-[var(--text-muted)]">No pulses</div>
        ) : (
          pulses.slice(0, 4).map((pulse) => (
            <div key={pulse.id} className="rounded-[7px] border border-[var(--glass-border)] px-3 py-2">
              <div className="flex items-start gap-2">
                <div className="min-w-0 flex-1">
                  <div className="truncate text-[12px] font-semibold text-[var(--text-primary)]">{pulse.title}</div>
                  <div className="mono mt-0.5 text-[10px] text-[var(--text-muted)]">
                    every {intervalLabel(pulse)} · next {formatTime(pulse.nextRunAt)}
                  </div>
                  {pulse.pausedReason && <div className="mt-1 text-[10.5px] text-[var(--status-red)]">{pulse.pausedReason}</div>}
                </div>
                <button
                  type="button"
                  title={pulse.enabled ? "Pause" : "Resume"}
                  onClick={() => void setEnabled(pulse.id, !pulse.enabled)}
                  className="flex h-7 w-7 items-center justify-center rounded-[7px] border border-[var(--glass-border)] text-[var(--text-secondary)]"
                >
                  {pulse.enabled ? <Pause size={12} /> : <Play size={12} />}
                </button>
                <button
                  type="button"
                  title="Run now"
                  onClick={() => void runNow(pulse.id)}
                  disabled={!pulse.enabled}
                  className="flex h-7 w-7 items-center justify-center rounded-[7px] border border-[var(--glass-border)] text-[var(--text-secondary)] disabled:opacity-40"
                >
                  <RotateCw size={12} />
                </button>
                <button
                  type="button"
                  title="Delete"
                  onClick={() => void deletePulse(pulse.id)}
                  className="flex h-7 w-7 items-center justify-center rounded-[7px] border border-[var(--glass-border)] text-[var(--text-secondary)]"
                >
                  <Trash2 size={12} />
                </button>
              </div>
            </div>
          ))
        )}
      </div>

      <div className="mt-3 border-t border-[var(--glass-border)] pt-2">
        {runs.slice(0, 4).map((run) => (
          <div key={run.id} className="flex items-center gap-2 py-1 text-[10.5px]">
            <span className="mono min-w-[74px]" style={{ color: statusTone(run.status) }}>
              {STATUS_LABELS[run.status]}
            </span>
            <span className="truncate text-[var(--text-muted)]">{formatTime(run.scheduledAt)}</span>
            {run.taskId && <span className="mono truncate text-[var(--text-muted)]">{run.taskId}</span>}
          </div>
        ))}
      </div>
    </section>
  );
}
