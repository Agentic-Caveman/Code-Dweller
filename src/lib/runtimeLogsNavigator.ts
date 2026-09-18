import type { LogEventDetail, LogEventRecord, LogsQuery, RuntimeActivityItem } from "../ipc/logs";
import type { SessionMetadata } from "../ipc/sessions";

export const LOG_CATEGORY_VALUES = [
  "overview",
  "tools",
  "permissions",
  "errors",
  "model_reasoning",
  "raw_events",
] as const;

export const LOG_CATEGORY_LABELS: Record<LogCategoryValue, string> = {
  overview: "Overview",
  tools: "Tools",
  permissions: "Permissions",
  errors: "Errors",
  model_reasoning: "Model / Reasoning",
  raw_events: "Raw Events",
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
    category: filters.category || null,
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
  return filters.category === "raw_events" || Boolean(filters.eventType || filters.status || filters.cause);
}

export function buildReadableActivityRow(activity: RuntimeActivityItem): RuntimeActivityRowModel {
  const rawToolName = activity.title.replace(/^Tool executed:\s*/i, "").trim();
  const isFlint = activity.runtime?.toLowerCase() === "flint" || rawToolName.toLowerCase() === "run_command";
  const title = isFlint
    ? "Flint ran a command"
    : activity.kind === "toolExecution" && rawToolName
      ? humanizeType(rawToolName)
      : activity.title;
  const primaryValue = activity.primaryValue?.trim() || null;
  const summary = cleanActivitySummary(activity.summary, rawToolName);

  return {
    title,
    description: summary || activity.title,
    primaryValue,
    categoryLabel: isFlint ? "Flint" : activity.category,
    runtimeLabel: activity.runtime ? humanizeType(activity.runtime) : null,
    severity: activity.severity === "error" ? "error" : activity.severity === "warning" ? "warning" : "info",
    statusLabel: humanizeType(activity.status ?? "recorded"),
  };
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
  const haystack = `${event.eventType} ${event.source ?? ""} ${event.summary}`.toLowerCase();
  if (haystack.includes("permission")) return "Permissions";
  if (haystack.includes("model") || haystack.includes("inference") || haystack.includes("llama")) return "Model / inference";
  if (haystack.includes("plan") || haystack.includes("planner") || haystack.includes("agent run") || haystack.includes("delegat")) {
    return "Planning / Subagents";
  }
  if (isErrorEvent(event)) return "Errors";
  if (haystack.includes("tool")) return "Tool calls";
  return "Raw events";
}

export function categoryValueForEvent(event: LogEventRecord): LogCategoryValue {
  const label = categoryForEvent(event);
  return LOG_CATEGORY_VALUES.find((value) => LOG_CATEGORY_LABELS[value] === label) ?? "raw_events";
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
  const value = `${event.eventType} ${event.status ?? ""} ${event.cause ?? ""} ${event.summary}`.toLowerCase();
  return value.includes("error") || value.includes("fail") || value.includes("failed") || value.includes("panic") || value.includes("timeout");
}

function severityForEvent(event: LogEventRecord): LogSeverity {
  if (isErrorEvent(event)) return "error";
  const value = `${event.status ?? ""} ${event.cause ?? ""}`.toLowerCase();
  if (value.includes("warn") || value.includes("denied") || value.includes("blocked")) return "warning";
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

function cleanActivitySummary(summary: string, toolName: string): string {
  let cleaned = summary.trim();
  if (toolName) {
    const escaped = toolName.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
    cleaned = cleaned.replace(new RegExp(`^${escaped}\\s*`, "i"), "");
  }
  return cleaned
    .replace(/\s*[·|]\s*/g, " · ")
    .replace(/^touched\s+/i, "Touched ")
    .trim();
}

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
