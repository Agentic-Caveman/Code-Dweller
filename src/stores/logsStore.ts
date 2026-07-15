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

export type ResultsLoadState = "idle" | "loading" | "loaded" | "empty" | "error";
export type DetailLoadState = "none" | "loading" | "loaded" | "error";

function errorText(error: unknown) {
  if (error instanceof Error) return error.message;
  return String(error);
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
  rebuild: () => Promise<void>;
  selectActivity: (activityId: string | null) => Promise<void>;
  selectEvent: (eventId: string | null) => Promise<void>;
}

export const useLogsStore = create<LogsStore>((set, get) => ({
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
  loading: false,
  resultsLoadState: "idle",
  detailLoadState: "none",
  loadingMeta: false,
  rebuilding: false,
  error: null,
  detailError: null,
  lastRebuild: null,
  hasQueried: false,
  setFilters: (patch) =>
    set((state) => ({
      filters: { ...state.filters, ...patch },
      facets: patch.sessionId !== undefined ? null : state.facets,
      selectedActivityId: null,
      selectedEventId: null,
      activityDetail: null,
      detail: null,
      relatedEvents: [],
      detailLoadState: "none",
    })),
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
    if (!sessionId) {
      set({ facets: null });
      return;
    }
    try {
      const facets = await logsListFacets({
        sessionId,
        logFile: logFile || null,
      });
      set({ facets, warnings: facets.warnings, error: null });
    } catch (error) {
      set({ error: errorText(error) });
    }
  },
  query: async () => {
    const query = queryFromFilters(get().filters);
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
        error: null,
      });
      return;
    }
    set({ loading: true, resultsLoadState: "loading", error: null });
    try {
      if (filtersRequireRawEvents(get().filters)) {
        const result = await logsQueryEvents(query as LogsQuery);
        set({
          activities: [],
          events: result.events,
          warnings: result.warnings,
          activityCount: result.events.length,
          activityHasMore: false,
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
      });
      set({
        activities: result.items,
        events: [],
        warnings: result.warnings,
        activityCount: result.count,
        activityHasMore: result.hasMore,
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
      set({ loading: false, resultsLoadState: "error", error: errorText(error) });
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
    set({ selectedEventId: eventId, selectedActivityId: null, detailLoadState: eventId ? "loading" : "none" });
    if (!eventId) {
      set({ detail: null, relatedEvents: [], detailLoadState: "none" });
      return;
    }
    try {
      const [detail, related] = await Promise.all([
        logsGetEventDetail(eventId),
        logsQueryRelated(eventId),
      ]);
      set({ detail, relatedEvents: related.events, detailLoadState: detail ? "loaded" : "error", error: null, detailError: detail ? null : "Event detail was not found." });
    } catch (error) {
      set({ detailLoadState: "error", detailError: errorText(error) });
    }
  },
  selectActivity: async (activityId) => {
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
      set({
        activityDetail,
        detailLoadState: activityDetail ? "loaded" : "error",
        detailError: activityDetail ? null : "Activity detail was not found.",
      });
    } catch (error) {
      set({ detailLoadState: "error", detailError: errorText(error) });
    }
  },
}));
