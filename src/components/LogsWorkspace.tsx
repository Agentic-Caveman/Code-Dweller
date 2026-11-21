import { useEffect, useMemo, useState } from "react";
import {
  AlertTriangle,
  Check,
  ChevronDown,
  ChevronRight,
  CircleAlert,
  Copy,
  FileSearch,
  Filter,
  Gauge,
  RefreshCw,
  Search,
  X,
} from "lucide-react";
import { useLogsStore, type DetailLoadState } from "../stores/logsStore";
import { groupIntoTurns, turnCountsLabel, type RuntimeTurn } from "../lib/runtimeLogTurns";
import { Dropdown } from "./ui/Dropdown";
import {
  buildDetailModel,
  buildReadableActivityDetail,
  buildReadableActivityRow,
  buildReadableEventRow,
  buildSessionOption,
  filtersRequireRawEvents,
  humanizeType,
  LOG_CATEGORY_LABELS,
  LOG_PRESET_QUERIES,
  resolveAttentionSummary,
  type LogCategoryValue,
} from "../lib/runtimeLogsNavigator";
import { presentReadableOutcome } from "../lib/toolTimelinePresentation";
import { summarizeRuntimeIncident, type RuntimeIncidentSummary } from "../lib/runtimeIncidentSummary";
import type {
  LogEventDetail,
  LogEventRecord,
  RuntimeActivityDetail,
  RuntimeActivityItem,
  RuntimeDoctorReport,
} from "../ipc/logs";
import { logsGetEventDetail, logsGetRuntimeDoctor } from "../ipc/logs";

const CATEGORY_OPTIONS: Array<{ value: LogCategoryValue; label: string; hint: string }> = [
  { value: "overview", label: "Activity", hint: "Readable session activity" },
  { value: "tools", label: "Actions", hint: "Commands, edits, and tool actions" },
  { value: "permissions", label: "Approvals", hint: "Allowed, denied, and waiting approvals" },
  { value: "errors", label: "Issues", hint: "Failures, interruptions, and work needing attention" },
  { value: "raw_events", label: "Technical records", hint: "Exact indexed event records" },
];

function RuntimeMetric({
  value,
  label,
  status,
  coverage,
}: {
  value: string | number;
  label: string;
  status: "measured" | "unavailable";
  coverage: "observed" | "missing" | "corrupt" | "unavailable" | "partial";
}) {
  if (status !== "measured" || coverage !== "observed" || value === 0 || value === "") return null;
  return (
    <span className="flex items-center gap-1.5">
      <span>{value} {label}</span>
    </span>
  );
}

export function LogsWorkspace({ onOpenSession, focusedEventIds = [], onClearFocusedEvents }: {
  onOpenSession?: (sessionId: string) => Promise<void>;
  focusedEventIds?: string[];
  onClearFocusedEvents?: () => void;
}) {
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
  const activityCount = useLogsStore((state) => state.activityCount);
  const activityHasMore = useLogsStore((state) => state.activityHasMore);
  const activityCoverage = useLogsStore((state) => state.activityCoverage);
  const activitySummary = useLogsStore((state) => state.activitySummary);
  const activityFacets = useLogsStore((state) => state.activityFacets);
  const lastRefreshedAt = useLogsStore((state) => state.lastRefreshedAt);
  const loadingOlder = useLogsStore((state) => state.loadingOlder);
  const setFilters = useLogsStore((state) => state.setFilters);
  const loadInitial = useLogsStore((state) => state.loadInitial);
  const loadFacets = useLogsStore((state) => state.loadFacets);
  const query = useLogsStore((state) => state.query);
  const loadOlder = useLogsStore((state) => state.loadOlder);
  const rebuild = useLogsStore((state) => state.rebuild);
  const selectActivity = useLogsStore((state) => state.selectActivity);
  const selectEvent = useLogsStore((state) => state.selectEvent);
  const [filtersOpen, setFiltersOpen] = useState(false);
  const [doctor, setDoctor] = useState<RuntimeDoctorReport | null>(null);
  const [questionView, setQuestionView] = useState<"all" | "issues" | "changes" | "time">("all");
  const [focusedDetails, setFocusedDetails] = useState<LogEventDetail[]>([]);
  const [focusedError, setFocusedError] = useState<string | null>(null);
  const focusedIds = focusedEventIds.join("\u0000");

  useEffect(() => {
    let active = true;
    setFocusedDetails([]);
    setFocusedError(null);
    if (!focusedIds) return () => { active = false; };
    void Promise.all(focusedIds.split("\u0000").map((id) => logsGetEventDetail(id)))
      .then((details) => {
        if (!active) return;
        setFocusedDetails(details.filter((detail): detail is LogEventDetail => detail !== null));
        if (details.some((detail) => detail === null)) {
          setFocusedError("Some recovery details could not be found in Runtime Logs.");
        }
      })
      .catch((error) => {
        console.warn("[runtime-logs] Recovery details could not be loaded:", error);
        if (active) setFocusedError("Couldn't load the saved recovery details.");
      });
    return () => { active = false; };
  }, [focusedIds]);

  useEffect(() => {
    void loadInitial();
  }, [loadInitial]);

  useEffect(() => {
    if (loadingMeta || filters.sessionId || sessions.length === 0) return;
    setFilters({
      sessionId: sessions[0].sessionId,
      category: "overview",
      eventType: "",
      status: "",
      cause: "",
    });
  }, [filters.sessionId, loadingMeta, sessions, setFilters]);

  useEffect(() => {
    void loadFacets();
  }, [filters.sessionId, filters.logFile, loadFacets]);

  useEffect(() => {
    if (!filters.sessionId) return;
    const delay = filters.text.trim() ? 260 : 0;
    const timer = window.setTimeout(() => void query(), delay);
    return () => window.clearTimeout(timer);
  }, [
    filters.sessionId,
    filters.category,
    filters.eventType,
    filters.status,
    filters.cause,
    filters.text,
    filters.logFile,
    query,
  ]);

  useEffect(() => {
    if (!filters.sessionId) {
      setDoctor(null);
      return;
    }
    setDoctor(null);
    let cancelled = false;
    void logsGetRuntimeDoctor(filters.sessionId)
      .then((report) => {
        if (!cancelled) setDoctor(report);
      })
      .catch(() => {
        if (!cancelled) setDoctor(null);
      });
    return () => {
      cancelled = true;
    };
  }, [filters.sessionId, activities, events]);

  const sessionOptions = useMemo(() => sessions.map(buildSessionOption), [sessions]);
  const showingRawEvents = filtersRequireRawEvents(filters);
  const shownCount = showingRawEvents ? events.length : activities.length;
  const proofFilterCount = showingRawEvents
    ? [filters.eventType, filters.status, filters.cause, filters.logFile].filter(Boolean).length
    : [filters.status].filter(Boolean).length;
  const selectedCategory = filters.category || "overview";
  const selectedSession = sessions.find((session) => session.sessionId === filters.sessionId) ?? null;
  const recordedRange = activityCoverage?.from || activityCoverage?.through
    ? `${formatDiagnosticTime(activityCoverage?.from)} → ${formatDiagnosticTime(activityCoverage?.through)}`
    : "Recorded range unavailable";
  // Evidence coverage describes how much history was read. It says nothing
  // about whether the work succeeded, so it is never styled as a success.
  const coverageLabel = activityCoverage
    ? activityCoverage.complete && !activityCoverage.truncated
      ? `History coverage: Complete · ${activityCoverage.eventCount.toLocaleString()} source records`
      : `History coverage: Partial · ${activityCoverage.eventCount.toLocaleString()} source records${activityCoverage.missingSources.length ? ` · affected sources: ${activityCoverage.missingSources.join(", ")}` : ""}`
    : "History coverage: not loaded";
  const terminalState = activitySummary?.state && activitySummary.state !== "unknown"
    ? humanizeType(activitySummary.state)
    : "Outcome not recorded";
  const terminalStateNote = activitySummary?.state && activitySummary.state !== "unknown"
    ? null
    : "This session predates or ended without an authoritative finalization record.";
  const unresolvedIssue = activitySummary?.unresolvedIncidents[0] ?? null;
  const attentionValue = unresolvedIssue
    ?? resolveAttentionSummary(
      activitySummary?.currentAttention,
      (id) => resolveAttentionFromActivities(id, activities),
    );
  const attentionNeedsWork = Boolean(unresolvedIssue) || activitySummary?.attentionState === "needs_attention";
  const incident = useMemo(() => summarizeRuntimeIncident(activities, activitySummary), [activities, activitySummary]);
  const turns = useMemo(() => {
    const grouped = groupIntoTurns(activities);
    // Every question view answers in the readable vocabulary, so a turn header
    // never shows the backend's `Tool executed: edit_file` underneath the row.
    const readable = grouped.map((turn) => ({ ...turn, title: readableTurnTitle(turn) }));
    if (questionView === "issues") {
      return readable.filter((turn) => turn.severity === "error" || turn.severity === "warning");
    }
    if (questionView === "changes") {
      // The backend already records which actions change things, so this asks
      // that field instead of pattern-matching tool names in the UI.
      return readable.filter((turn) => turn.activities.some((activity) => changesSomething(activity.action)));
    }
    if (questionView === "time") {
      return [...readable].sort((left, right) => (right.durationMs ?? -1) - (left.durationMs ?? -1));
    }
    return readable;
  }, [activities, questionView]);
  const timedTurns = turns.filter((turn) => turn.durationMs != null);
  const untimedTurnCount = turns.length - timedTurns.length;
  const slowestTurn = timedTurns[0] && questionView === "time" ? timedTurns[0] : null;

  const selectCategory = (category: LogCategoryValue) => {
    setQuestionView("all");
    setFilters({ category, eventType: "", status: "", cause: "", logFile: "" });
  };

  const clearFilters = () => {
    setQuestionView("all");
    setFilters({
      category: "overview",
      eventType: "",
      status: "",
      cause: "",
      text: "",
      logFile: "",
    });
  };

  return (
    <div
      data-testid="runtime-logs-workspace"
      className="absolute bottom-6 left-[calc(var(--app-nav-width)+32px)] right-6 top-[60px] flex min-w-0 flex-col gap-3 overflow-auto pr-1"
    >
      {focusedIds && (
        <section data-runtime-recovery-details="true" className="shrink-0 rounded-[var(--r-md)] border border-[var(--status-amber)] bg-[var(--glass-bg-faint)] p-3.5">
          <div className="flex items-center justify-between gap-3">
            <h2 className="text-subhead font-semibold text-[var(--text-primary)]">Interrupted file operations</h2>
            <button type="button" onClick={onClearFocusedEvents} className="rounded-control px-2 py-1 text-label text-[var(--text-secondary)] hover:bg-[var(--bg-hover)]">
              Back to activity
            </button>
          </div>
          {focusedDetails.length === 0 && !focusedError && <p className="mt-2 text-body text-[var(--text-secondary)]">Loading saved details…</p>}
          {focusedError && <p role="alert" className="mt-2 text-body text-[var(--status-red)]">{focusedError}</p>}
          {focusedDetails.map((entry) => <FocusedRecoveryDetail key={entry.event.eventId} detail={entry} />)}
        </section>
      )}
      <section className="shrink-0 rounded-[var(--r-md)] border border-[var(--glass-border)] bg-[var(--glass-bg-faint)] p-3.5">
        <div className="flex items-start justify-between gap-4">
          <div className="flex min-w-0 items-center gap-3">
            <div className="flex h-9 w-9 shrink-0 items-center justify-center rounded-panel border border-[rgba(var(--mode-accent-rgb),0.25)] bg-[rgba(var(--mode-accent-rgb),0.09)] text-[var(--mode-accent)]">
              <FileSearch size={16} />
            </div>
            <div className="min-w-0">
              <div className="text-subhead font-semibold text-[var(--text-primary)]">What happened in this session?</div>
              <div className="mt-0.5 text-meta text-[var(--text-muted)]">
                The recorded cause and next step come first. Expand activity only when you need supporting evidence.
              </div>
            </div>
          </div>
          <button
            type="button"
            title="Refresh runtime history"
            onClick={() => void query()}
            disabled={!filters.sessionId || loading}
            className="flex h-8 shrink-0 items-center justify-center gap-1.5 rounded-panel border border-[var(--glass-border)] bg-[rgba(16,16,18,0.3)] px-2.5 text-meta font-semibold text-[var(--text-secondary)] transition hover:border-[rgba(var(--mode-accent-rgb),0.28)] hover:text-[var(--mode-accent)] focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-[rgba(var(--mode-accent-rgb),0.45)] disabled:opacity-50"
          >
            <RefreshCw size={12} className={loading ? "animate-spin" : ""} />
            {loading ? "Refreshing" : "Refresh"}
          </button>
        </div>

        <div className="mt-3 grid grid-cols-1 gap-2.5 md:grid-cols-[minmax(210px,0.85fr)_minmax(260px,1.8fr)_auto]">
          <SelectField
            label="Session"
            value={filters.sessionId}
            disabled={loadingMeta}
            onChange={(sessionId) => {
              setDoctor(null);
              setFilters({ sessionId, category: "overview", eventType: "", status: "", cause: "", logFile: "" });
            }}
            options={sessionOptions}
            placeholder={loadingMeta ? "Loading sessions..." : "Choose a session"}
          />
          <SearchField
            value={filters.text}
            disabled={!filters.sessionId}
            onChange={(text) => setFilters({ text })}
            onSubmit={query}
          />
          <button
            type="button"
            aria-expanded={filtersOpen}
            onClick={() => setFiltersOpen((open) => !open)}
            className={`mt-[15px] inline-flex h-9 items-center justify-center gap-1.5 rounded-panel border px-3 text-meta font-semibold transition ${
              filtersOpen || proofFilterCount > 0
                ? "border-[rgba(var(--mode-accent-rgb),0.34)] bg-[rgba(var(--mode-accent-rgb),0.1)] text-[var(--mode-accent)]"
                : "border-[var(--glass-border)] bg-[rgba(16,16,18,0.3)] text-[var(--text-secondary)]"
            }`}
          >
            <Filter size={12} /> More filters{proofFilterCount ? ` · ${proofFilterCount}` : ""}
            {filtersOpen ? <ChevronDown size={12} /> : <ChevronRight size={12} />}
          </button>
        </div>

        {filters.sessionId ? (
          <div className="mt-4" data-runtime-incident-summary="true">
            <div className="flex flex-wrap items-center justify-between gap-2 text-label text-[var(--text-muted)]">
              <span>{selectedSession?.title?.trim() || selectedSession?.sessionId || filters.sessionId} · {recordedRange}</span>
              <span>{incident ? "Needs attention" : terminalState}</span>
            </div>
            {incident ? <RuntimeIncidentLead
              incident={incident}
              sessionId={filters.sessionId}
              currentModel={selectedSession?.mainModelBinding ? {
                modelId: selectedSession.mainModelBinding.modelId,
                providerId: selectedSession.mainModelBinding.providerId,
              } : null}
              onOpenSession={onOpenSession}
            /> : (
              <p className="mb-0 mt-2 text-body text-[var(--text-secondary)]">
                {terminalState === "Outcome not recorded" ? (terminalStateNote ?? "No final result is available.") : `Session outcome: ${terminalState}.`}
              </p>
            )}
            <details className="mt-3 text-label text-[var(--text-muted)]">
              <summary className="cursor-pointer">Session record details</summary>
              <p className="mb-0 mt-2">{coverageLabel}. Last refreshed: {lastRefreshedAt ? formatDiagnosticTime(lastRefreshedAt) : "not refreshed"}.</p>
              {attentionNeedsWork && !incident ? <p className="mb-0 mt-1">{attentionValue}</p> : null}
              {incident?.evidence ? <p className="mb-0 mt-1">{incident.evidence}</p> : null}
            </details>
          </div>
        ) : null}

        <div className="mt-2.5 flex flex-wrap items-center gap-1.5" aria-label="Runtime questions">
          {([
            ["issues", "What went wrong?"],
            ["changes", "What changed?"],
            ["time", "Where did time go?"],
          ] as const).map(([value, label]) => (
            <button
              key={value}
              type="button"
              aria-pressed={questionView === value}
              disabled={!filters.sessionId || showingRawEvents}
              onClick={() => setQuestionView((current) => current === value ? "all" : value)}
              className={`inline-flex h-7 items-center rounded-full border px-2.5 text-meta font-semibold transition focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-[rgba(var(--mode-accent-rgb),0.4)] disabled:opacity-40 ${questionView === value ? "border-[rgba(var(--mode-accent-rgb),0.38)] bg-[rgba(var(--mode-accent-rgb),0.12)] text-[var(--mode-accent)]" : "border-[var(--glass-border)] text-[var(--text-secondary)]"}`}
            >
              {label}
            </button>
          ))}
        </div>

        {questionView === "time" && !showingRawEvents ? (
          <div className="mt-2 text-meta text-[var(--text-secondary)]" data-runtime-timing-summary>
            {slowestTurn?.durationMs != null
              ? `Longest recorded request span: ${formatDuration(slowestTurn.durationMs)}. This measures elapsed event time, not CPU use.`
              : "No request durations are available in these records."}
            {untimedTurnCount > 0 ? ` ${untimedTurnCount} ${untimedTurnCount === 1 ? "request has" : "requests have"} no measured span.` : ""}
          </div>
        ) : null}

        <div className="mt-2.5 flex flex-wrap items-center gap-1.5" aria-label="Log categories">
          {CATEGORY_OPTIONS.map((category) => {
            const active = category.value === "raw_events"
              ? showingRawEvents
              : selectedCategory === category.value && !showingRawEvents;
            return (
              <button
                key={category.value}
                type="button"
                title={category.hint}
                aria-pressed={active}
                disabled={!filters.sessionId}
                onClick={() => selectCategory(category.value)}
                className={`inline-flex h-7 items-center rounded-full border px-2.5 text-meta font-semibold transition disabled:opacity-40 ${
                  active
                    ? "border-[rgba(var(--mode-accent-rgb),0.38)] bg-[rgba(var(--mode-accent-rgb),0.15)] text-[var(--mode-accent)]"
                    : "border-[var(--glass-border)] bg-[rgba(16,16,18,0.24)] text-[var(--text-secondary)] hover:text-[var(--text-primary)]"
                }`}
              >
                {category.label}
              </button>
            );
          })}
          {(filters.text || proofFilterCount > 0 || selectedCategory !== "overview") && (
            <button
              type="button"
              onClick={clearFilters}
              className="ml-1 inline-flex h-7 items-center gap-1 rounded-panel px-2 text-meta font-semibold text-[var(--text-muted)] transition hover:bg-[rgba(231,229,224,0.05)] hover:text-[var(--text-primary)]"
            >
              <X size={11} /> Clear
            </button>
          )}
        </div>

        {filtersOpen ? (
          <div className="mt-3 rounded-panel border border-[var(--glass-border)] bg-[rgba(16,16,18,0.22)] p-3">
            {showingRawEvents ? (
              <>
                <div className="grid grid-cols-1 gap-2.5 sm:grid-cols-2 xl:grid-cols-4">
                  <SelectField
                    label="Exact event type"
                    value={filters.eventType}
                    disabled={!filters.sessionId || !facets}
                    onChange={(eventType) => setFilters({ eventType })}
                    options={(facets?.eventTypes ?? []).map((value) => ({ value, label: humanizeType(value) }))}
                    placeholder="Any event type"
                  />
                  <SelectField
                    label="Exact status"
                    value={filters.status}
                    disabled={!filters.sessionId || !facets}
                    onChange={(status) => setFilters({ status })}
                    options={(facets?.statuses ?? []).map((value) => ({ value, label: humanizeType(value) }))}
                    placeholder="Any exact status"
                  />
                  <SelectField
                    label="Exact cause"
                    value={filters.cause}
                    disabled={!filters.sessionId || !facets}
                    onChange={(cause) => setFilters({ cause })}
                    options={(facets?.causes ?? []).map((value) => ({ value, label: humanizeType(value) }))}
                    placeholder="Any cause"
                  />
                  <SelectField
                    label="Source record"
                    value={filters.logFile}
                    onChange={(logFile) => setFilters({ logFile })}
                    options={(facets?.logFiles ?? files?.files ?? []).map((value) => ({ value, label: value }))}
                    placeholder="All indexed files"
                  />
                </div>
                <div className="mt-2.5 flex flex-wrap items-center gap-1.5">
                  <span className="mr-1 text-label font-semibold uppercase tracking-[0.08em] text-[var(--text-muted)]">Technical shortcuts</span>
                  {Object.entries(LOG_PRESET_QUERIES).map(([key, preset]) => {
                    const active = filters.eventType === preset.eventTypeFilter;
                    return (
                      <button
                        key={key}
                        type="button"
                        disabled={!filters.sessionId}
                        onClick={() => setFilters({ eventType: active ? "" : preset.eventTypeFilter })}
                        className={`inline-flex h-6 items-center rounded-control border px-2 text-label font-semibold transition disabled:opacity-40 ${active ? "border-[rgba(var(--mode-accent-rgb),0.34)] bg-[rgba(var(--mode-accent-rgb),0.12)] text-[var(--mode-accent)]" : "border-[var(--glass-border)] text-[var(--text-secondary)]"}`}
                      >
                        {preset.label}
                      </button>
                    );
                  })}
                  <span className="ml-auto text-label text-[var(--text-muted)]">These filters operate on exact indexed records.</span>
                </div>
              </>
            ) : (
              <div className="max-w-sm">
                <SelectField
                  label="Outcome / status"
                  value={filters.status}
                  disabled={!filters.sessionId}
                  onChange={(status) => setFilters({ status })}
                  options={[...new Set(["recovered", "unresolved", "needs_attention", "completed", "cancelled", ...(activityFacets?.statuses ?? [])])].map((value) => ({ value, label: humanizeType(value) }))}
                  placeholder="Any outcome or status"
                />
              </div>
            )}
          </div>
        ) : null}

        <details className="mt-3 rounded-panel border border-[var(--glass-border)] bg-[rgba(16,16,18,0.18)] p-2.5">
          <summary className="cursor-pointer rounded-control text-meta font-semibold text-[var(--text-secondary)] outline-none focus-visible:ring-2 focus-visible:ring-[rgba(var(--mode-accent-rgb),0.42)]">
            Diagnostics and maintenance
          </summary>
          <div className="mt-3 flex flex-col gap-3">
            <div className="flex flex-wrap items-center justify-between gap-2">
              <div className="text-label text-[var(--text-muted)]">Rebuild only when the local index itself is stale or damaged.</div>
              <button
                type="button"
                onClick={() => void rebuild()}
                disabled={rebuilding}
                className="flex h-8 items-center gap-1.5 rounded-panel border border-[var(--glass-border)] px-2.5 text-meta font-semibold text-[var(--text-secondary)] focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-[rgba(var(--mode-accent-rgb),0.42)] disabled:opacity-50"
              >
                <RefreshCw size={12} className={rebuilding ? "animate-spin" : ""} /> {rebuilding ? "Rebuilding" : "Rebuild index"}
              </button>
            </div>
            {doctor ? (
              <div data-testid="runtime-doctor-efficiency" className="rounded-panel border border-[rgba(var(--mode-accent-rgb),0.18)] p-2.5">
                <div className="flex items-center gap-2 text-meta font-semibold text-[var(--text-primary)]"><Gauge size={12} /> Runtime Doctor</div>
                <div className="mt-1.5 grid grid-cols-1 gap-x-5 gap-y-1 text-label text-[var(--text-secondary)] sm:grid-cols-2 lg:grid-cols-4">
                  <RuntimeMetric value={doctor.toolLoopEfficiency.modelRounds} label="model rounds" status={doctor.metricStatus.modelRounds} coverage={doctor.metricCoverage.modelRounds} />
                  <RuntimeMetric value={doctor.toolLoopEfficiency.toolCalls} label="tool calls" status={doctor.metricStatus.toolCalls} coverage={doctor.metricCoverage.toolCalls} />
                  <RuntimeMetric value={doctor.toolLoopEfficiency.failedAttempts} label="failed attempts" status={doctor.metricStatus.failedAttempts} coverage={doctor.metricCoverage.failedAttempts} />
                  <RuntimeMetric value={doctor.toolLoopEfficiency.cacheHits} label="cache hits" status={doctor.metricStatus.cacheHits} coverage={doctor.metricCoverage.cacheHits} />
                  <RuntimeMetric value={doctor.toolLoopEfficiency.validationRuns} label="validation runs" status={doctor.metricStatus.validationRuns} coverage={doctor.metricCoverage.validationRuns} />
                  <RuntimeMetric value={formatDuration(doctor.toolLoopEfficiency.modelWaitMs)} label="model wait" status={doctor.metricStatus.modelWaitMs} coverage={doctor.metricCoverage.modelWaitMs} />
                  <RuntimeMetric value={formatDuration(doctor.toolLoopEfficiency.permissionWaitMs)} label="permission wait" status={doctor.metricStatus.permissionWaitMs} coverage={doctor.metricCoverage.permissionWaitMs} />
                </div>
                {doctor.findings.length ? <div className="mt-2 text-label leading-4 text-[var(--text-muted)]">{doctor.findings.join(" ")}</div> : null}
              </div>
            ) : null}
          </div>
        </details>

        {(error || warnings.length > 0) && (
          <div className="mt-3 flex max-h-20 items-start gap-2 overflow-auto rounded-panel border border-[rgba(224,130,48,0.28)] bg-[rgba(224,130,48,0.07)] px-2.5 py-2 text-meta text-[var(--status-amber)]">
            <AlertTriangle size={12} className="mt-0.5 shrink-0" />
            <div>
              {error ? <div>{error}</div> : null}
              {warnings.slice(0, 4).map((warning) => (
                <div key={`${warning.warningId}-${warning.logFileRef ?? "index"}-${warning.lineNumber ?? 0}`}>
                  <span className="font-semibold">{warning.warningId === "logs-session-unlinkable" ? "Session coverage:" : "Index health:"}</span> {warning.message}
                </div>
              ))}
            </div>
          </div>
        )}
      </section>

      <section className="flex flex-none flex-col rounded-[var(--r-md)] border border-[var(--glass-border)] bg-[var(--glass-bg-faint)]">
        <div className="flex h-11 shrink-0 items-center justify-between border-b border-[var(--glass-border)] px-3.5">
          <div className="min-w-0">
            <div className="text-body font-semibold text-[var(--text-primary)]">
              {showingRawEvents ? "Technical records" : "Activity"}
            </div>
            <div className="mt-0.5 text-label text-[var(--text-muted)]">
              {showingRawEvents
                ? "Exact indexed records with correlation and source evidence."
                : questionView === "time"
                  ? "Longest recorded turns first."
                  : questionView === "changes"
                    ? "Turns that contain recorded file-changing actions."
                    : questionView === "issues"
                      ? "Turns with failures, interruptions, or current attention."
                      : "Actions, approvals, issues, and finalization are grouped into readable turns."}
            </div>
          </div>
          <div className="mono shrink-0 text-label text-[var(--text-muted)]">
            {loading ? "searching..." : showingRawEvents
              ? `${shownCount} source records shown`
              : `${shownCount} activity steps shown${activityHasMore ? ` of ${activityCount}` : ""}${activityCoverage ? ` · ${activityCoverage.eventCount} source records` : ""}`}
          </div>
        </div>

        <div>
          {resultsLoadState !== "loaded" ? (
            <ResultsState
              state={resultsLoadState}
              category={filters.category || "overview"}
              hasQueried={hasQueried}
              error={error}
              sessionUnlinkable={warnings.some((warning) => warning.warningId === "logs-session-unlinkable")}
              onRetry={query}
            />
          ) : showingRawEvents ? (
            events.map((event) => {
              const active = selectedEventId === event.eventId;
              return (
                <EventRow
                  key={rawEventKey(event)}
                  event={event}
                  active={active}
                  detailState={active ? detailLoadState : "none"}
                  detailError={active ? detailError : null}
                  detail={active ? detail : null}
                  relatedEvents={active ? relatedEvents : []}
                  onClick={() => void selectEvent(active ? null : event.eventId)}
                />
              );
            })
          ) : turns.length === 0 ? (
            <EmptyState
              icon={<Search size={16} />}
              title="No loaded activity matches this question"
              body={activityHasMore ? "Load older activity to search farther back in this session." : "Choose another question or clear filters."}
            />
          ) : (
            <>
              {turns.map((turn) => (
                <TurnGroup
                  key={turn.key}
                  turn={turn}
                  // The incident summary already explains the failure; steps
                  // stay available on demand without opening a second tree.
                  defaultOpen={false}
                  selectedActivityId={selectedActivityId}
                  detailLoadState={detailLoadState}
                  detailError={detailError}
                  activityDetail={activityDetail}
                  onSelectActivity={selectActivity}
                />
              ))}
              {activityHasMore ? (
                <div className="flex justify-center p-3">
                  <button
                    type="button"
                    disabled={loadingOlder}
                    onClick={() => void loadOlder()}
                    className="rounded-panel border border-[var(--glass-border)] px-3 py-1.5 text-meta font-semibold text-[var(--text-secondary)] focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-[rgba(var(--mode-accent-rgb),0.42)] disabled:opacity-50"
                  >
                    {loadingOlder ? "Loading older activity…" : `Load older · ${Math.max(0, activityCount - activities.length)} remaining`}
                  </button>
                </div>
              ) : null}
            </>
          )}
        </div>
      </section>
    </div>
  );
}

function FocusedRecoveryDetail({ detail }: { detail: LogEventDetail }) {
  const root = detail.safeEventFields;
  const payload = root && typeof root === "object" && "payload" in root
    ? (root as { payload?: unknown }).payload : null;
  const fields = payload && typeof payload === "object" ? payload as Record<string, unknown> : {};
  const affected = Array.isArray(fields.affectedPaths)
    ? fields.affectedPaths.filter((path): path is string => typeof path === "string") : [];
  return (
    <div className="mt-2 border-t border-[var(--glass-border)] pt-3" data-runtime-recovery-event-id={detail.event.eventId}>
      <p className="text-body text-[var(--text-secondary)]">{typeof fields.reason === "string" ? fields.reason : detail.event.summary}</p>
      <details className="mt-2 text-label text-[var(--text-muted)]">
        <summary className="cursor-pointer font-semibold">Technical details</summary>
        <div className="mt-2 space-y-1 break-all">
          {affected.map((path) => <p key={path}>Affected path: {path}</p>)}
          {typeof fields.evidencePath === "string" && <p>Preserved records: {fields.evidencePath}</p>}
          <p>Source log: {detail.sourceLogRef.logFileRef}, line {detail.sourceLogRef.lineNumber}</p>
        </div>
        <pre className="mt-2 max-h-64 overflow-auto whitespace-pre-wrap break-words">{JSON.stringify(detail.safeEventFields, null, 2)}</pre>
      </details>
    </div>
  );
}

/** First-level answer only. Raw evidence is available below, never nested here. */
export function RuntimeIncidentLead({ incident, sessionId, currentModel, onOpenSession }: {
  incident: RuntimeIncidentSummary;
  sessionId?: string;
  currentModel?: { modelId: string; providerId: string } | null;
  onOpenSession?: (sessionId: string) => Promise<void>;
}) {
  const [actionMessage, setActionMessage] = useState("");
  const copyDiagnostic = async () => {
    const summary = [incident.title, incident.explanation,
      incident.nextStep ? `What to do: ${incident.nextStep}` : null,
      incident.evidence].filter(Boolean).join("\n");
    try {
      await navigator.clipboard.writeText(summary);
      setActionMessage("Diagnostic copied.");
    } catch {
      setActionMessage("Couldn't copy diagnostic. Clipboard access was unavailable.");
    }
  };
  return (
    <div className="mt-3 border-l-[3px] border-[var(--status-red)] pl-3" role="status" data-runtime-incident-lead>
      <h3 className="m-0 text-subhead font-semibold text-[var(--text-primary)]">{incident.title}</h3>
      {currentModel?.modelId && currentModel.providerId ? (
        <div className="mt-1 text-label text-[var(--text-muted)]">
          Currently selected for this session: {currentModel.modelId} · {currentModel.providerId}
        </div>
      ) : null}
      <p className="mb-0 mt-1.5 max-w-[90ch] text-body leading-5 text-[var(--text-secondary)]">{incident.explanation}</p>
      {incident.nextStep ? <p className="mb-0 mt-2 text-body leading-5 text-[var(--text-primary)]"><strong>What to do:</strong> {incident.nextStep}</p> : null}
      <div className="mt-3 flex flex-wrap items-center gap-3 text-meta">
        {sessionId && onOpenSession ? (
          <button type="button" className="font-semibold text-[var(--mode-accent)] hover:underline" onClick={() => {
            void onOpenSession(sessionId).catch((error) => {
              setActionMessage(error instanceof Error ? error.message : "Couldn't open this session.");
            });
          }}>Open session to retry or change model</button>
        ) : null}
        <button type="button" className="font-semibold text-[var(--text-secondary)] hover:underline" onClick={() => void copyDiagnostic()}>
          Copy diagnostic
        </button>
      </div>
      {actionMessage ? <p className="mb-0 mt-2 text-label text-[var(--text-muted)]" aria-live="polite">{actionMessage}</p> : null}
    </div>
  );
}

function ResultsState({
  state,
  category,
  hasQueried,
  error,
  sessionUnlinkable,
  onRetry,
}: {
  state: string;
  category: string;
  hasQueried: boolean;
  error: string | null;
  sessionUnlinkable: boolean;
  onRetry: () => Promise<void>;
}) {
  const label = LOG_CATEGORY_LABELS[category as LogCategoryValue] ?? "activity";
  if (state === "loading") {
    return (
      <EmptyState
        icon={<RefreshCw size={16} className="animate-spin" />}
        title={`Searching ${label.toLowerCase()}`}
        body="Reading the local index and grouping related records..."
      />
    );
  }
  if (state === "error") {
    return (
      <EmptyState
        icon={<CircleAlert size={16} />}
        title="Runtime history could not be loaded"
        body={error ?? "The local event index did not answer the query."}
        action={
          <button type="button" onClick={() => void onRetry()} className="rounded-control border border-[rgba(224,130,48,0.28)] px-2.5 py-1 text-meta font-semibold text-[var(--status-amber)]">
            Try again
          </button>
        }
      />
    );
  }
  if (state === "empty") {
    return (
      <EmptyState
        icon={<Search size={16} />}
        title={`No ${label.toLowerCase()} matched`}
        body={
          sessionUnlinkable
            ? "This older session was recorded before session-tagged logging, so its runtime history cannot be linked. New sessions are linked automatically."
            : "Try a broader phrase, choose Activity, or clear the technical filters."
        }
      />
    );
  }
  return (
    <EmptyState
      icon={<FileSearch size={16} />}
      title={hasQueried ? "Choose another view" : "Choose a session"}
      body={hasQueried ? "Change the category or search to explore a different part of the timeline." : "Select a session to see what Flint and Code Dweller did."}
    />
  );
}

function EmptyState({ icon, title, body, action }: { icon: React.ReactNode; title: string; body: string; action?: React.ReactNode }) {
  return (
    <div className="flex min-h-52 flex-col items-center justify-center px-6 py-10 text-center">
      <div className="mb-2 flex h-8 w-8 items-center justify-center rounded-panel border border-[var(--glass-border)] bg-[rgba(16,16,18,0.3)] text-[var(--text-muted)]">{icon}</div>
      <div className="text-body font-semibold text-[var(--text-primary)]">{title}</div>
      <div className="mt-1 max-w-lg text-meta leading-4 text-[var(--text-muted)]">{body}</div>
      {action ? <div className="mt-3">{action}</div> : null}
    </div>
  );
}

/**
 * One request, with its steps folded inside it.
 *
 * The header carries what a reader wants before deciding to open anything:
 * when it started, what it did, how many tools and failures it involved, and
 * how long it took. An unattached activity renders as itself, with no header
 * pretending it was part of a turn.
 */
function TurnGroup({
  turn,
  defaultOpen,
  selectedActivityId,
  detailLoadState,
  detailError,
  activityDetail,
  onSelectActivity,
}: {
  turn: RuntimeTurn;
  defaultOpen: boolean;
  selectedActivityId: string | null;
  detailLoadState: DetailLoadState;
  detailError: string | null;
  activityDetail: RuntimeActivityDetail | null;
  onSelectActivity: (id: string | null) => void | Promise<void>;
}) {
  const [open, setOpen] = useState(defaultOpen);
  const rows = turn.activities.map((activity) => {
    const active = selectedActivityId === activity.id;
    return (
      <ActivityRow
        key={activity.id}
        activity={activity}
        active={active}
        detailState={active ? detailLoadState : "none"}
        detailError={active ? detailError : null}
        detail={active ? activityDetail : null}
        onClick={() => void onSelectActivity(active ? null : activity.id)}
      />
    );
  });

  if (turn.standalone) return <>{rows}</>;

  const tone = toneClasses(turn.severity);
  const counts = turnCountsLabel(turn);
  return (
    <section data-runtime-turn={turn.requestId ?? turn.key} data-turn-open={open}>
      <button
        type="button"
        aria-expanded={open}
        onClick={() => setOpen((value) => !value)}
        className="flex w-full flex-wrap items-center gap-2 border-b border-[var(--glass-border)] bg-[rgba(16,16,18,0.34)] px-3.5 py-2 text-left transition hover:bg-[rgba(231,229,224,0.04)] focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-[rgba(var(--mode-accent-rgb),0.42)] sm:flex-nowrap sm:gap-3"
      >
        <span className="mono w-[64px] shrink-0 text-label text-[var(--text-muted)]">
          {formatActivityTime(turn.startedAt)}
        </span>
        <span className={`h-2 w-2 shrink-0 rounded-full ${tone.dot}`} />
        <span className="min-w-0 flex-1 truncate text-body font-semibold text-[var(--text-primary)]">
          {turn.title}
        </span>
        {counts ? <span className="mono shrink-0 text-label text-[var(--text-muted)]">{counts}</span> : null}
        {turn.durationMs != null ? (
          <span className="mono shrink-0 text-label text-[var(--text-muted)]">{formatDuration(turn.durationMs)}</span>
        ) : null}
        <span className="shrink-0 text-[var(--text-muted)]">
          {open ? <ChevronDown size={14} /> : <ChevronRight size={14} />}
        </span>
      </button>
      {open ? <div className="border-l-2 border-[rgba(var(--mode-accent-rgb),0.22)]">{rows}</div> : null}
    </section>
  );
}

function ActivityRow({
  activity,
  active,
  detailState,
  detailError,
  detail,
  onClick,
}: {
  activity: RuntimeActivityItem;
  active: boolean;
  detailState: DetailLoadState;
  detailError: string | null;
  detail: RuntimeActivityDetail | null;
  onClick: () => void;
}) {
  const row = buildReadableActivityRow(activity);
  const tone = toneClasses(row.severity);
  const RowElement = row.hasReadableDetail ? "button" : "div";
  return (
    <article className={`border-b border-[var(--glass-border)] ${active ? "bg-[rgba(var(--mode-accent-rgb),0.065)]" : ""}`}>
      <RowElement
        type={row.hasReadableDetail ? "button" : undefined}
        aria-expanded={row.hasReadableDetail ? active : undefined}
        onClick={row.hasReadableDetail ? onClick : undefined}
        className="grid w-full grid-cols-[54px_minmax(0,1fr)_18px] gap-2 px-3 py-3 text-left transition hover:bg-[rgba(231,229,224,0.04)] focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-[rgba(var(--mode-accent-rgb),0.42)] sm:grid-cols-[64px_minmax(0,1fr)_104px_18px] sm:gap-3 sm:px-3.5"
      >
        <div className="pt-0.5">
          <div className="mono text-label text-[var(--text-muted)]">{formatActivityTime(activity.startedAt)}</div>
          <div className={`mt-2 h-2 w-2 rounded-full ${tone.dot}`} />
        </div>
        <div className="min-w-0">
          <div className="flex flex-wrap items-center gap-1.5">
            <span className="text-body font-semibold text-[var(--text-primary)]">{row.title}</span>
            <span className="rounded-full border border-[var(--glass-border)] bg-[rgba(16,16,18,0.28)] px-1.5 py-0.5 text-micro font-semibold uppercase tracking-[0.06em] text-[var(--text-muted)]">
              {row.categoryLabel}
            </span>
            {row.runtimeLabel && row.categoryLabel !== row.runtimeLabel ? (
              <span className="rounded-full border border-[rgba(var(--mode-accent-rgb),0.26)] bg-[rgba(var(--mode-accent-rgb),0.08)] px-1.5 py-0.5 text-micro font-semibold uppercase tracking-[0.06em] text-[var(--mode-accent)]">
                {row.runtimeLabel}
              </span>
            ) : null}
          </div>
          {row.primaryValue ? (
            <div className="mono mt-1.5 max-w-full truncate rounded-control border border-[rgba(var(--mode-accent-rgb),0.14)] bg-[rgba(10,10,12,0.38)] px-2 py-1 text-meta text-[var(--text-primary)]">
              {row.primaryValue}
            </div>
          ) : null}
          <div className="mt-1.5 line-clamp-2 text-meta leading-4 text-[var(--text-secondary)]">{row.description}</div>
        </div>
        <div className="col-start-2 row-start-2 pt-0.5 text-left sm:col-start-3 sm:row-start-1 sm:text-right">
          <span className={`inline-flex rounded-full border px-2 py-0.5 text-label font-semibold ${tone.badge}`}>
            {row.statusLabel}
          </span>
          <div className="mono mt-2 text-micro text-[var(--text-muted)]">{formatDuration(activity.durationMs)}</div>
        </div>
        <div className="col-start-3 row-start-1 pt-1 text-[var(--text-muted)] sm:col-start-4">
          {row.hasReadableDetail ? (active ? <ChevronDown size={14} /> : <ChevronRight size={14} />) : null}
        </div>
      </RowElement>
      {active && row.hasReadableDetail ? (
        <InlineDetailState state={detailState} error={detailError}>
          {detail ? <ActivityDetailPanel detail={detail} /> : null}
        </InlineDetailState>
      ) : null}
    </article>
  );
}

function ActivityDetailPanel({ detail }: { detail: RuntimeActivityDetail }) {
  const [copyState, setCopyState] = useState<"idle" | "summary" | "technical" | "error">("idle");
  const readable = buildReadableActivityDetail(detail.activity);
  const permission = detail.activity.kind === "permissionDecision"
    ? humanizeType(detail.activity.consequence ?? detail.activity.status ?? "recorded")
    : null;

  const summaryText = () => {
    const lines = [
      "Code Dweller - Runtime activity summary",
      `Activity: ${readable.title}`,
      `Time: ${readable.started ?? "not recorded"}`,
      `Result: ${readable.result}`,
      `Affected: ${readable.affected ?? "not recorded"}`,
      `Description: ${buildReadableActivityRow(detail.activity).description}`,
      ...(readable.narrative ? ["", "What happened:", readable.narrative] : []),
    ];
    return lines.join("\n");
  };
  const technicalText = () => [
    ...detail.whereItHappened,
    ...detail.technicalDetails,
    "",
    JSON.stringify(detail.rawEvents, null, 2),
  ].join("\n");
  const copy = async (kind: "summary" | "technical") => {
    try {
      await navigator.clipboard.writeText(kind === "summary" ? summaryText() : technicalText());
      setCopyState(kind);
      window.setTimeout(() => setCopyState("idle"), 1800);
    } catch {
      setCopyState("error");
    }
  };

  return (
    <div className="border-b border-[var(--glass-border)] px-4 py-3" data-runtime-readable-detail>
      <div className="flex flex-wrap items-center justify-between gap-2">
        {readable.narrative ? <span className="text-meta font-semibold text-[var(--text-primary)]">What happened</span> : null}
        <div className="flex gap-2 text-label text-[var(--text-secondary)]">
          <button type="button" onClick={() => void copy("summary")} className="inline-flex items-center gap-1 underline-offset-2 hover:underline">
            {copyState === "summary" ? <Check size={11} /> : <Copy size={11} />} {copyState === "summary" ? "Copied" : "Copy summary"}
          </button>
          <button type="button" onClick={() => void copy("technical")} className="inline-flex items-center gap-1 underline-offset-2 hover:underline">
            {copyState === "technical" ? <Check size={11} /> : <Copy size={11} />} {copyState === "technical" ? "Copied" : "Copy details"}
          </button>
        </div>
      </div>
      {readable.narrative ? <p className="mb-0 mt-1.5 max-w-[90ch] text-body leading-5 text-[var(--text-secondary)]">{readable.narrative}</p> : null}
      <p className="mb-0 mt-2 text-label text-[var(--text-muted)]">
        Result: {readable.result}
        {readable.affected ? ` · Affected: ${readable.affected}` : ""}
        {readable.started ? ` · ${readable.started}` : ""}
        {readable.duration ? ` · ${readable.duration}` : ""}
        {permission ? ` · Permission: ${permission}` : ""}
      </p>
      {readable.command ? <pre className="mt-2 overflow-auto whitespace-pre-wrap text-label text-[var(--text-secondary)]">{readable.command}</pre> : null}
      <div aria-live="polite" className="mt-1 text-label text-[var(--text-muted)]">
        {copyState === "error" ? "Copy failed. Clipboard access was unavailable." : ""}
      </div>
      <details className="mt-2.5 text-label text-[var(--text-muted)]">
        <summary className="cursor-pointer font-semibold">Technical details · {detail.rawEvents.length} source records</summary>
        <div className="mt-2 space-y-1">
          {detail.whereItHappened.map((line) => <div key={line}>{line}</div>)}
          {detail.timelineSummary.map((line) => <div key={line}>{line}</div>)}
          {detail.technicalDetails.map((line) => <div key={line}>{line}</div>)}
        </div>
        <pre className="mt-2 max-h-[260px] overflow-auto whitespace-pre-wrap text-label leading-4 text-[var(--text-secondary)]">
          {JSON.stringify(detail.rawEvents, null, 2)}
        </pre>
      </details>
    </div>
  );
}

function EventRow({
  event,
  active,
  detailState,
  detailError,
  detail,
  relatedEvents,
  onClick,
}: {
  event: LogEventRecord;
  active: boolean;
  detailState: DetailLoadState;
  detailError: string | null;
  detail: LogEventDetail | null;
  relatedEvents: LogEventRecord[];
  onClick: () => void;
}) {
  const row = buildReadableEventRow(event);
  const tone = toneClasses(row.severity);
  return (
    <article className={`border-b border-[var(--glass-border)] ${active ? "bg-[rgba(var(--mode-accent-rgb),0.065)]" : ""}`}>
      <button
        type="button"
        aria-expanded={active}
        onClick={onClick}
        className="grid w-full grid-cols-[54px_minmax(0,1fr)_18px] gap-2 px-3 py-3 text-left transition hover:bg-[rgba(231,229,224,0.04)] focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-[rgba(var(--mode-accent-rgb),0.42)] sm:grid-cols-[64px_minmax(0,1fr)_112px_18px] sm:gap-3 sm:px-3.5"
      >
        <div className="pt-0.5">
          <div className="mono text-label text-[var(--text-muted)]">{row.time}</div>
          <div className={`mt-2 h-2 w-2 rounded-full ${tone.dot}`} />
        </div>
        <div className="min-w-0">
          <div className="flex flex-wrap items-center gap-1.5">
            <span className="text-body font-semibold text-[var(--text-primary)]">{row.title}</span>
            <span className="rounded-full border border-[var(--glass-border)] px-1.5 py-0.5 text-micro font-semibold uppercase tracking-[0.06em] text-[var(--text-muted)]">{row.category}</span>
          </div>
          <div className="mt-1 line-clamp-2 text-meta leading-4 text-[var(--text-secondary)]">{row.explanation}</div>
          {row.targetLabel !== "-" ? <div className="mono mt-1 truncate text-label text-[var(--text-muted)]">{row.targetLabel}</div> : null}
        </div>
        <div className="col-start-2 row-start-2 pt-0.5 text-left sm:col-start-3 sm:row-start-1 sm:text-right">
          <span className={`inline-flex rounded-full border px-2 py-0.5 text-label font-semibold ${tone.badge}`}>{humanizeType(row.statusLabel)}</span>
          <div className="mono mt-2 truncate text-micro text-[var(--text-muted)]">{event.eventType}</div>
        </div>
        <div className="col-start-3 row-start-1 pt-1 text-[var(--text-muted)] sm:col-start-4">{active ? <ChevronDown size={14} /> : <ChevronRight size={14} />}</div>
      </button>
      {active ? (
        <InlineDetailState state={detailState} error={detailError}>
          {detail ? <EventDetailPanel detail={detail} relatedEvents={relatedEvents} /> : null}
        </InlineDetailState>
      ) : null}
    </article>
  );
}

function EventDetailPanel({ detail, relatedEvents }: { detail: LogEventDetail; relatedEvents: LogEventRecord[] }) {
  const model = buildDetailModel(detail, relatedEvents);
  return (
    <div className="px-3.5 pb-3.5">
      <div className="rounded-panel border border-[rgba(var(--mode-accent-rgb),0.2)] bg-[rgba(10,10,12,0.34)] p-3">
        <div className="flex flex-wrap items-center gap-2">
          <span className="text-meta font-semibold uppercase tracking-[0.08em] text-[var(--mode-accent)]">Indexed proof</span>
          <EvidencePill label="request" value={detail.correlationIds.requestId} />
          <EvidencePill label="run" value={detail.correlationIds.runId} />
          <EvidencePill label="tool" value={detail.correlationIds.toolCallId} />
        </div>
        <div className="mt-3 grid grid-cols-1 gap-2.5 lg:grid-cols-2">
          {model.sections.map((section) => <DetailSection key={section.title} title={section.title} body={section.body} />)}
        </div>
        <details className="mt-2.5 rounded-panel border border-[var(--glass-border)] bg-[rgba(16,16,18,0.24)] p-2.5">
          <summary className="cursor-pointer rounded-control text-meta font-semibold text-[var(--text-secondary)] outline-none focus-visible:ring-2 focus-visible:ring-[rgba(var(--mode-accent-rgb),0.42)]">{model.advanced.title}</summary>
          <pre className="mt-2.5 max-h-[280px] overflow-auto whitespace-pre-wrap rounded-panel bg-[rgba(8,8,10,0.5)] p-2.5 text-label leading-4 text-[var(--text-secondary)]">{model.advanced.rawJson}</pre>
        </details>
      </div>
    </div>
  );
}

function InlineDetailState({ state, error, children }: { state: DetailLoadState; error: string | null; children: React.ReactNode }) {
  if (state === "loading") {
    return <div className="px-3.5 pb-3.5 text-meta text-[var(--text-muted)]">Loading readable detail...</div>;
  }
  if (state === "error") {
    return <div className="px-3.5 pb-3.5 text-meta text-[var(--status-amber)]">{error ?? "Could not load detail."}</div>;
  }
  return <>{children}</>;
}

function DetailSection({
  title,
  body,
  mono = false,
  icon,
}: {
  title: string;
  body: string | string[];
  mono?: boolean;
  icon?: React.ReactNode;
}) {
  const lines = Array.isArray(body) ? body : [body];
  return (
    <div className="rounded-panel border border-[var(--glass-border)] bg-[rgba(16,16,18,0.24)] p-2.5">
      <div className="mb-1.5 flex items-center gap-1 mono text-label uppercase tracking-[0.08em] text-[var(--text-muted)]">{icon}{title}</div>
      <div className={`${mono ? "mono" : ""} text-meta leading-[17px] text-[var(--text-secondary)]`}>
        {lines.map((line, index) => <div key={`${title}-${index}-${line.slice(0, 24)}`}>{line}</div>)}
      </div>
    </div>
  );
}

function EvidencePill({ label, value }: { label: string; value?: string | null }) {
  if (!value) return null;
  const compact = value.length > 18 ? `${value.slice(0, 8)}...${value.slice(-6)}` : value;
  return <span title={value} className="mono rounded-full border border-[var(--glass-border)] px-1.5 py-0.5 text-micro text-[var(--text-muted)]">{label} {compact}</span>;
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
    <label className="flex min-w-0 flex-col gap-1">
      <span className="mono text-label uppercase tracking-[0.08em] text-[var(--text-muted)]">{label}</span>
      <Dropdown
        value={value}
        disabled={disabled}
        onChange={onChange}
        placeholder={placeholder}
        triggerClassName="h-9 rounded-panel px-2.5 text-meta font-normal"
        options={options}
      />
    </label>
  );
}

function SearchField({
  value,
  disabled,
  onChange,
  onSubmit,
}: {
  value: string;
  disabled: boolean;
  onChange: (value: string) => void;
  onSubmit: () => Promise<void>;
}) {
  return (
    <label className="flex min-w-0 flex-col gap-1">
      <span className="mono text-label uppercase tracking-[0.08em] text-[var(--text-muted)]">Search the timeline</span>
      <div className="relative">
        <Search size={13} className="pointer-events-none absolute left-2.5 top-1/2 -translate-y-1/2 text-[var(--text-muted)]" />
        <input
          aria-label="Search runtime logs"
          value={value}
          disabled={disabled}
          placeholder="Search a command, file, error, permission, or status..."
          onChange={(event) => onChange(event.currentTarget.value)}
          onKeyDown={(event) => {
            if (event.key === "Enter") void onSubmit();
          }}
          className="h-9 w-full rounded-panel border border-[var(--border)] bg-[rgba(16,16,18,0.62)] pl-8 pr-8 text-meta text-[var(--text-primary)] outline-none transition placeholder:text-[var(--text-muted)] focus:border-[rgba(var(--mode-accent-rgb),0.42)] disabled:opacity-45"
        />
        {value ? (
          <button
            type="button"
            aria-label="Clear log search"
            onClick={() => onChange("")}
            className="absolute right-1.5 top-1/2 flex h-6 w-6 -translate-y-1/2 items-center justify-center rounded-control text-[var(--text-muted)] hover:bg-[rgba(231,229,224,0.06)] hover:text-[var(--text-primary)]"
          >
            <X size={12} />
          </button>
        ) : null}
      </div>
    </label>
  );
}

function toneClasses(severity: "error" | "warning" | "info") {
  if (severity === "error") {
    return {
      dot: "bg-[var(--status-red)] shadow-[0_0_0_3px_rgba(205,79,76,0.1)]",
      badge: "border-[rgba(205,79,76,0.28)] bg-[rgba(205,79,76,0.08)] text-[var(--status-red)]",
    };
  }
  if (severity === "warning") {
    return {
      dot: "bg-[var(--status-amber)] shadow-[0_0_0_3px_rgba(224,130,48,0.1)]",
      badge: "border-[rgba(224,130,48,0.28)] bg-[rgba(224,130,48,0.08)] text-[var(--status-amber)]",
    };
  }
  return {
    dot: "bg-[var(--mode-accent)] shadow-[0_0_0_3px_rgba(var(--mode-accent-rgb),0.1)]",
    badge: "border-[rgba(var(--mode-accent-rgb),0.25)] bg-[rgba(var(--mode-accent-rgb),0.07)] text-[var(--mode-accent)]",
  };
}

function rawEventKey(event: LogEventRecord) {
  return [event.eventId, event.logRef.logFileRef, event.logRef.lineNumber, event.logRef.byteOffset].join(":");
}

function formatActivityTime(value?: string | null) {
  if (!value) return "--:--";
  const date = new Date(value);
  if (Number.isNaN(date.getTime())) return value;
  return date.toLocaleTimeString([], { hour: "numeric", minute: "2-digit", second: "2-digit" });
}

function formatDiagnosticTime(value?: string | null): string {
  if (!value) return "not recorded";
  const date = new Date(value);
  if (Number.isNaN(date.getTime())) return value;
  return date.toLocaleString([], { month: "short", day: "numeric", year: "numeric", hour: "numeric", minute: "2-digit" });
}

function formatDuration(value?: number | null) {
  if (value == null) return "";
  if (value < 1000) return `${value} ms`;
  if (value < 60_000) return `${(value / 1000).toFixed(value < 10_000 ? 1 : 0)} s`;
  return `${Math.floor(value / 60_000)}m ${Math.round((value % 60_000) / 1000)}s`;
}

/** Actions that change the workspace, as the backend names them. */
const CHANGE_ACTIONS = new Set([
  "edit_file",
  "apply_patch",
  "write_file",
  "write_file_chunked",
  // Executing a command is not proof a file was changed. Changes requiring a
  // terminal command stay discoverable in Actions until explicitly recorded.
]);

function changesSomething(action?: string | null): boolean {
  return CHANGE_ACTIONS.has(action?.trim().toLowerCase() ?? "");
}

/**
 * The turn header, in the readable vocabulary.
 *
 * `groupIntoTurns` names a turn from the recorded titles, which for a tool is
 * still the backend's `Tool executed: edit_file`. That string is the record's
 * identity, not its meaning, so the header is rebuilt from the same projection
 * the rows use, with the turn's outcome stated once and in words.
 */
export function readableTurnTitle(turn: RuntimeTurn): string {
  const recovered = turn.outcome !== "failed" && turn.outcome !== "needs_attention" &&
    turn.activities.some((activity) => (activity.recoveryOutcome ?? "").trim().toLowerCase() === "recovered");
  const outcome = presentReadableOutcome({
    status: turn.outcome === "failed" ? "failed" : null,
    recoveryOutcome: recovered ? "recovered" : null,
    taskOutcome: turn.outcome === "needs_attention" ? "failed" : turn.outcome === "unknown" ? null : turn.outcome,
  });
  const readings = turn.activities.map((activity) => ({ activity, row: buildReadableActivityRow(activity) }));
  // A failed request is named after its *error*, not its earlier preparation
  // event. Prefer a diagnosed failure over a generic finalization record.
  const error = readings.find(({ activity, row }) => activity.kind === "error" && row.outcome === "failed" && row.title !== "An error was recorded")
    ?? readings.find(({ activity, row }) => activity.kind === "error" && row.outcome === "failed");
  const finalAnswer = readings.find(({ activity }) => activity.kind === "finalAnswer");
  const known = readings.find(({ row }) => row.salient);
  const chosen = (turn.outcome === "failed" || turn.outcome === "needs_attention")
    ? error ?? readings.find(({ row }) => row.outcome === "failed" && row.salient) ?? known
    : finalAnswer ?? known;
  const action = chosen?.row.title ?? "Recorded activity";
  if (outcome.outcome === "failed" || outcome.outcome === "recovered" || outcome.outcome === "cancelled") {
    return `${action} · ${outcome.label}`;
  }
  return action;
}

/**
 * Turn an opaque attention id into something a reader can act on.
 *
 * `background-job:cmd-ba754ab4-...` identifies a record, not a problem. The
 * id is minted in the backend as `background-job:{job_id}`, while an activity
 * is minted as `{kindPrefix}|{eventId}` — so the two are compared on the part
 * they can share, and a match resolves to the activity's readable title. An
 * attention record also carries its own human `title` ("Background command
 * failed"), which `presentAttentionSummary` prefers before reaching here.
 */
function resolveAttentionFromActivities(id: string, activities: RuntimeActivityItem[]): string | null {
  // `tool|<eventId>` is the shape every activity id takes, so stripping the
  // prefix leaves the event id the attention record may reference.
  const wanted = id.includes("|") ? id.slice(id.indexOf("|") + 1) : id;
  const matches = (value?: string | null) => typeof value === "string" && (value === wanted || value.endsWith(wanted));
  const match = activities.find(
    (activity) =>
      matches(activity.id) ||
      activity.technicalEvidence.some((ref) => matches(ref.eventId)) ||
      activity.rawEventRefs.some((ref) => matches(ref.eventId)),
  );
  if (!match) return null;
  return buildReadableActivityRow(match).title;
}
