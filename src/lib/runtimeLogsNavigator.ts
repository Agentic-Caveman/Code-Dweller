import type { LogEventDetail, LogEventRecord, LogsQuery, RuntimeActivityItem } from "../ipc/logs";
import type { SessionMetadata } from "../ipc/sessions";
import { logicalWorkspacePath } from "./workspaceDisplayPath";
import { describeRecordedFailure } from "./runtimeIncidentSummary";
import { presentRuntimeEvent } from "./runtimeEventPresentation";
import {
  isTechnicalPayload,
  presentActivityTitle,
  presentAttentionSummary,
  presentReadableCause,
  presentReadableDuration,
  presentReadableOutcome,
  presentReadableResult,
  presentReadableTime,
  type ActivityOutcome,
} from "./toolTimelinePresentation";

export const LOG_CATEGORY_VALUES = [
  "overview",
  "tools",
  "permissions",
  "errors",
  "model_reasoning",
  "raw_events",
] as const;

export const LOG_CATEGORY_LABELS: Record<LogCategoryValue, string> = {
  overview: "Activity",
  tools: "Actions",
  permissions: "Approvals",
  errors: "Issues",
  model_reasoning: "Activity",
  raw_events: "Technical records",
};

export type LogCategoryValue = (typeof LOG_CATEGORY_VALUES)[number];
export type LogPresetKey =
  | "tool_repairs"
  | "runtime_normalization"
  | "finalization_decisions"
  | "compaction_events"
  | "frontier_usage";
export type LogSeverity = "error" | "warning" | "info";

export const LOG_PRESET_QUERIES: Record<LogPresetKey, { label: string; eventTypeFilter: string }> = {
  tool_repairs: { label: "Tool Repairs", eventTypeFilter: "Repair" },
  runtime_normalization: { label: "Runtime Normalization", eventTypeFilter: "runtimeNormalized" },
  finalization_decisions: { label: "Finalization Decisions", eventTypeFilter: "assistantFinalized" },
  compaction_events: { label: "Compaction Events", eventTypeFilter: "compact" },
  frontier_usage: { label: "Frontier Usage", eventTypeFilter: "frontierUsageRecorded" },
};

export interface RuntimeLogsFilters {
  sessionId: string;
  category: "" | LogCategoryValue;
  eventType: string;
  status: string;
  cause: string;
  text: string;
  logFile: string;
}

export interface RuntimeLogFacetOptions {
  categories: string[];
  eventTypes: string[];
  statuses: string[];
  causes: string[];
  logFiles: string[];
}

export interface RuntimeLogRowModel {
  eventId: string;
  time: string;
  title: string;
  explanation: string;
  category: string;
  severity: LogSeverity;
  statusLabel: string;
  targetLabel: string;
}

export interface RuntimeActivityRowModel {
  title: string;
  description: string;
  primaryValue: string | null;
  categoryLabel: string;
  runtimeLabel: string | null;
  severity: LogSeverity;
  statusLabel: string;
  /** The readable outcome, used for the row badge and the expansion. */
  outcome: ActivityOutcome | "cancelled" | "unknown";
  /** Priority for request headlines; never based on a magic English string. */
  salient: boolean;
  /** No empty disclosure for events with no additional readable information. */
  hasReadableDetail: boolean;
}

export interface RuntimeLogDetailModel {
  title: string;
  sections: Array<{ title: string; body: string | string[] }>;
  advanced: { title: string; collapsed: boolean; rawJson: string };
}

export const emptyRuntimeLogsFilters: RuntimeLogsFilters = {
  sessionId: "",
  category: "",
  eventType: "",
  status: "",
  cause: "",
  text: "",
  logFile: "",
};

export function queryFromFilters(filters: RuntimeLogsFilters): LogsQuery | null {
  if (!filters.sessionId && !filters.category && !filters.eventType && !filters.status && !filters.cause && !filters.text && !filters.logFile) {
    return null;
  }
  return {
    sessionId: filters.sessionId || null,
    category:
      filters.category === "raw_events"
        ? null
        : filters.category || null,
    eventType: filters.eventType.trim() || null,
    status: filters.status.trim() || null,
    cause: filters.cause.trim() || null,
    text: filters.text.trim() || null,
    logFile: filters.logFile || null,
    limit: 50,
  };
}

/** Exact event facets are stored on raw records rather than the grouped
 * activity view. Keep the UI and store on the same query lane whenever one of
 * those filters is active. */
export function filtersRequireRawEvents(filters: RuntimeLogsFilters): boolean {
  return filters.category === "raw_events" || Boolean(filters.eventType || filters.cause || filters.logFile);
}

/**
 * One readable row for one recorded activity.
 *
 * The rule from the audit: the default surface explains meaning, and every
 * technical fact stays reachable one disclosure below. So the words here come
 * from `action`/`target` and the recovery, attention and task fields, and the
 * row never prints a status, a cause code, a tool name, a command, or a
 * serialized result. Those remain exact in Technical details.
 */
export function buildReadableActivityRow(activity: RuntimeActivityItem): RuntimeActivityRowModel {
  const knownFailure = describeRecordedFailure(activity);
  const event = presentRuntimeEvent(activity);
  const unresolvedError = activity.kind === "error" && activity.recoveryOutcome !== "recovered";
  // Older records carry the action only inside the recorded title
  // (`Tool executed: run_command`). Recovering it there keeps those rows
  // describable instead of falling through to a generic sentence.
  const action = activity.action?.trim() || actionFromTitle(activity.title);
  const target = activity.target?.trim() || activity.primaryValue?.trim() || null;
  const outcome = presentReadableOutcome({
    kind: activity.kind,
    severity: activity.eventSeverity ?? activity.severity,
    status: activity.status,
    recoveryOutcome: activity.recoveryOutcome,
    attentionState: activity.attentionState,
    taskOutcome: activity.taskOutcome,
  });

  const title = knownFailure?.title ?? event?.title ?? presentActivityTitle(
    { action, target, outcome: outcome.outcome === "unknown" ? "succeeded" : outcome.outcome },
    activity.kind === "permissionDecision" ? "Reviewed a permission request" : undefined,
  );

  const cause = presentReadableCause(activity.knownCause);
  const result = presentReadableResult(activity.consequence);
  const recovered = outcome.outcome === "recovered";
  const failed = outcome.outcome === "failed";

  // What happened, in the order a reader wants it: the known reason, then the
  // recorded result, then any linked recovery. A row with no recorded failure
  // gets no explanation at all rather than an invented one.
  const explanation = failed || recovered
    ? [
        cause ?? (failed ? "The action failed. A more specific cause was not recorded." : null),
        result,
      ].filter((value): value is string => Boolean(value)).join(" ")
    : null;
  const recoveryNote = recovered ? "A later attempt linked to this one succeeded." : null;
  const description = knownFailure?.explanation ?? (unresolvedError
    ? (cause ?? "No specific cause was recorded.")
    : activity.kind === "requestFinalization" && failed && cause ? cause
    : event?.description ?? (
      [explanation, recoveryNote].filter(Boolean).join(" ")
      || "Recorded. No further detail was recorded."));

  const categoryLabel = activity.kind === "rawEvent"
    ? "Technical records"
    : activity.kind === "permissionDecision"
      ? "Approvals"
      : activity.kind === "error" || failed || recovered
        ? "Issues"
        : activity.kind === "toolExecution"
          ? "Actions"
          : "Activity";

  const rowSeverity = activity.eventSeverity ?? activity.severity;
  // A recovered failure stays visible in history without reading as an
  // unresolved problem.
  const severity: LogSeverity = recovered
    ? "info"
    : outcome.outcome === "failed"
      ? "error"
      : rowSeverity === "warning" || outcome.outcome === "cancelled"
        ? "warning"
        : "info";

  return {
    title,
    description,
    // The exact command or path never becomes the headline; it shows as the
    // affected item here and in full under Technical details.
    primaryValue: activity.primaryLabel === "Event type" ? null : readableAffectedItem(target),
    categoryLabel,
    runtimeLabel: activity.runtime ? humanizeType(activity.runtime) : null,
    severity,
    statusLabel: outcome.label,
    outcome: outcome.outcome,
    salient: Boolean(knownFailure) || event?.salient || activity.kind === "toolExecution" || activity.kind === "permissionDecision",
    hasReadableDetail: activity.kind === "toolExecution" || activity.kind === "permissionDecision" || Boolean(knownFailure) || Boolean(event?.hasReadableDetail),
  };
}

/**
 * The action an older record kept only in its title.
 *
 * `Tool executed: run_command` names the tool; that name is the record's
 * identity, and the projection needs it to say what the action *was*.
 */
function actionFromTitle(title: string): string | null {
  const match = title.match(/^Tool executed:\s*(.+)$/i);
  const value = match?.[1]?.trim();
  if (!value) return null;
  // A title may carry a target after the name; keep only the name.
  return value.split(/\s+/)[0] ?? null;
}

/** A target is worth showing as "Affected" only when it reads as a thing.
 *
 * A shell command is not an affected item — "Affected: rtk git status --short;
 * rtk git branch ..." describes nothing a reader can picture. A command gets
 * its own Command line in the expansion, where the audit allows it; a path is
 * the thing that was affected and stays here.
 */
function readableAffectedItem(target: string | null): string | null {
  if (!target) return null;
  if (isTechnicalPayload(target)) return null;
  // Whitespace-separated words mean this is an argument list, not one path.
  if (/\s/.test(target.trim())) return null;
  return logicalWorkspacePath(target);
}

export function buildSessionOption(session: Pick<SessionMetadata, "sessionId" | "title" | "createdAt" | "updatedAt">) {
  const name = session.title.trim() || session.sessionId;
  const dateSource = session.updatedAt || session.createdAt;
  const date = formatDateTime(dateSource);
  return {
    value: session.sessionId,
    label: date ? `${name} - ${date}` : name,
  };
}

export function buildFacetOptions(events: LogEventRecord[]): RuntimeLogFacetOptions {
  const eventTypes = new Set<string>();
  const statuses = new Set<string>();
  const causes = new Set<string>();
  const categories = new Set<string>();
  const logFiles = new Set<string>();
  for (const event of events) {
    if (event.eventType) eventTypes.add(event.eventType);
    if (event.status) statuses.add(event.status);
    if (event.cause) causes.add(event.cause);
    if (event.logRef.logFileRef) logFiles.add(event.logRef.logFileRef);
    categories.add(categoryForEvent(event));
  }
  return {
    categories: [...categories].sort(),
    eventTypes: [...eventTypes].sort(),
    statuses: [...statuses].sort(),
    causes: [...causes].sort(),
    logFiles: [...logFiles].sort(),
  };
}

export function categoryForEvent(event: LogEventRecord): string {
  // Categories come from the event identity, not from arbitrary diagnostic
  // prose (a successful "0 errors" result is not an Issues event).
  const haystack = event.eventType.toLowerCase();
  if (haystack.includes("permission")) return "Approvals";
  if (isErrorEvent(event)) return "Issues";
  if (haystack.includes("tool")) return "Actions";
  if (haystack.includes("model") || haystack.includes("inference") || haystack.includes("llama")) return "Activity";
  if (haystack.includes("plan") || haystack.includes("planner") || haystack.includes("agent run") || haystack.includes("delegat")) return "Activity";
  return "Technical records";
}

export function categoryValueForEvent(event: LogEventRecord): LogCategoryValue {
  const label = categoryForEvent(event);
  if (label === "Approvals") return "permissions";
  if (label === "Issues") return "errors";
  if (label === "Actions") return "tools";
  if (label === "Activity") return "overview";
  return "raw_events";
}

export function buildReadableEventRow(event: LogEventRecord): RuntimeLogRowModel {
  const title = cleanSummaryTitle(event);
  return {
    eventId: event.eventId,
    time: formatTime(event.timestamp),
    title,
    explanation: buildExplanation(event, title),
    category: categoryForEvent(event),
    severity: severityForEvent(event),
    statusLabel: event.status ?? event.cause ?? event.source ?? "recorded",
    targetLabel: targetForEvent(event),
  };
}

export function buildDetailModel(detail: LogEventDetail, relatedEvents: LogEventRecord[]): RuntimeLogDetailModel {
  const row = buildReadableEventRow(detail.event);
  const related = relatedEvents.length
    ? relatedEvents.slice(0, 8).map((event) => `${formatTime(event.timestamp)} - ${cleanSummaryTitle(event)}`)
    : ["No related events were found for the same request, run, or tool."];
  return {
    title: row.title,
    sections: [
      { title: "What happened", body: row.explanation },
      {
        title: "Where it happened",
        body: [
          `Session/request: ${detail.correlationIds.requestId ?? "not linked"}`,
          `Run: ${detail.correlationIds.runId ?? "not linked"}`,
          `Tool: ${detail.correlationIds.toolCallId ?? "not a tool event"}`,
          `Log: ${detail.sourceLogRef.logFileRef}:${detail.sourceLogRef.lineNumber}`,
        ],
      },
      { title: "Related timeline", body: related },
      {
        title: "Technical details",
        body: [
          `Event type: ${detail.event.eventType}`,
          `Status: ${detail.event.status ?? "not provided"}`,
          `Cause: ${detail.event.cause ?? "not provided"}`,
          `Redaction: ${detail.redactionState}`,
        ],
      },
    ],
    advanced: {
      title: "Advanced raw JSON",
      collapsed: true,
      rawJson: JSON.stringify(
        {
          event: detail.event,
          safeEventFields: detail.safeEventFields,
          payloadPreview: detail.payloadPreview,
          provenance: detail.provenance,
          warnings: detail.warnings,
        },
        null,
        2,
      ),
    },
  };
}

function isErrorEvent(event: LogEventRecord): boolean {
  const type = event.eventType.trim();
  if (/(?:Failed|Error|Denied|TimedOut|Blocked|Rejected)$/.test(type) ||
    ["errorOccurred", "securityTamperDetected", "contextOverflow"].includes(type)) return true;
  const status = event.status?.trim().toLowerCase() ?? "";
  if (["failed", "failure", "error", "panic", "timeout", "timed_out", "denied", "blocked", "rejected"].includes(status)) return true;
  const cause = event.cause?.trim().toLowerCase() ?? "";
  return /^(?:command_failed|execution_failed|model_unavailable|permission_denied|timeout|timed_out|validation_failed|panic|blocked|denied)$/.test(cause);
}

function severityForEvent(event: LogEventRecord): LogSeverity {
  if (isErrorEvent(event)) return "error";
  const status = event.status?.trim().toLowerCase() ?? "";
  if (["warn", "warning", "pending", "requested"].includes(status)) return "warning";
  return "info";
}

function cleanSummaryTitle(event: LogEventRecord): string {
  const raw = (event.summary || event.rawPreview || event.eventType).trim();
  const escaped = event.eventType.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
  const withoutType = raw.replace(new RegExp(`^${escaped}\\s*[:\\-–—]?\\s*`, "i"), "").trim();
  return withoutType || humanizeType(event.eventType);
}

function buildExplanation(event: LogEventRecord, title: string): string {
  const status = event.status ? ` Status: ${event.status}.` : "";
  const target = targetForEvent(event);
  const targetText = target === "-" ? "" : ` Target: ${target}.`;
  return `${title}.${status}${targetText}`.trim();
}

function targetForEvent(event: LogEventRecord): string {
  const text = `${event.summary} ${event.rawPreview}`;
  const path = text.match(/[A-Za-z]:\\[^\s"',}]+|(?:src|tests|src-tauri)[/\\][^\s"',}]+/)?.[0];
  return path ?? event.toolCallId ?? event.runId ?? event.requestId ?? "-";
}

export function humanizeType(value: string): string {
  return value
    .replace(/[_-]+/g, " ")
    .replace(/([a-z])([A-Z])/g, "$1 $2")
    .replace(/\b\w/g, (char) => char.toUpperCase());
}

/**
 * The readable expansion for one activity.
 *
 * This is the first thing a reader opens, so it answers: what happened, what
 * it affected, whether it worked, and whether anything is outstanding. It
 * carries no request/tool-call/event ids, no event type, no raw status or
 * cause, no exact ISO timestamp and no raw payload — all of that is in
 * Technical details, where it is still exact.
 */
export interface ReadableActivityDetail {
  title: string;
  narrative: string;
  result: string;
  affected: string | null;
  duration: string | null;
  started: string | null;
  /** Exactly what the expansion is allowed to show about the target. */
  command: string | null;
}

export function buildReadableActivityDetail(activity: RuntimeActivityItem): ReadableActivityDetail {
  const row = buildReadableActivityRow(activity);
  const knownFailure = describeRecordedFailure(activity);
  const event = presentRuntimeEvent(activity);
  const outcome = presentReadableOutcome({
    kind: activity.kind,
    severity: activity.eventSeverity ?? activity.severity,
    status: activity.status,
    recoveryOutcome: activity.recoveryOutcome,
    attentionState: activity.attentionState,
    taskOutcome: activity.taskOutcome,
  });
  const cause = presentReadableCause(activity.knownCause);
  const result = presentReadableResult(activity.consequence);
  const failed = outcome.outcome === "failed";
  const recovered = outcome.outcome === "recovered";

  const narrative = knownFailure
    ? knownFailure.nextStep ? [knownFailure.explanation, knownFailure.nextStep].join(" ") : ""
    : activity.kind === "error" ? ""
    : event ? event.description
    : failed || recovered
    ? [
        cause ?? (failed ? "The action failed. A more specific cause was not recorded." : "This attempt failed."),
        result,
        recovered ? "A later attempt linked to this one succeeded." : null,
      ].filter((value): value is string => Boolean(value)).join(" ")
    : result ?? "Recorded. No further detail was recorded.";

  const exactTarget = activity.target?.trim() || activity.primaryValue?.trim() || null;
  return {
    title: row.title,
    narrative,
    result: outcome.label,
    affected: row.primaryValue,
    duration: presentReadableDuration(activity.durationMs),
    started: presentReadableTime(activity.startedAt),
    // A command belongs in the expansion; a path is already the affected item
    // and would be said twice.
    command: exactTarget && isShellCommand(exactTarget) ? exactTarget : null,
  };
}

/** An argument list rather than a single path. */
function isShellCommand(value: string): boolean {
  return /\s/.test(value.trim());
}

/**
 * What "something needs attention" should say.
 *
 * Re-exported from the shared presentation layer so Runtime Logs cannot grow a
 * second opinion about attention. The runtime records attention as an opaque
 * id (`background-job:cmd-...`), which used to be printed as the summary; the
 * attention record's own title is the readable answer, and the id is only ever
 * used to look up a matching activity, never shown.
 */
export const resolveAttentionSummary = presentAttentionSummary;

function formatTime(value?: string | null): string {
  if (!value) return "-";
  const date = new Date(value);
  if (Number.isNaN(date.getTime())) return value;
  return date.toLocaleTimeString([], { hour: "numeric", minute: "2-digit" });
}

function formatDateTime(value?: string | null): string {
  if (!value) return "";
  const date = new Date(value);
  if (Number.isNaN(date.getTime())) return value;
  return `${date.toLocaleDateString([], { month: "short", day: "numeric" })} - ${date.toLocaleTimeString([], { hour: "numeric", minute: "2-digit" })}`;
}
