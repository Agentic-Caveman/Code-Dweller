import type { Pulse, PulseRun } from "../ipc/pulse";

/** Failed Pulse ticks belong to their dedicated session's timeline even if no
 * provider ever generated an assistant response. These are runtime evidence,
 * NOT conversation messages and must never enter model-facing history. */
export function failedPulseRunsForSession(
  pulses: readonly Pick<Pulse, "id" | "sessionId">[],
  runs: readonly PulseRun[],
  sessionId: string | null,
): PulseRun[] {
  if (!sessionId) return [];
  const pulseIds = new Set(pulses.filter((pulse) => pulse.sessionId === sessionId).map((pulse) => pulse.id));
  if (pulseIds.size === 0) return [];
  return runs
    .filter((run) => pulseIds.has(run.pulseId) && run.status === "failed")
    .sort((a, b) => Date.parse(a.finishedAt ?? a.scheduledAt) - Date.parse(b.finishedAt ?? b.scheduledAt))
    .slice(-20);
}

/** Keep untrusted provider text out of the chat. Display only the backend's
 * typed failure classification and numeric HTTP status. Older records without
 * structured fields still get a visible, factual failure notice. */
export function pulseFailureSummary(run: Pick<PulseRun, "failureCode" | "httpStatus">): string {
  const code = run.failureCode?.replace(/_/g, " ");
  const status = typeof run.httpStatus === "number" ? `HTTP ${run.httpStatus}` : null;
  return [code, status].filter(Boolean).join(" · ") || "Execution failed before completion";
}
