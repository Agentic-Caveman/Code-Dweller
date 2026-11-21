import type { RuntimeActivityItem } from "../ipc/logs";

/**
 * The unit a person thinks in.
 *
 * Runtime Logs listed every activity as a peer: a tool call, a permission
 * decision, a model request and the error that ended the run all sat at the
 * same level, fifty-four rows deep for one thing you asked the agent to do.
 * Nothing on screen said which of them belonged together.
 *
 * They already do belong together — every activity carries the `requestId` of
 * the turn that produced it. This groups by that, so one request reads as one
 * moment you can scan, and opening it shows the steps inside.
 *
 * Activities with no request keep their own row rather than being swept into a
 * bucket. Most of them are real app-level events (a model loading, the queue
 * waking) and the rest are older records written before events carried
 * identity; hiding either inside a turn they do not belong to would be a lie
 * that looks tidier than the truth.
 */

/**
 * What makes two failures the same failure.
 *
 * `errors.log` holds 56 lines reading "llama-server did not become ready",
 * differing only by the pid inside the message. They are 56 separate crashes —
 * three distinct exit codes, two of them hard Windows faults — and reading
 * them as one incident is right, while reading them as one *event* would hide
 * 55 real crashes. So the signature ignores the volatile parts, and the group
 * keeps every member and leads with the count.
 */
export function incidentSignature(title: string): string {
  return title
    .toLowerCase()
    .replace(/0x[0-9a-f]+/g, "#")
    .replace(/[0-9a-f]{8}-[0-9a-f-]{27,}/g, "#")
    .replace(/-?\d+/g, "#")
    .replace(/\s+/g, " ")
    .trim();
}

/** Two or more of the same failure, unattached to any turn. */
const INCIDENT_THRESHOLD = 2;

export type TurnSeverity = "error" | "warning" | "info";
export type TurnOutcome = "cancelled" | "interrupted" | "needs_attention" | "failed" | "answered" | "completed" | "unknown";

export interface RuntimeTurn {
  key: string;
  requestId: string | null;
  /** True when this is one unattached activity rather than a real turn. */
  standalone: boolean;
  activities: RuntimeActivityItem[];
  startedAt: string | null;
  finishedAt: string | null;
  durationMs: number | null;
  toolCount: number;
  errorCount: number;
  severity: TurnSeverity;
  outcome: TurnOutcome;
  title: string;
}

function severityOf(activity: RuntimeActivityItem): TurnSeverity {
  const severity = activity.eventSeverity ?? activity.severity;
  return severity === "error" ? "error" : severity === "warning" ? "warning" : "info";
}

function lower(value?: string | null): string {
  return value?.trim().toLowerCase() ?? "";
}

function isRecovered(activity: RuntimeActivityItem): boolean {
  return lower(activity.recoveryOutcome) === "recovered";
}

function isCancelled(activity: RuntimeActivityItem): boolean {
  const values = [activity.taskOutcome, activity.status, activity.consequence].map(lower);
  return values.some((value) => value === "cancelled" || value === "canceled" || value.includes("cancelled") || value.includes("canceled"));
}

function isInterrupted(activity: RuntimeActivityItem): boolean {
  return [activity.taskOutcome, activity.status].map(lower).some((value) => value.includes("interrupt"));
}

function needsAttention(activity: RuntimeActivityItem): boolean {
  return lower(activity.attentionState) === "needs_attention" || lower(activity.recoveryOutcome) === "unresolved";
}

function isUnresolvedFailure(activity: RuntimeActivityItem): boolean {
  if (isRecovered(activity) || isCancelled(activity) || isInterrupted(activity)) return false;
  if (needsAttention(activity)) return true;
  const outcome = lower(activity.taskOutcome);
  if (["failed", "failure", "error", "blocked"].includes(outcome)) return true;
  return severityOf(activity) === "error";
}

function lastMatching(
  activities: RuntimeActivityItem[],
  predicate: (activity: RuntimeActivityItem) => boolean,
): RuntimeActivityItem | undefined {
  for (let index = activities.length - 1; index >= 0; index -= 1) {
    const activity = activities[index];
    if (activity && predicate(activity)) return activity;
  }
  return undefined;
}

function time(value: string | null | undefined): number | null {
  if (!value) return null;
  const parsed = Date.parse(value);
  return Number.isFinite(parsed) ? parsed : null;
}

/** Earliest and latest recorded time in the group, ignoring the untimed. */
function span(activities: RuntimeActivityItem[]): {
  startedAt: string | null;
  finishedAt: string | null;
  durationMs: number | null;
} {
  let first: { at: string; ms: number } | null = null;
  let last: { at: string; ms: number } | null = null;
  for (const activity of activities) {
    for (const value of [activity.startedAt, activity.finishedAt]) {
      const ms = time(value);
      if (ms == null || !value) continue;
      if (!first || ms < first.ms) first = { at: value, ms };
      if (!last || ms > last.ms) last = { at: value, ms };
    }
  }
  return {
    startedAt: first?.at ?? null,
    finishedAt: last?.at ?? null,
    // A turn whose every activity landed in the same second is not a zero — it
    // is a turn we cannot time, and 0 ms would read as instant.
    durationMs: first && last && last.ms > first.ms ? last.ms - first.ms : null,
  };
}

/**
 * What the turn did, in the order a reader wants it: what it produced, else
 * what went wrong, else what it ran.
 */
function titleFor(activities: RuntimeActivityItem[]): string {
  if (activities.some(isCancelled)) return "Cancelled";
  const attention = lastMatching(activities, needsAttention);
  if (attention) return lower(attention.attentionState) === "needs_attention" ? "Needs attention" : attention.title;
  const finalization = lastMatching(activities, (activity) => activity.kind === "requestFinalization");
  if (finalization?.taskOutcome) return humanOutcome(finalization.taskOutcome);
  const unresolved = lastMatching(activities, isUnresolvedFailure);
  if (unresolved) return unresolved.title;
  if (activities.some(isInterrupted)) return "Interrupted";
  const answer = activities.find((activity) => activity.kind === "finalAnswer");
  if (answer) return "Final response";
  const tool = activities.find((activity) => activity.kind === "toolExecution");
  if (tool) return tool.title;
  return activities[0]?.title ?? "Activity";
}

function humanOutcome(value: string): string {
  return value
    .replace(/[_-]+/g, " ")
    .replace(/\b\w/g, (character) => character.toUpperCase());
}

function outcomeFor(activities: RuntimeActivityItem[]): TurnOutcome {
  if (activities.some(isCancelled)) return "cancelled";
  if (activities.some(needsAttention)) return "needs_attention";
  const terminal = lastMatching(activities, (activity) => activity.kind === "requestFinalization");
  if (terminal?.taskOutcome) {
    const outcome = lower(terminal.taskOutcome);
    if (["failed", "failure", "error", "blocked"].includes(outcome)) return "failed";
    if (["completed", "complete", "success", "succeeded", "done"].includes(outcome)) return "completed";
  }
  if (activities.some(isInterrupted)) return "interrupted";
  if (activities.some(isUnresolvedFailure)) return "failed";
  return "unknown";
}

export function groupIntoTurns(activities: RuntimeActivityItem[]): RuntimeTurn[] {
  const turns: RuntimeTurn[] = [];
  const byRequest = new Map<string, RuntimeTurn>();

  const build = (key: string, requestId: string | null, standalone: boolean): RuntimeTurn => ({
    key,
    requestId,
    standalone,
    activities: [],
    startedAt: null,
    finishedAt: null,
    durationMs: null,
    toolCount: 0,
    errorCount: 0,
    severity: "info",
    outcome: "unknown",
    title: "",
  });

  // Repeated failures with no request of their own are an incident, not a
  // hundred peers. Counted first so the group can be placed where its first
  // member would have gone.
  const incidentCounts = new Map<string, number>();
  for (const activity of activities) {
    if (activity.requestId?.trim() || severityOf(activity) !== "error") continue;
    const signature = incidentSignature(activity.title);
    incidentCounts.set(signature, (incidentCounts.get(signature) ?? 0) + 1);
  }
  const incidents = new Map<string, RuntimeTurn>();

  for (const activity of activities) {
    const requestId = activity.requestId?.trim() || null;
    if (!requestId) {
      const signature = severityOf(activity) === "error" ? incidentSignature(activity.title) : null;
      if (signature && (incidentCounts.get(signature) ?? 0) >= INCIDENT_THRESHOLD) {
        let incident = incidents.get(signature);
        if (!incident) {
          incident = build(`incident:${signature}`, null, false);
          incidents.set(signature, incident);
          turns.push(incident);
        }
        incident.activities.push(activity);
        continue;
      }
      const turn = build(`solo:${activity.id}`, null, true);
      turn.activities.push(activity);
      turns.push(turn);
      continue;
    }
    let turn = byRequest.get(requestId);
    if (!turn) {
      turn = build(`turn:${requestId}`, requestId, false);
      byRequest.set(requestId, turn);
      turns.push(turn);
    }
    turn.activities.push(activity);
  }

  for (const turn of turns) {
    // Chronological where we have times; original order otherwise, which is
    // the index's own ordering and the best answer left.
    turn.activities = turn.activities
      .map((activity, index) => ({ activity, index }))
      .sort((left, right) => {
        const a = time(left.activity.startedAt);
        const b = time(right.activity.startedAt);
        if (a != null && b != null && a !== b) return a - b;
        if (a != null && b == null) return -1;
        if (a == null && b != null) return 1;
        return left.index - right.index;
      })
      .map((entry) => entry.activity);

    Object.assign(turn, span(turn.activities));
    turn.toolCount = turn.activities.filter((activity) => activity.kind === "toolExecution").length;
    turn.errorCount = turn.activities.filter((activity) => severityOf(activity) === "error").length;
    turn.outcome = outcomeFor(turn.activities);
    turn.severity = turn.outcome === "failed" || turn.outcome === "needs_attention"
      ? "error"
      : turn.outcome === "cancelled" || turn.outcome === "interrupted"
        ? "warning"
        : turn.activities.some((activity) => severityOf(activity) === "warning")
          ? "warning"
          : "info";
    turn.title = titleFor(turn.activities);
  }

  // Newest first, and a turn we cannot place in time sinks below the ones we
  // can rather than jumping to the top on a null.
  return turns.sort((left, right) => {
    const a = time(left.startedAt);
    const b = time(right.startedAt);
    if (a != null && b != null && a !== b) return b - a;
    if (a != null && b == null) return -1;
    if (a == null && b != null) return 1;
    return 0;
  });
}

/** "3 tools · 1 error" — what the turn contains, when it contains anything. */
export function turnCountsLabel(turn: RuntimeTurn): string {
  const parts: string[] = [];
  if (turn.toolCount > 0) parts.push(`${turn.toolCount} ${turn.toolCount === 1 ? "tool" : "tools"}`);
  if (turn.errorCount > 0) parts.push(`${turn.errorCount} ${turn.errorCount === 1 ? "error" : "errors"}`);
  const represented = turn.activities.filter((activity) => activity.kind === "toolExecution" || severityOf(activity) === "error").length;
  const others = turn.activities.length - represented;
  if (others > 0) parts.push(`${others} more`);
  return parts.join(" · ");
}
