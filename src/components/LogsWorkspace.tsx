import { useEffect, useMemo, useState } from "react";
import { AlertTriangle, FileSearch, RefreshCw, Search } from "lucide-react";
import { useLogsStore } from "../stores/logsStore";
import {
  buildDetailModel,
  buildReadableEventRow,
  buildSessionOption,
  humanizeType,
  LOG_CATEGORY_LABELS,
  LOG_PRESET_QUERIES,
  LOG_CATEGORY_VALUES,
  type LogCategoryValue,
} from "../lib/runtimeLogsNavigator";
import type { LogEventRecord, RuntimeActivityDetail, RuntimeActivityItem } from "../ipc/logs";

function compactId(value?: string | null) {
  if (!value) return "-";
  return value.length > 18 ? `${value.slice(0, 8)}...${value.slice(-6)}` : value;
}

export function LogsWorkspace() {
  const files = useLogsStore((state) => state.files);
  const sessions = useLogsStore((state) => state.sessions);
  const facets = useLogsStore((state) => state.facets);
  const activities = useLogsStore((state) => state.activities);
  const events = useLogsStore((state) => state.events);
  const warnings = useLogsStore((state) => state.warnings);
  const activityDetail = useLogsStore((state) => state.activityDetail);
  const detail = useLogsStore((state) => state.detail);
  const relatedEvents = useLogsStore((state) => state.relatedEvents);
  const filters = useLogsStore((state) => state.filters);
  const loading = useLogsStore((state) => state.loading);
  const resultsLoadState = useLogsStore((state) => state.resultsLoadState);
  const detailLoadState = useLogsStore((state) => state.detailLoadState);
  const loadingMeta = useLogsStore((state) => state.loadingMeta);
  const rebuilding = useLogsStore((state) => state.rebuilding);
  const error = useLogsStore((state) => state.error);
  const detailError = useLogsStore((state) => state.detailError);
  const selectedActivityId = useLogsStore((state) => state.selectedActivityId);
  const selectedEventId = useLogsStore((state) => state.selectedEventId);
  const hasQueried = useLogsStore((state) => state.hasQueried);
  const setFilters = useLogsStore((state) => state.setFilters);
  const loadInitial = useLogsStore((state) => state.loadInitial);
  const loadFacets = useLogsStore((state) => state.loadFacets);
  const query = useLogsStore((state) => state.query);
  const rebuild = useLogsStore((state) => state.rebuild);
  const selectActivity = useLogsStore((state) => state.selectActivity);
  const selectEvent = useLogsStore((state) => state.selectEvent);

  useEffect(() => {
    void loadInitial();
  }, [loadInitial]);

  useEffect(() => {
    void loadFacets();
  }, [filters.sessionId, filters.logFile, loadFacets]);

  useEffect(() => {
    if (!filters.sessionId) return;
    if (!filters.category && !filters.eventType && !filters.status && !filters.cause && !filters.logFile) return;
    void query();
  }, [filters.sessionId, filters.category, filters.eventType, filters.status, filters.cause, filters.logFile, query]);

  const sessionOptions = useMemo(() => sessions.map(buildSessionOption), [sessions]);
  const detailModel = detail ? buildDetailModel(detail, relatedEvents) : null;
  const availableCategories = LOG_CATEGORY_VALUES;
  const presetQueries = Object.entries(LOG_PRESET_QUERIES);
  const showingRawEvents = filters.category === "raw_events";

  return (
    <div className="absolute bottom-6 left-[92px] right-6 top-[60px] grid min-w-0 grid-cols-[340px_minmax(380px,1fr)_440px] gap-4 overflow-hidden">
      <section className="flex min-h-0 flex-col rounded-[var(--r-md)] border border-[var(--glass-border)] bg-[var(--glass-bg-faint)] p-3">
        <div className="mb-3 flex items-center justify-between">
          <div className="flex items-center gap-2 text-[13px] font-semibold text-[var(--text-primary)]">
            <FileSearch size={15} /> Runtime Logs
          </div>
          <button
            type="button"
            title="Rebuild index"
            onClick={() => void rebuild()}
            disabled={rebuilding}
            className="flex h-8 w-8 items-center justify-center rounded-[7px] border border-[rgba(77,184,200,0.24)] bg-[rgba(77,184,200,0.07)] text-[var(--accent-cyan)] disabled:opacity-50"
          >
            <RefreshCw size={13} className={rebuilding ? "animate-spin" : ""} />
          </button>
        </div>

        <div className="flex min-h-0 flex-col gap-2">
          <SelectField
            label="Session"
            value={filters.sessionId}
            disabled={loadingMeta}
            onChange={(sessionId) => setFilters({ sessionId, category: "", eventType: "", status: "", cause: "" })}
            options={sessionOptions}
            placeholder={loadingMeta ? "Loading sessions..." : "Choose a session"}
          />
          <SelectField
            label="Category"
            value={filters.category}
            disabled={!filters.sessionId}
            onChange={(category) => setFilters({ category: category as "" | LogCategoryValue, eventType: "" })}
            options={availableCategories.map((value) => ({ value, label: LOG_CATEGORY_LABELS[value] }))}
            placeholder={filters.sessionId ? "Choose a category" : "Select a session first"}
          />
          <SelectField
            label="Event type"
            value={filters.eventType}
            disabled={!filters.sessionId || !facets}
            onChange={(eventType) => setFilters({ eventType })}
            options={(facets?.eventTypes ?? []).map((value) => ({ value, label: humanizeType(value) }))}
            placeholder="Any event type"
          />
          <div className="flex flex-col gap-1">
            <span className="text-[10px] font-semibold uppercase tracking-[0.04em] text-[var(--text-muted)]">Quick filters</span>
            <div className="flex flex-wrap gap-1.5">
              {presetQueries.map(([key, preset]) => {
                const active = filters.eventType === preset.eventTypeFilter;
                return (
                  <button
                    key={key}
                    type="button"
                    disabled={!filters.sessionId}
                    onClick={() => setFilters({ eventType: preset.eventTypeFilter, category: "" })}
                    className={`inline-flex h-7 items-center justify-center rounded-[7px] border px-2.5 text-[10px] font-semibold transition ${
                      active
                        ? "border-[rgba(77,184,200,0.36)] bg-[rgba(77,184,200,0.16)] text-[var(--accent-cyan)]"
                        : "border-[var(--glass-border)] bg-[rgba(8,14,24,0.28)] text-[var(--text-secondary)]"
                    } disabled:opacity-45`}
                  >
                    {preset.label}
                  </button>
                );
              })}
            </div>
          </div>
          <SelectField
            label="Status"
            value={filters.status}
            disabled={!filters.sessionId || !facets}
            onChange={(status) => setFilters({ status })}
            options={(facets?.statuses ?? []).map((value) => ({ value, label: value }))}
            placeholder="Any status"
          />
          <SelectField
            label="Cause"
            value={filters.cause}
            disabled={!filters.sessionId || !facets}
            onChange={(cause) => setFilters({ cause })}
            options={(facets?.causes ?? []).map((value) => ({ value, label: value }))}
            placeholder="Any cause"
          />
          <FilterInput label="Search" value={filters.text} onChange={(text) => setFilters({ text })} onSubmit={query} />
          <SelectField
            label="Log file"
            value={filters.logFile}
            onChange={(logFile) => setFilters({ logFile })}
            options={(facets?.logFiles ?? files?.files ?? []).map((value) => ({ value, label: value }))}
            placeholder="All files"
          />
          <button
            type="button"
            onClick={() => void query()}
            disabled={loading || (!filters.sessionId && !filters.category && !filters.eventType && !filters.text && !filters.logFile)}
            className="mt-1 inline-flex h-8 items-center justify-center gap-1.5 rounded-[7px] border border-[rgba(77,184,200,0.28)] bg-[rgba(77,184,200,0.08)] text-[11px] font-semibold text-[var(--accent-cyan)] disabled:opacity-45"
          >
            <Search size={12} /> {loading ? "Loading..." : "Show activity"}
          </button>
        </div>

        {(error || warnings.length > 0) && (
          <div className="mt-3 min-h-0 overflow-auto rounded-[7px] border border-[rgba(224,130,48,0.28)] bg-[rgba(224,130,48,0.07)] p-2 text-[10.5px] text-[var(--status-amber)]">
            {error ? <div>{error}</div> : null}
            {warnings.slice(0, 5).map((warning) => (
              <div key={warning.warningId} className="mt-1 flex gap-1.5">
                <AlertTriangle size={11} className="mt-0.5 shrink-0" />
                <span>{warning.logFileRef ?? "index"}:{warning.lineNumber ?? "-"} {warning.message}</span>
              </div>
            ))}
          </div>
        )}
      </section>

      <section className="flex min-h-0 flex-col overflow-hidden rounded-[var(--r-md)] border border-[var(--glass-border)] bg-[var(--glass-bg-faint)]">
        <div className="flex h-10 shrink-0 items-center justify-between border-b border-[var(--glass-border)] px-3">
          <span className="text-[13px] font-semibold text-[var(--text-primary)]">Results</span>
          <span className="mono text-[10px] text-[var(--text-muted)]">
            {loading ? "loading" : `${showingRawEvents ? events.length : activities.length} shown`}
          </span>
        </div>
        <div className="min-h-0 flex-1 overflow-auto">
          {resultsLoadState !== "loaded" ? (
            <ResultsState state={resultsLoadState} category={filters.category || "overview"} hasQueried={hasQueried} error={error} onRetry={query} />
          ) : showingRawEvents ? (
            events.map((event) => (
              <EventRow
                key={rawEventKey(event)}
                event={event}
                active={selectedEventId === event.eventId}
                onClick={() => void selectEvent(event.eventId)}
              />
            ))
          ) : (
            activities.map((activity) => (
              <ActivityRow
                key={activity.id}
                activity={activity}
                active={selectedActivityId === activity.id}
                onClick={() => void selectActivity(activity.id)}
              />
            ))
          )}
        </div>
      </section>

      <section className="flex min-h-0 flex-col overflow-hidden rounded-[var(--r-md)] border border-[var(--glass-border)] bg-[var(--glass-bg-faint)]">
        <div className="flex h-10 shrink-0 items-center justify-between border-b border-[var(--glass-border)] px-3">
          <span className="text-[13px] font-semibold text-[var(--text-primary)]">Detail</span>
          <span className="mono text-[10px] text-[var(--text-muted)]">{detailLoadState}</span>
        </div>
        {detailLoadState === "loading" ? (
          <div className="p-5 text-center text-[12px] text-[var(--text-muted)]">Loading detail...</div>
        ) : detailLoadState === "error" ? (
          <div className="p-5 text-center text-[12px] text-[var(--status-amber)]">{detailError ?? "Could not load detail."}</div>
        ) : activityDetail ? (
          <ActivityDetailPanel detail={activityDetail} />
        ) : detailModel ? (
          <div className="min-h-0 flex-1 overflow-auto p-3">
            <div className="mb-3 rounded-[7px] border border-[var(--glass-border)] bg-[rgba(8,14,24,0.28)] p-2">
              <div className="text-[12px] font-semibold text-[var(--text-primary)]">{detailModel.title}</div>
              <div className="mono mt-1 text-[10.5px] text-[var(--text-muted)]">
                req {compactId(detail?.correlationIds.requestId)} · run {compactId(detail?.correlationIds.runId)}
              </div>
            </div>
            {detailModel.sections.map((section) => (
              <DetailSection key={section.title} title={section.title} body={section.body} />
            ))}
            <details className="mt-3 rounded-[7px] border border-[var(--glass-border)] bg-[rgba(8,14,24,0.28)] p-2">
              <summary className="cursor-pointer text-[11px] font-semibold text-[var(--text-primary)]">{detailModel.advanced.title}</summary>
              <pre className="mt-2 max-h-[260px] overflow-auto whitespace-pre-wrap text-[10.5px] leading-4 text-[var(--text-secondary)]">
                {detailModel.advanced.rawJson}
              </pre>
            </details>
          </div>
        ) : (
          <div className="p-5 text-center text-[12px] text-[var(--text-muted)]">Select an event to load readable detail.</div>
        )}
      </section>
    </div>
  );
}

function ResultsState({
  state,
  category,
  hasQueried,
  error,
  onRetry,
}: {
  state: string;
  category: string;
  hasQueried: boolean;
  error: string | null;
  onRetry: () => Promise<void>;
}) {
  const label = LOG_CATEGORY_LABELS[category as LogCategoryValue] ?? "activity";
  if (state === "loading") {
    return <div className="p-5 text-center text-[12px] text-[var(--text-muted)]">Loading {label.toLowerCase()} for this session...</div>;
  }
  if (state === "error") {
    return (
      <div className="flex flex-col items-center gap-2 p-5 text-center text-[12px] text-[var(--status-amber)]">
        <div>{error ?? "Could not load activity."}</div>
        <button type="button" onClick={() => void onRetry()} className="rounded-[6px] border border-[rgba(224,130,48,0.28)] px-2 py-1 text-[10.5px] font-semibold">
          Retry
        </button>
      </div>
    );
  }
  if (state === "empty") {
    return <div className="p-5 text-center text-[12px] text-[var(--text-muted)]">No {label.toLowerCase()} found for this session.</div>;
  }
  return (
    <div className="p-5 text-center text-[12px] text-[var(--text-muted)]">
      {hasQueried ? "Choose a different session/category and click Show activity." : "Choose a session/category and click Show activity."}
    </div>
  );
}

function ActivityRow({ activity, active, onClick }: { activity: RuntimeActivityItem; active: boolean; onClick: () => void }) {
  const tone = activity.severity === "error" ? "text-[var(--status-red)]" : activity.severity === "warning" ? "text-[var(--status-amber)]" : "text-[var(--accent-cyan)]";
  return (
    <button
      type="button"
      aria-current={active ? "true" : undefined}
      onClick={onClick}
      className="grid w-full grid-cols-[82px_132px_1fr_86px] gap-3 border-b border-[var(--glass-border)] px-3 py-2.5 text-left hover:bg-[rgba(77,184,200,0.05)] aria-[current=true]:border-l-2 aria-[current=true]:border-l-[var(--accent-cyan)] aria-[current=true]:bg-[rgba(77,184,200,0.11)]"
    >
      <div className="mono min-w-0 truncate text-[10px] text-[var(--text-muted)]">{formatActivityTime(activity.startedAt)}</div>
      <div className="min-w-0">
        <div className={`truncate text-[11px] font-semibold ${tone}`}>{activity.title.replace(/^Tool executed:\s*/i, "")}</div>
        <div className="truncate text-[10px] text-[var(--text-muted)]">{activity.category}</div>
      </div>
      <div className="min-w-0">
        <div className="truncate text-[12px] font-semibold text-[var(--text-primary)]">{activity.primaryValue ?? activity.summary}</div>
        <div className="mt-0.5 truncate text-[10.5px] text-[var(--text-secondary)]">{activity.summary}</div>
      </div>
      <div className="min-w-0 text-right">
        <div className={`truncate text-[11px] font-semibold ${tone}`}>{activity.status ?? "recorded"}</div>
        <div className="mono truncate text-[10px] text-[var(--text-muted)]">{activity.rawEventRefs.length} raw</div>
      </div>
    </button>
  );
}

function ActivityDetailPanel({ detail }: { detail: RuntimeActivityDetail }) {
  const [copied, setCopied] = useState(false);

  const handleCopy = () => {
    const lines = [
      "Code Dweller — Session Diagnostic",
      "──────────────────────────────────",
      `Event:    ${detail.activity.title}`,
      `Time:     ${formatDiagnosticTime(detail.activity.startedAt)}`,
      `Category: ${detail.activity.category}`,
      `Status:   ${detail.activity.status ?? "recorded"}`,
      `Target:   ${detail.activity.primaryValue ?? "not recorded"}`,
      "",
      "What happened:",
      detail.whatHappened,
      "",
      "Related activity:",
      ...detail.timelineSummary,
    ];
    void navigator.clipboard.writeText(lines.join("\n")).then(() => {
      setCopied(true);
      window.setTimeout(() => setCopied(false), 2000);
    });
  };

  return (
    <div className="min-h-0 flex-1 overflow-auto p-3">
      <div className="mb-3 rounded-[7px] border border-[var(--glass-border)] bg-[rgba(8,14,24,0.28)] p-2">
        <div className="text-[12px] font-semibold text-[var(--text-primary)]">{detail.activity.title}</div>
      </div>
      <button
        type="button"
        onClick={handleCopy}
        className="mb-3 inline-flex h-8 w-full items-center justify-center gap-1.5 rounded-[7px] border border-[rgba(77,184,200,0.28)] bg-[rgba(77,184,200,0.08)] text-[11px] font-semibold text-[var(--accent-cyan)]"
      >
        {copied ? "Copied!" : "Copy Diagnostic"}
      </button>
      <DetailSection title="What happened" body={detail.whatHappened} />
      <DetailSection title="What ran / what it touched" body={detail.activity.primaryValue ?? "No target was recorded."} />
      <DetailSection title="Permission" body={permissionFromSummary(detail.activity.summary)} />
      <DetailSection title="Result" body={detail.activity.summary} />
      <DetailSection title="Related activity" body={detail.timelineSummary} />
      <details className="mt-3 rounded-[7px] border border-[var(--glass-border)] bg-[rgba(8,14,24,0.28)] p-2">
        <summary className="cursor-pointer text-[11px] font-semibold text-[var(--text-primary)]">Advanced</summary>
        <div className="mt-2 text-[11px] leading-5 text-[var(--text-secondary)]">
          {[...detail.whereItHappened, ...detail.technicalDetails].map((line, i) => (
            <div key={i}>{line}</div>
          ))}
        </div>
        <pre className="mt-3 max-h-[260px] overflow-auto whitespace-pre-wrap text-[10.5px] leading-4 text-[var(--text-secondary)]">
          {JSON.stringify(detail.rawEvents, null, 2)}
        </pre>
      </details>
    </div>
  );
}

function SelectField({
  label,
  value,
  options,
  placeholder,
  disabled,
  onChange,
}: {
  label: string;
  value: string;
  options: Array<{ value: string; label: string }>;
  placeholder: string;
  disabled?: boolean;
  onChange: (value: string) => void;
}) {
  return (
    <label className="flex flex-col gap-1">
      <span className="mono text-[10px] uppercase tracking-[0.8px] text-[var(--text-muted)]">{label}</span>
      <select
        value={value}
        disabled={disabled}
        onChange={(event) => onChange(event.currentTarget.value)}
        className="h-8 rounded-[7px] border border-[var(--border)] bg-[rgba(8,14,24,0.62)] px-2 text-[11px] text-[var(--text-primary)] outline-none disabled:opacity-50"
      >
        <option value="">{placeholder}</option>
        {options.map((option) => (
          <option key={option.value} value={option.value}>{option.label}</option>
        ))}
      </select>
    </label>
  );
}

function FilterInput({
  label,
  value,
  onChange,
  onSubmit,
}: {
  label: string;
  value: string;
  onChange: (value: string) => void;
  onSubmit: () => Promise<void>;
}) {
  return (
    <label className="flex flex-col gap-1">
      <span className="mono text-[10px] uppercase tracking-[0.8px] text-[var(--text-muted)]">{label}</span>
      <input
        value={value}
        onChange={(event) => onChange(event.currentTarget.value)}
        onKeyDown={(event) => {
          if (event.key === "Enter") void onSubmit();
        }}
        className="h-8 rounded-[7px] border border-[var(--border)] bg-[rgba(8,14,24,0.62)] px-2 text-[11px] text-[var(--text-primary)] outline-none placeholder:text-[var(--text-muted)]"
      />
    </label>
  );
}

function EventRow({ event, active, onClick }: { event: LogEventRecord; active: boolean; onClick: () => void }) {
  const row = buildReadableEventRow(event);
  const tone = row.severity === "error" ? "text-[var(--status-red)]" : row.severity === "warning" ? "text-[var(--status-amber)]" : "text-[var(--accent-cyan)]";
  return (
    <button
      type="button"
      aria-current={active ? "true" : undefined}
      onClick={onClick}
      className="grid w-full grid-cols-[86px_118px_1fr] gap-3 border-b border-[var(--glass-border)] px-3 py-2.5 text-left hover:bg-[rgba(77,184,200,0.05)] aria-[current=true]:border-l-2 aria-[current=true]:border-l-[var(--accent-cyan)] aria-[current=true]:bg-[rgba(77,184,200,0.11)]"
    >
      <div className="mono min-w-0 truncate text-[10px] text-[var(--text-muted)]">{row.time}</div>
      <div className="min-w-0">
        <div className={`truncate text-[11px] font-semibold ${tone}`}>{row.statusLabel}</div>
        <div className="truncate text-[10px] text-[var(--text-muted)]">{row.category}</div>
      </div>
      <div className="min-w-0">
        <div className="truncate text-[12px] font-semibold text-[var(--text-primary)]">{row.title}</div>
        <div className="mt-0.5 truncate text-[10.5px] text-[var(--text-secondary)]">{row.explanation}</div>
        <div className="mono mt-0.5 truncate text-[10px] text-[var(--text-muted)]">{row.targetLabel}</div>
      </div>
    </button>
  );
}

function DetailSection({ title, body }: { title: string; body: string | string[] }) {
  const lines = Array.isArray(body) ? body : [body];
  return (
    <div className="mt-3">
      <div className="mb-1 mono text-[10px] uppercase tracking-[0.8px] text-[var(--text-muted)]">{title}</div>
      <div className="rounded-[7px] border border-[var(--glass-border)] bg-[rgba(8,14,24,0.28)] p-2 text-[11px] leading-5 text-[var(--text-secondary)]">
        {lines.map((line, index) => (
          <div key={`${title}-${index}-${line.slice(0, 24)}`}>{line}</div>
        ))}
      </div>
    </div>
  );
}

function rawEventKey(event: LogEventRecord) {
  return [
    event.eventId,
    event.logRef.logFileRef,
    event.logRef.lineNumber,
    event.logRef.byteOffset,
  ].join(":");
}

function formatActivityTime(value?: string | null) {
  if (!value) return "-";
  const date = new Date(value);
  if (Number.isNaN(date.getTime())) return value;
  return date.toLocaleTimeString([], { hour: "numeric", minute: "2-digit" });
}

function formatDiagnosticTime(value?: string | null): string {
  if (!value) return "not recorded";
  const date = new Date(value);
  if (Number.isNaN(date.getTime())) return value;
  return date.toLocaleString([], {
    month: "short",
    day: "numeric",
    year: "numeric",
    hour: "numeric",
    minute: "2-digit",
  });
}

function permissionFromSummary(summary: string) {
  const match = summary.match(/Permission:\s*([^·]+)/i);
  return match ? match[1].trim() : "No permission requirement was recorded.";
}
