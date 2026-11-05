import { create } from "zustand";
import {
  logsGetEventDetail,
  logsGetActivityDetail,
  logsListFacets,
  logsListFiles,
  logsListSessionActivity,
  logsQueryEvents,
  logsQueryRelated,
  logsRebuildIndex,
  type LogEventDetail,
  type LogEventRecord,
  type RuntimeActivityDetail,
  type RuntimeActivityItem,
  type EvidenceCoverage,
  type LogsActivityFacets,
  type SessionTaskSummary,
  type LogsFacetResult,
  type LogIndexWarning,
  type LogsFileList,
  type LogsQuery,
  type LogsRebuildReport,
} from "../ipc/logs";
import { listSessions, type SessionMetadata } from "../ipc/sessions";
import {
  emptyRuntimeLogsFilters,
  filtersRequireRawEvents,
  queryFromFilters,
  type RuntimeLogsFilters,
} from "../lib/runtimeLogsNavigator";
import { describeError } from "../lib/describeError";

export type ResultsLoadState = "idle" | "loading" | "loaded" | "empty" | "error";
export type DetailLoadState = "none" | "loading" | "loaded" | "error";

function errorText(error: unknown) {
  return describeError(error);
}

export type LogsFilters = RuntimeLogsFilters;
export { emptyRuntimeLogsFilters as emptyLogsFilters, queryFromFilters };

interface LogsStore {
  files: LogsFileList | null;
  sessions: SessionMetadata[];
  activities: RuntimeActivityItem[];
  events: LogEventRecord[];
  facets: LogsFacetResult | null;
  warnings: LogIndexWarning[];
  selectedActivityId: string | null;
  selectedEventId: string | null;
  activityDetail: RuntimeActivityDetail | null;
  detail: LogEventDetail | null;
  relatedEvents: LogEventRecord[];
  filters: LogsFilters;
  activityCount: number;
  activityHasMore: boolean;
  activityNextCursor: string | null;
  activityCoverage: EvidenceCoverage | null;
  activitySummary: SessionTaskSummary | null;
  activityFacets: LogsActivityFacets | null;
  lastRefreshedAt: string | null;
  loadingOlder: boolean;
  loading: boolean;
  resultsLoadState: ResultsLoadState;
  detailLoadState: DetailLoadState;
  loadingMeta: boolean;
  rebuilding: boolean;
  error: string | null;
  detailError: string | null;
  lastRebuild: LogsRebuildReport | null;
  hasQueried: boolean;
  setFilters: (patch: Partial<LogsFilters>) => void;
  loadInitial: () => Promise<void>;
  loadFiles: () => Promise<void>;
  loadSessions: () => Promise<void>;
  loadFacets: () => Promise<void>;
  query: () => Promise<void>;
  loadOlder: () => Promise<void>;
  rebuild: () => Promise<void>;
  selectActivity: (activityId: string | null) => Promise<void>;
  selectEvent: (eventId: string | null) => Promise<void>;
}

export const useLogsStore = create<LogsStore>((set, get) => {
  let queryRequestId = 0;
  let facetsRequestId = 0;
  let detailRequestId = 0;

  return {
  files: null,
  sessions: [],
  activities: [],
  events: [],
  facets: null,
  warnings: [],
  selectedActivityId: null,
  selectedEventId: null,
  activityDetail: null,
  detail: null,
  relatedEvents: [],
  filters: emptyRuntimeLogsFilters,
  activityCount: 0,
  activityHasMore: false,
  activityNextCursor: null,
  activityCoverage: null,
  activitySummary: null,
  activityFacets: null,
  lastRefreshedAt: null,
  loadingOlder: false,
  loading: false,
  resultsLoadState: "idle",
  detailLoadState: "none",
  loadingMeta: false,
  rebuilding: false,
  error: null,
  detailError: null,
  lastRebuild: null,
  hasQueried: false,
  setFilters: (patch) => {
    const current = get().filters;
    const next = { ...current, ...patch };
    const changed = Object.keys(patch).some((key) => {
      const filterKey = key as keyof LogsFilters;
      return current[filterKey] !== next[filterKey];
    });
    if (!changed) return;

    queryRequestId += 1;
    detailRequestId += 1;
    const sessionChanged = current.sessionId !== next.sessionId;
    const facetsChanged = current.sessionId !== next.sessionId || current.logFile !== next.logFile;
    if (facetsChanged) facetsRequestId += 1;

    set((state) => ({
      filters: next,
      facets: facetsChanged ? null : state.facets,
      activities: [],
      events: [],
      warnings: [],
      activityCount: 0,
      activityHasMore: false,
      activityNextCursor: null,
      activityCoverage: sessionChanged ? null : state.activityCoverage,
      activitySummary: sessionChanged ? null : state.activitySummary,
      activityFacets: sessionChanged ? null : state.activityFacets,
      lastRefreshedAt: sessionChanged ? null : state.lastRefreshedAt,
      loadingOlder: false,
      loading: false,
      resultsLoadState: next.sessionId ? "loading" : "idle",
      hasQueried: false,
      selectedActivityId: null,
      selectedEventId: null,
      activityDetail: null,
      detail: null,
      relatedEvents: [],
      detailLoadState: "none",
      detailError: null,
      error: null,
    }));
  },
  loadInitial: async () => {
    set({ loadingMeta: true, error: null });
    const [filesResult, sessionsResult] = await Promise.allSettled([logsListFiles(), listSessions()]);
    const files = filesResult.status === "fulfilled" ? filesResult.value : null;
    const sessions = sessionsResult.status === "fulfilled" ? sessionsResult.value : [];
    const failures = [filesResult, sessionsResult]
      .filter((result): result is PromiseRejectedResult => result.status === "rejected")
      .map((result) => errorText(result.reason));
    set({
      files,
      sessions,
      loadingMeta: false,
      error: failures.length ? failures.join(" · ") : null,
    });
  },
  loadFiles: async () => {
    try {
      const files = await logsListFiles();
      set({ files, error: null });
    } catch (error) {
      set({ error: errorText(error) });
    }
  },
  loadSessions: async () => {
    try {
      const sessions = await listSessions();
      set({ sessions, error: null });
    } catch (error) {
      set({ error: errorText(error) });
    }
  },
  loadFacets: async () => {
    const { sessionId, logFile } = get().filters;
    const requestId = ++facetsRequestId;
    if (!sessionId) {
      set({ facets: null });
      return;
    }
    try {
      const facets = await logsListFacets({
        sessionId,
        logFile: logFile || null,
      });
      if (requestId !== facetsRequestId) return;
      const current = get().filters;
      if (current.sessionId !== sessionId || current.logFile !== logFile) return;
      set({ facets, warnings: facets.warnings, error: null });
    } catch (error) {
      if (requestId !== facetsRequestId) return;
      set({ error: errorText(error) });
    }
  },
  query: async () => {
    const filters = get().filters;
    const query = queryFromFilters(filters);
    const requestId = ++queryRequestId;
    const showRawEvents = filtersRequireRawEvents(filters);
    detailRequestId += 1;
    if (!query) {
      set({
        activities: [],
        events: [],
        warnings: [],
        selectedActivityId: null,
        selectedEventId: null,
        activityDetail: null,
        detail: null,
        relatedEvents: [],
        hasQueried: false,
        resultsLoadState: "idle",
        detailLoadState: "none",
        detailError: null,
        activityCount: 0,
        activityHasMore: false,
        activityNextCursor: null,
        activityCoverage: null,
        activitySummary: null,
        activityFacets: null,
        lastRefreshedAt: null,
        loadingOlder: false,
        loading: false,
        error: null,
      });
      return;
    }
    set({
      loading: true,
      loadingOlder: false,
      resultsLoadState: "loading",
      selectedActivityId: null,
      selectedEventId: null,
      activityDetail: null,
      detail: null,
      relatedEvents: [],
      detailLoadState: "none",
      detailError: null,
      error: null,
    });
    try {
      if (showRawEvents) {
        const result = await logsQueryEvents(query as LogsQuery);
        if (requestId !== queryRequestId) return;
        set({
          activities: [],
          events: result.events,
          warnings: result.warnings,
          activityCount: result.events.length,
          activityHasMore: false,
          activityNextCursor: null,
          activityCoverage: get().activityCoverage,
          activitySummary: get().activitySummary,
          activityFacets: get().activityFacets,
          lastRefreshedAt: new Date().toISOString(),
          loading: false,
          resultsLoadState: result.events.length ? "loaded" : "empty",
          selectedActivityId: null,
          selectedEventId: null,
          activityDetail: null,
          detail: null,
          relatedEvents: [],
          hasQueried: true,
        });
        return;
      }
      const result = await logsListSessionActivity({
        sessionId: query.sessionId,
        category: query.category || "overview",
        text: query.text,
        logFile: query.logFile,
        limit: query.limit,
        status: query.status,
      });
      if (requestId !== queryRequestId) return;
      set({
        activities: result.items,
        events: [],
        warnings: result.warnings,
        activityCount: result.count,
        activityHasMore: result.hasMore,
        activityNextCursor: result.nextCursor ?? null,
        activityCoverage: result.coverage,
        activitySummary: result.summary ?? null,
        activityFacets: result.facets,
        lastRefreshedAt: new Date().toISOString(),
        loading: false,
        resultsLoadState: result.items.length ? "loaded" : "empty",
        selectedActivityId: null,
        selectedEventId: null,
        activityDetail: null,
        detail: null,
        relatedEvents: [],
        hasQueried: true,
      });
    } catch (error) {
      if (requestId !== queryRequestId) return;
      set({ loading: false, resultsLoadState: "error", error: errorText(error) });
    }
  },
  loadOlder: async () => {
    const state = get();
    if (state.loadingOlder || !state.activityHasMore || !state.activityNextCursor || filtersRequireRawEvents(state.filters)) return;
    const query = queryFromFilters(state.filters);
    if (!query) return;
    const requestId = queryRequestId;
    const cursor = state.activityNextCursor;
    set({ loadingOlder: true, error: null });
    try {
      const result = await logsListSessionActivity({
        sessionId: query.sessionId,
        category: query.category || "overview",
        text: query.text,
        limit: query.limit,
        cursor,
        status: query.status,
      });
      if (requestId !== queryRequestId || get().activityNextCursor !== cursor) return;
      set((current) => {
        const seen = new Set(current.activities.map((activity) => activity.id));
        const appended = result.items.filter((activity) => !seen.has(activity.id));
        return {
          activities: [...current.activities, ...appended],
          warnings: result.warnings,
          activityCount: result.count,
          activityHasMore: result.hasMore,
          activityNextCursor: result.nextCursor ?? null,
          activityCoverage: result.coverage,
          activitySummary: result.summary ?? current.activitySummary,
          activityFacets: result.facets,
          lastRefreshedAt: new Date().toISOString(),
          loadingOlder: false,
          resultsLoadState: current.activities.length + appended.length > 0 ? "loaded" : "empty",
        };
      });
    } catch (error) {
      if (requestId !== queryRequestId) return;
      set({ loadingOlder: false, error: errorText(error) });
    }
  },
  rebuild: async () => {
    set({ rebuilding: true, error: null });
    try {
      const report = await logsRebuildIndex();
      const files = await logsListFiles();
      set({ rebuilding: false, lastRebuild: report, warnings: report.warnings, files });
      // Refresh whatever the user is looking at with the rebuilt index.
      if (queryFromFilters(get().filters)) {
        await get().query();
      }
    } catch (error) {
      set({ rebuilding: false, error: errorText(error) });
    }
  },
  selectEvent: async (eventId) => {
    const requestId = ++detailRequestId;
    set({
      selectedEventId: eventId,
      selectedActivityId: null,
      activityDetail: null,
      detail: null,
      relatedEvents: [],
      detailLoadState: eventId ? "loading" : "none",
      detailError: null,
    });
    if (!eventId) {
      return;
    }
    try {
      const [detail, related] = await Promise.all([
        logsGetEventDetail(eventId),
        logsQueryRelated(eventId),
      ]);
      if (requestId !== detailRequestId || get().selectedEventId !== eventId) return;
      set({ detail, relatedEvents: related.events, detailLoadState: detail ? "loaded" : "error", error: null, detailError: detail ? null : "Event detail was not found." });
    } catch (error) {
      if (requestId !== detailRequestId || get().selectedEventId !== eventId) return;
      set({ detailLoadState: "error", detailError: errorText(error) });
    }
  },
  selectActivity: async (activityId) => {
    const requestId = ++detailRequestId;
    set({
      selectedActivityId: activityId,
      selectedEventId: null,
      activityDetail: null,
      detail: null,
      relatedEvents: [],
      detailLoadState: activityId ? "loading" : "none",
      detailError: null,
    });
    if (!activityId) return;
    try {
      const activityDetail = await logsGetActivityDetail(activityId);
      if (requestId !== detailRequestId || get().selectedActivityId !== activityId) return;
      set({
        activityDetail,
        detailLoadState: activityDetail ? "loaded" : "error",
        detailError: activityDetail ? null : "Activity detail was not found.",
      });
    } catch (error) {
      if (requestId !== detailRequestId || get().selectedActivityId !== activityId) return;
      set({ detailLoadState: "error", detailError: errorText(error) });
    }
  },
  };
});
