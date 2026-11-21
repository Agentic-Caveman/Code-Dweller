/** Durable elapsed *active* time. Wall time while paused is never counted. */
export interface SessionGoalTimer {
  elapsedMs: number;
  runningSinceMs: number | null;
  paused: boolean;
}

export function startGoalTimer(now = Date.now()): SessionGoalTimer {
  return { elapsedMs: 0, runningSinceMs: now, paused: false };
}

export function restoreGoalTimer(goal: string | null, saved: SessionGoalTimer | null | undefined, now = Date.now()): SessionGoalTimer | null {
  if (!goal) return null;
  if (!saved || typeof saved.elapsedMs !== "number" || !Number.isFinite(saved.elapsedMs) ||
      saved.elapsedMs < 0 || typeof saved.paused !== "boolean") return startGoalTimer(now);
  const running = typeof saved.runningSinceMs === "number" && Number.isFinite(saved.runningSinceMs)
    ? Math.min(now, Math.max(0, saved.runningSinceMs)) : now;
  return {
    elapsedMs: saved.elapsedMs,
    runningSinceMs: saved.paused ? null : running,
    paused: saved.paused,
  };
}

export function goalElapsedMs(timer: SessionGoalTimer, now = Date.now()): number {
  return timer.elapsedMs + (timer.paused || timer.runningSinceMs === null
    ? 0 : Math.max(0, now - timer.runningSinceMs));
}

export function setGoalPaused(timer: SessionGoalTimer, paused: boolean, now = Date.now()): SessionGoalTimer {
  if (timer.paused === paused) return timer;
  return paused
    ? { elapsedMs: goalElapsedMs(timer, now), runningSinceMs: null, paused: true }
    : { elapsedMs: timer.elapsedMs, runningSinceMs: now, paused: false };
}

export function formatGoalElapsed(ms: number): string {
  const seconds = Math.floor(Math.max(0, ms) / 1000);
  const hours = Math.floor(seconds / 3600);
  const minutes = Math.floor((seconds % 3600) / 60);
  const rest = seconds % 60;
  return hours
    ? `${hours}:${String(minutes).padStart(2, "0")}:${String(rest).padStart(2, "0")}`
    : `${minutes}:${String(rest).padStart(2, "0")}`;
}

/** Only the old host-authored goal notices are hidden, never user messages. */
export function isLegacyGoalNotice(message: { role: string; status: string; content: string }): boolean {
  if (message.role !== "assistant" || message.status !== "notice") return false;
  return message.content === "Session goal cleared." ||
    (message.content.startsWith("**Session goal set**\n\n") &&
      message.content.endsWith("\n\nEvery response stays aligned with this until you change it or run `/goal clear`.")) ||
    (message.content.startsWith("**Session goal**\n\n") &&
      message.content.endsWith("\n\n_Clear it with_ `/goal clear`.")) ||
    message.content === "No session goal set. Set one with `/goal <objective>`; it rides every turn until you change or clear it.";
}
