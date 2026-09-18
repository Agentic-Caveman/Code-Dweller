import { useCallback, useEffect, useMemo, useState } from "react";
import { Clock, Pause, Play, Plus, RotateCw, Trash2 } from "lucide-react";
import { ensurePulseSubscription, usePulseStore } from "../stores/pulseStore";
import type { Pulse, PulseBehaviorId, PulseRunStatus } from "../ipc/pulse";
import { useModelCatalogStore } from "../models/modelCatalogStore";
import { openSessionInFocusedSurface } from "../stores/sessionCatalog";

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
  const [intervalCount, setIntervalCount] = useState(1);
  const [intervalUnit, setIntervalUnit] = useState<"minutes" | "hours" | "days">("hours");
  const [modelKey, setModelKey] = useState("");
  const [permissionMode, setPermissionMode] = useState<"" | "autonomous" | "fafo">("");
  const [busy, setBusy] = useState<string | null>(null);
  const models = useModelCatalogStore((state) => state.catalog.models);
  // Opening a session from Pulse targets the surface on screen. Presentation
  // choice about where to open, not an ownership claim about the session.
  const loadSessionById = useCallback(async (sessionId: string) => {
    await openSessionInFocusedSurface(sessionId);
  }, []);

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
    const model = useModelCatalogStore.getState().catalog.modelsByKey[modelKey];
    if (!behavior || !description.trim() || !model || !permissionMode) return;
    setBusy("create");
    try {
      const result = await createPulse({
        title,
        behavior,
        intervalCount,
        intervalUnit,
        startAtHour: new Date().getHours(),
        startAtMinute: 0,
        missedRunBehavior: "run_on_startup",
        taskDescription: description,
        modelBinding: {
          kind: model.kind,
          providerId: model.providerId,
          modelId: model.modelId,
          contextMax: model.contextMax ?? 1,
        },
        permissionMode,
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
      className="rounded-panel border border-[var(--glass-border)] bg-[rgba(255,255,255,0.025)] p-4"
    >
      <div className="mb-3 flex items-center gap-2">
        <Clock size={14} className="text-[var(--accent-blue)]" />
        <div className="min-w-0 flex-1">
          <div className="text-subhead font-semibold text-[var(--text-primary)]">Pulse</div>
          <div className="mono text-meta text-[var(--text-muted)]">
            {runningCount} running · {runs.length} ticks
          </div>
        </div>
        <button
          type="button"
          title="Refresh"
          onClick={() => void loadSnapshot()}
          className="flex h-7 w-7 items-center justify-center rounded-panel border border-[rgba(var(--mode-accent-rgb),0.28)] text-[var(--mode-accent)]"
        >
          <RotateCw size={13} />
        </button>
        <button
          type="button"
          title="New pulse"
          onClick={() => setCreating((value) => !value)}
          className="flex h-7 w-7 items-center justify-center rounded-panel border border-[rgba(var(--mode-accent-rgb),0.28)] text-[var(--mode-accent)]"
        >
          <Plus size={14} />
        </button>
      </div>

      {lastError && <div className="mb-2 text-ui text-[var(--status-red)]">{lastError}</div>}
      {loading && !loaded && <div className="text-ui text-[var(--text-muted)]">loading...</div>}

      {creating && (
        <div className="mb-3 space-y-2 border-b border-[var(--glass-border)] pb-3">
          <input
            value={title}
            onChange={(event) => setTitle(event.target.value)}
            className="w-full rounded-panel border border-[var(--glass-border)] bg-[rgba(255,255,255,0.035)] px-2 py-1.5 text-body text-[var(--text-primary)] outline-none"
          />
          <textarea
            value={description}
            onChange={(event) => setDescription(event.target.value)}
            rows={3}
            className="w-full resize-none rounded-panel border border-[var(--glass-border)] bg-[rgba(255,255,255,0.035)] px-2 py-1.5 text-body text-[var(--text-primary)] outline-none"
          />
          <div className="grid grid-cols-2 gap-2">
            <input type="number" min={1} value={intervalCount} onChange={(event) => setIntervalCount(Math.max(1, Number(event.target.value) || 1))} className="rounded-panel border border-[var(--glass-border)] bg-[rgba(255,255,255,0.035)] px-2 py-1.5 text-body text-[var(--text-primary)] outline-none" />
            <select value={intervalUnit} onChange={(event) => setIntervalUnit(event.target.value as typeof intervalUnit)} className="rounded-panel border border-[var(--glass-border)] bg-[var(--bg-base)] px-2 py-1.5 text-body text-[var(--text-primary)]">
              <option value="minutes">minutes</option><option value="hours">hours</option><option value="days">days</option>
            </select>
          </div>
          <select data-pulse-model-selector value={modelKey} onChange={(event) => setModelKey(event.target.value)} className="w-full rounded-panel border border-[var(--glass-border)] bg-[var(--bg-base)] px-2 py-1.5 text-body text-[var(--text-primary)]">
            <option value="">Select model</option>
            {models.map((model) => <option key={model.key} value={model.key} disabled={model.availability !== "available" || model.missing}>{model.label} · {model.providerLabel}</option>)}
          </select>
          <select value={permissionMode} onChange={(event) => setPermissionMode(event.target.value as typeof permissionMode)} className="w-full rounded-panel border border-[var(--glass-border)] bg-[var(--bg-base)] px-2 py-1.5 text-body text-[var(--text-primary)]">
            <option value="">Select permission mode</option><option value="ask" disabled>Ask — unavailable for Pulse</option><option value="autonomous">Autonomous</option><option value="fafo">FAFO</option>
          </select>
          <div className="flex justify-end gap-2">
            <button
              type="button"
              onClick={() => setCreating(false)}
              className="rounded-panel border border-[var(--glass-border)] px-3 py-1 text-ui text-[var(--text-muted)]"
            >
              Cancel
            </button>
            <button
              type="button"
              onClick={() => void submitCreate()}
              disabled={!description.trim() || !modelKey || !permissionMode || busy === "create"}
              className="rounded-panel border border-[rgba(var(--mode-accent-rgb),0.34)] px-3 py-1 text-ui font-semibold text-[var(--mode-accent)] disabled:opacity-40"
            >
              Save
            </button>
          </div>
        </div>
      )}

      <div className="space-y-2">
        {pulses.length === 0 ? (
          <div className="text-ui text-[var(--text-muted)]">No pulses</div>
        ) : (
          pulses.slice(0, 4).map((pulse) => (
            <div key={pulse.id} className="rounded-panel border border-[var(--glass-border)] px-3 py-2">
              <div className="flex items-start gap-2">
                <div className="min-w-0 flex-1">
                  <div className="truncate text-body font-semibold text-[var(--text-primary)]">{pulse.title}</div>
                  <div className="mono mt-0.5 text-meta text-[var(--text-muted)]">
                    every {intervalLabel(pulse)} · next {formatTime(pulse.nextRunAt)}
                  </div>
                  {pulse.pausedReason && <div className="mt-1 text-meta text-[var(--status-red)]">{pulse.pausedReason}</div>}
                </div>
                <button
                  type="button"
                  title="Open session"
                  onClick={() => void loadSessionById(pulse.sessionId)}
                  className="rounded-panel border border-[var(--glass-border)] px-2 text-meta text-[var(--text-secondary)]"
                >
                  Open
                </button>
                <button
                  type="button"
                  title={pulse.enabled ? "Pause" : "Resume"}
                  onClick={() => void setEnabled(pulse.id, !pulse.enabled)}
                  className="flex h-7 w-7 items-center justify-center rounded-panel border border-[var(--glass-border)] text-[var(--text-secondary)]"
                >
                  {pulse.enabled ? <Pause size={12} /> : <Play size={12} />}
                </button>
                <button
                  type="button"
                  title="Run now"
                  onClick={() => void runNow(pulse.id)}
                  disabled={!pulse.enabled}
                  className="flex h-7 w-7 items-center justify-center rounded-panel border border-[var(--glass-border)] text-[var(--text-secondary)] disabled:opacity-40"
                >
                  <RotateCw size={12} />
                </button>
                <button
                  type="button"
                  title="Delete"
                  onClick={() => void deletePulse(pulse.id)}
                  className="flex h-7 w-7 items-center justify-center rounded-panel border border-[var(--glass-border)] text-[var(--text-secondary)]"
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
          <div key={run.id} className="flex items-center gap-2 py-1 text-meta">
            <span className="mono min-w-[74px]" style={{ color: statusTone(run.status) }}>
              {STATUS_LABELS[run.status]}
            </span>
            <span className="truncate text-[var(--text-muted)]">{formatTime(run.scheduledAt)}</span>
            {(run.deferReason || run.error) && <span className="truncate text-[var(--text-muted)]">{run.deferReason || run.error}</span>}
            {run.runId && <span className="mono truncate text-[var(--text-muted)]">{run.runId}</span>}
          </div>
        ))}
      </div>
    </section>
  );
}
