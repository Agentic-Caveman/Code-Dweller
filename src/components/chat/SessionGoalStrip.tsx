import { useEffect, useState, type FormEvent } from "react";
import { Pause, Pencil, Play, Save, Target, Trash2, X } from "lucide-react";
import { formatGoalElapsed, goalElapsedMs, startGoalTimer, type SessionGoalTimer } from "../../lib/sessionGoalTimer";

interface Props {
  goal: string;
  timer: SessionGoalTimer | null;
  onEdit: (text: string) => Promise<void>;
  onPause: (paused: boolean) => Promise<void>;
  onRemove: () => Promise<void>;
}

/** One line of session chrome; nothing here writes a transcript message. */
export function SessionGoalStrip({ goal, timer, onEdit, onPause, onRemove }: Props) {
  const [now, setNow] = useState(Date.now);
  const [editing, setEditing] = useState(false);
  const [draft, setDraft] = useState(goal);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const paused = timer?.paused === true;
  useEffect(() => {
    if (paused) return;
    setNow(Date.now());
    const interval = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(interval);
  }, [paused, timer?.runningSinceMs]);
  useEffect(() => {
    if (!editing) setDraft(goal);
  }, [goal, editing]);

  const run = async (action: () => Promise<void>) => {
    if (busy) return;
    setBusy(true);
    setError(null);
    try { await action(); }
    catch (failure) {
      setError(failure instanceof Error ? failure.message : "Goal could not be updated.");
    } finally { setBusy(false); }
  };
  const save = (event?: FormEvent) => {
    event?.preventDefault();
    const text = draft.trim();
    if (!text) { setError("Enter a goal or use Remove."); return; }
    void run(async () => { await onEdit(text); setEditing(false); });
  };
  const cancelEdit = () => { setEditing(false); setDraft(goal); setError(null); };
  const elapsed = formatGoalElapsed(goalElapsedMs(timer ?? startGoalTimer(now), now));
  const buttonStyle = "shrink-0 rounded-md p-1.5 text-[var(--text-muted)] hover:bg-[rgba(255,255,255,0.07)] hover:text-[var(--text-primary)] disabled:opacity-40";

  return (
    <div data-session-goal-strip data-goal-paused={paused} className="w-full min-w-0 rounded-t-lg border border-b-0 border-[var(--glass-border)] bg-[var(--glass-bg-strong)] px-2.5 py-1.5 text-ui text-[var(--text-secondary)] backdrop-blur-[24px]">
      <div className="flex min-w-0 items-center gap-2">
        <Target size={14} className="shrink-0 text-[var(--mode-accent)]" aria-hidden="true" />
        {editing ? (
          <form onSubmit={save} className="flex min-w-0 flex-1 items-center gap-1">
            <input
              aria-label="Edit session goal"
              autoFocus
              value={draft}
              onChange={(event) => setDraft(event.currentTarget.value)}
              onKeyDown={(event) => { if (event.key === "Escape") cancelEdit(); }}
              disabled={busy}
              className="min-w-0 flex-1 rounded border border-[var(--glass-border)] bg-transparent px-2 py-1 text-[var(--text-primary)] outline-none focus:border-[var(--mode-accent)]"
            />
            <button className={buttonStyle} type="submit" title="Save goal" aria-label="Save goal" disabled={busy}><Save size={14} /></button>
            <button className={buttonStyle} type="button" title="Cancel edit" aria-label="Cancel goal edit" onClick={cancelEdit} disabled={busy}><X size={14} /></button>
          </form>
        ) : (
          <>
            <span className="min-w-0 flex-1 truncate" title={goal}>{goal}</span>
            <span data-goal-elapsed className="mono shrink-0 text-meta tabular-nums text-[var(--text-muted)]">{elapsed}</span>
            {paused && <span className="shrink-0 text-meta text-[var(--status-amber)]">Paused</span>}
            <button className={buttonStyle} type="button" title="Edit goal" aria-label="Edit goal" disabled={busy}
              onClick={() => { setDraft(goal); setEditing(true); }}><Pencil size={14} /></button>
            <button className={buttonStyle} type="button" title={paused ? "Resume goal" : "Pause goal"} aria-label={paused ? "Resume goal" : "Pause goal"} disabled={busy}
              onClick={() => void run(() => onPause(!paused))}>
              {paused ? <Play size={14} /> : <Pause size={14} />}
            </button>
            <button className={buttonStyle} type="button" title="Remove goal" aria-label="Remove goal" disabled={busy}
              onClick={() => void run(onRemove)}><Trash2 size={14} /></button>
          </>
        )}
      </div>
      {error && <div role="alert" className="mt-1 text-meta text-[var(--status-red)]">{error}</div>}
    </div>
  );
}
