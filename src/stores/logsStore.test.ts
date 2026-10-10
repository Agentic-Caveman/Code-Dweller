import { beforeEach, describe, expect, test, vi } from "vitest";
import type {
  LogEventDetail,
  LogEventRecord,
  LogsActivityResponse,
  LogsFacetResult,
  LogsQueryResult,
  RuntimeActivityDetail,
  RuntimeActivityItem,
} from "../ipc/logs";

const mocks = vi.hoisted(() => ({
  getActivityDetail: vi.fn(),
  getEventDetail: vi.fn(),
  listFacets: vi.fn(),
  listFiles: vi.fn(),
  listSessionActivity: vi.fn(),
  queryEvents: vi.fn(),
  queryRelated: vi.fn(),
  rebuildIndex: vi.fn(),
  listSessions: vi.fn(),
}));

vi.mock("../ipc/logs", () => ({
  logsGetActivityDetail: mocks.getActivityDetail,
  logsGetEventDetail: mocks.getEventDetail,
  logsListFacets: mocks.listFacets,
  logsListFiles: mocks.listFiles,
  logsListSessionActivity: mocks.listSessionActivity,
  logsQueryEvents: mocks.queryEvents,
  logsQueryRelated: mocks.queryRelated,
  logsRebuildIndex: mocks.rebuildIndex,
}));

vi.mock("../ipc/sessions", () => ({
  listSessions: mocks.listSessions,
}));

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (reason?: unknown) => void;
  const promise = new Promise<T>((done, fail) => {
    resolve = done;
    reject = fail;
  });
  return { promise, resolve, reject };
}

function activity(id: string, sessionId: string): RuntimeActivityItem {
  return {
    id,
    kind: "toolExecution",
    category: "tools",
    sessionId,
    title: `Tool executed: ${id}`,
    summary: id,
    relatedAttempts: [],
    navigationTargets: [],
    technicalEvidence: [],
    rawEventRefs: [],
  };
}

function activityResponse(
  item: RuntimeActivityItem,
  overrides: Partial<LogsActivityResponse> = {},
): LogsActivityResponse {
  return {
    items: [item],
    count: 1,
    limit: 50,
    hasMore: false,
    nextCursor: null,
    facets: { categories: [], statuses: [], kinds: [] },
    warnings: [],
    indexPath: "index.sqlite",
    coverage: { complete: true, eventCount: 1, truncated: false, missingSources: [] },
    summary: null,
    ...overrides,
  };
}

function facets(label: string): LogsFacetResult {
  return {
    categories: [label],
    eventTypes: [],
    statuses: [],
    causes: [],
    logFiles: [],
    warnings: [],
    indexPath: "index.sqlite",
  };
}

function event(id: string, sessionId: string): LogEventRecord {
  return {
    eventId: id,
    eventType: "toolExecuted",
    sessionId,
    summary: id,
    rawPreview: id,
    logRef: { logFileRef: "execution.log", lineNumber: 1, byteOffset: 0 },
    hasDetail: true,
    redactionState: "redacted",
    correlationIds: {},
    warnings: [],
  };
}

function eventDetail(record: LogEventRecord): LogEventDetail {
  return {
    event: record,
    safeEventFields: {},
    payloadPreview: "",
    provenance: {},
    correlationIds: {},
    sourceLogRef: record.logRef,
    redactionState: "redacted",
    warnings: [],
  };
}

function related(record: LogEventRecord): LogsQueryResult {
  return { events: [record], warnings: [], stale: false, indexPath: "index.sqlite" };
}

function activityDetail(item: RuntimeActivityItem): RuntimeActivityDetail {
  return {
    activity: item,
    whatHappened: item.summary,
    whereItHappened: [],
    timelineSummary: [],
    technicalDetails: [],
    rawEvents: [],
  };
}

beforeEach(() => {
  vi.resetModules();
  vi.clearAllMocks();
});

describe("Runtime Logs stale-response protection", () => {
  test("quick session switching cannot put old activity rows under the new session", async () => {
    const sessionA = deferred<LogsActivityResponse>();
    const sessionB = deferred<LogsActivityResponse>();
    mocks.listSessionActivity.mockImplementation((query: { sessionId?: string | null }) =>
      query.sessionId === "session-a" ? sessionA.promise : sessionB.promise,
    );
    const { useLogsStore } = await import("./logsStore");

    useLogsStore.getState().setFilters({ sessionId: "session-a", category: "overview" });
    const first = useLogsStore.getState().query();
    useLogsStore.getState().setFilters({ sessionId: "session-b" });
    expect(useLogsStore.getState().activities).toEqual([]);
    const second = useLogsStore.getState().query();

    const newItem = activity("new-row", "session-b");
    sessionB.resolve(activityResponse(newItem));
    await second;
    expect(useLogsStore.getState().activities).toEqual([newItem]);

    sessionA.resolve(activityResponse(activity("old-row", "session-a")));
    await first;
    expect(useLogsStore.getState().filters.sessionId).toBe("session-b");
    expect(useLogsStore.getState().activities).toEqual([newItem]);
  });

  test("quick session switching cannot restore old facets", async () => {
    const sessionA = deferred<LogsFacetResult>();
    const sessionB = deferred<LogsFacetResult>();
    mocks.listFacets.mockImplementation((query: { sessionId?: string | null }) =>
      query.sessionId === "session-a" ? sessionA.promise : sessionB.promise,
    );
    const { useLogsStore } = await import("./logsStore");

    useLogsStore.getState().setFilters({ sessionId: "session-a" });
    const first = useLogsStore.getState().loadFacets();
    useLogsStore.getState().setFilters({ sessionId: "session-b" });
    expect(useLogsStore.getState().facets).toBeNull();
    const second = useLogsStore.getState().loadFacets();

    sessionB.resolve(facets("session-b"));
    await second;
    expect(useLogsStore.getState().facets?.categories).toEqual(["session-b"]);

    sessionA.resolve(facets("session-a"));
    await first;
    expect(useLogsStore.getState().facets?.categories).toEqual(["session-b"]);
  });

  test("a pending old event detail cannot reappear after the session changes", async () => {
    const oldDetail = deferred<LogEventDetail | null>();
    const oldRelated = deferred<LogsQueryResult>();
    mocks.getEventDetail.mockReturnValue(oldDetail.promise);
    mocks.queryRelated.mockReturnValue(oldRelated.promise);
    const { useLogsStore } = await import("./logsStore");

    useLogsStore.getState().setFilters({ sessionId: "session-a" });
    const pending = useLogsStore.getState().selectEvent("event-a");
    useLogsStore.getState().setFilters({ sessionId: "session-b" });
    expect(useLogsStore.getState().selectedEventId).toBeNull();
    expect(useLogsStore.getState().detail).toBeNull();

    const oldEvent = event("event-a", "session-a");
    oldDetail.resolve(eventDetail(oldEvent));
    oldRelated.resolve(related(oldEvent));
    await pending;
    expect(useLogsStore.getState().filters.sessionId).toBe("session-b");
    expect(useLogsStore.getState().detail).toBeNull();
    expect(useLogsStore.getState().relatedEvents).toEqual([]);
  });

  test("a pending old activity detail cannot reappear after the session changes", async () => {
    const oldDetail = deferred<RuntimeActivityDetail | null>();
    mocks.getActivityDetail.mockReturnValue(oldDetail.promise);
    const { useLogsStore } = await import("./logsStore");

    useLogsStore.getState().setFilters({ sessionId: "session-a" });
    const pending = useLogsStore.getState().selectActivity("activity-a");
    useLogsStore.getState().setFilters({ sessionId: "session-b" });
    expect(useLogsStore.getState().selectedActivityId).toBeNull();
    expect(useLogsStore.getState().activityDetail).toBeNull();

    const oldActivity = activity("activity-a", "session-a");
    oldDetail.resolve(activityDetail(oldActivity));
    await pending;
    expect(useLogsStore.getState().filters.sessionId).toBe("session-b");
    expect(useLogsStore.getState().activityDetail).toBeNull();
  });
});

describe("Runtime Logs activity paging and session truth", () => {
  test("readable status reaches activity queries and response truth is retained", async () => {
    const item = activity("row-a", "session-a");
    mocks.listSessionActivity.mockResolvedValue(activityResponse(item, {
      nextCursor: "cursor-a",
      hasMore: true,
      count: 3,
      facets: { categories: ["Tools"], statuses: ["success"], kinds: ["toolExecution"] },
      coverage: {
        complete: false,
        from: "2026-10-01T00:00:00Z",
        through: "2026-10-01T01:00:00Z",
        eventCount: 12,
        truncated: false,
        missingSources: ["session-correlation"],
      },
      summary: {
        state: "needs_attention",
        reason: "validation_failed",
        taskResult: "incomplete",
        unresolvedIncidents: ["validation_failed"],
        recoveredIncidents: [],
        attentionState: "needs_attention",
        currentAttention: [],
        coverage: { complete: false, eventCount: 12, truncated: false, missingSources: ["session-correlation"] },
      },
    }));
    const { useLogsStore } = await import("./logsStore");
    useLogsStore.getState().setFilters({ sessionId: "session-a", category: "overview", status: "unresolved" });

    await useLogsStore.getState().query();

    expect(mocks.listSessionActivity).toHaveBeenCalledWith(expect.objectContaining({ status: "unresolved" }));
    expect(useLogsStore.getState().activityNextCursor).toBe("cursor-a");
    expect(useLogsStore.getState().activityCoverage?.complete).toBe(false);
    expect(useLogsStore.getState().activitySummary?.state).toBe("needs_attention");
    expect(useLogsStore.getState().activityFacets?.statuses).toEqual(["success"]);
    expect(useLogsStore.getState().lastRefreshedAt).toBeTruthy();
  });

  test("Load older appends unique rows and advances the cursor", async () => {
    const first = activity("row-a", "session-a");
    const older = activity("row-b", "session-a");
    mocks.listSessionActivity
      .mockResolvedValueOnce(activityResponse(first, { count: 2, hasMore: true, nextCursor: "cursor-a" }))
      .mockResolvedValueOnce(activityResponse(older, { count: 2, hasMore: false, nextCursor: null }));
    const { useLogsStore } = await import("./logsStore");
    useLogsStore.getState().setFilters({ sessionId: "session-a", category: "overview" });
    await useLogsStore.getState().query();

    await useLogsStore.getState().loadOlder();

    expect(mocks.listSessionActivity).toHaveBeenLastCalledWith(expect.objectContaining({ cursor: "cursor-a" }));
    expect(useLogsStore.getState().activities.map((entry) => entry.id)).toEqual(["row-a", "row-b"]);
    expect(useLogsStore.getState().activityHasMore).toBe(false);
    expect(useLogsStore.getState().activityNextCursor).toBeNull();
  });
});
