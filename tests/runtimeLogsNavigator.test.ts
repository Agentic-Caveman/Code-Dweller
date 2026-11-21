import { describe, expect, test } from "bun:test";
import type { LogEventDetail, LogEventRecord } from "../src/ipc/logs";
import {
  buildDetailModel,
  buildFacetOptions,
  buildReadableActivityDetail,
  buildReadableActivityRow,
  buildReadableEventRow,
  buildSessionOption,
  categoryForEvent,
  queryFromFilters,
  filtersRequireRawEvents,
} from "../src/lib/runtimeLogsNavigator";

function event(overrides: Partial<LogEventRecord> = {}): LogEventRecord {
  return {
    eventId: "event-1",
    eventType: "toolExecuted",
    timestamp: "2026-06-26T20:15:00Z",
    requestId: "request-a",
    runId: "run-a",
    sequence: 1,
    source: "runtime",
    visibility: "timeline",
    toolCallId: "tool-a",
    candidateId: null,
    permissionDecisionId: null,
    provenanceId: null,
    status: "failed",
    cause: null,
    summary: "toolExecuted: read_file failed repeatedly on src/App.tsx",
    rawPreview: "{\"tool\":\"read_file\"}",
    logRef: { logFileRef: "execution-2026-06-26.log", lineNumber: 12, byteOffset: 44 },
    hasDetail: true,
    redactionState: "safe",
    correlationIds: { requestId: "request-a", runId: "run-a", toolCallId: "tool-a" },
    warnings: [],
    ...overrides,
  };
}

describe("Runtime Logs navigator model", () => {
  test("queryFromFilters waits for a selected session or category and defaults to a small result limit", () => {
    expect(queryFromFilters({ sessionId: "", category: "", eventType: "", status: "", cause: "", text: "", logFile: "" })).toBeNull();

    expect(queryFromFilters({ sessionId: "session-a", category: "errors", eventType: "", status: "", cause: "", text: "", logFile: "" })).toEqual({
      sessionId: "session-a",
      category: "errors",
      eventType: null,
      status: null,
      cause: null,
      text: null,
      logFile: null,
      limit: 50,
    });
  });

  test("facet options are generated from indexed values for the selected result set", () => {
    const facets = buildFacetOptions([
      event({ eventType: "toolExecuted", status: "failed" }),
      event({ eventId: "event-2", eventType: "permissionRequested", status: "pending", cause: "approval" }),
      event({ eventId: "event-3", eventType: "toolExecuted", status: "failed" }),
    ]);

    expect(facets.eventTypes).toEqual(["permissionRequested", "toolExecuted"]);
    expect(facets.statuses).toEqual(["failed", "pending"]);
    expect(facets.causes).toEqual(["approval"]);
    expect(facets.categories).toContain("Issues");
    expect(facets.categories).toContain("Approvals");
  });

  test("session option labels prefer title and date with fallback identifier", () => {
    expect(
      buildSessionOption({
        sessionId: "session-a",
        title: "Adversarial Audit",
        updatedAt: "2026-06-26T20:02:00Z",
        createdAt: "2026-06-26T19:30:00Z",
      }).label,
    ).toContain("Adversarial Audit");

    expect(
      buildSessionOption({
        sessionId: "session-without-title",
        title: "",
        updatedAt: "",
        createdAt: "",
      }).label,
    ).toContain("session-without-title");
  });

  test("readable rows do not repeat the raw event type as the leading summary term", () => {
    const row = buildReadableEventRow(event());

    expect(row.title).toBe("read_file failed repeatedly on src/App.tsx");
    expect(row.title.startsWith("toolExecuted")).toBe(false);
    expect(row.category).toBe("Issues");
    expect(row.severity).toBe("error");
  });

  test("diagnostic prose and negated error names do not fabricate failures", () => {
    for (const value of ["0 errors", "no_error", "errorless", "fulfilled", "unblocked"]) {
      const row = buildReadableEventRow(event({
        eventType: "modelRequestPrepared", status: value, cause: null, summary: `Prepared: ${value}`,
      }));
      expect(row.severity).toBe("info");
      expect(row.category).not.toBe("Issues");
    }
    expect(buildReadableEventRow(event({ eventType: "modelUnloadFailed", status: "recorded" })).severity).toBe("error");
  });

  test("detail model puts human-readable fields before advanced raw JSON", () => {
    const detail: LogEventDetail = {
      event: event(),
      safeEventFields: { payload: { target: "src/App.tsx" }, eventType: "toolExecuted" },
      payloadPreview: "{\"payload\":{\"target\":\"src/App.tsx\"}}",
      provenance: { sourceComponent: "tool-runner" },
      correlationIds: { requestId: "request-a", runId: "run-a", toolCallId: "tool-a" },
      sourceLogRef: { logFileRef: "execution-2026-06-26.log", lineNumber: 12, byteOffset: 44 },
      redactionState: "safe",
      warnings: [],
    };

    const model = buildDetailModel(detail, [event({ eventId: "related-1" })]);

    expect(model.sections.map((section) => section.title).slice(0, 4)).toEqual([
      "What happened",
      "Where it happened",
      "Related timeline",
      "Technical details",
    ]);
    expect(model.advanced.title).toBe("Advanced raw JSON");
    expect(model.advanced.collapsed).toBe(true);
    expect(model.advanced.rawJson).toContain("toolExecuted");
  });

  test("category mapping exposes user-facing buckets separate from raw event types", () => {
    expect(categoryForEvent(event({ status: "failed" }))).toBe("Issues");
    expect(categoryForEvent(event({ eventType: "permissionRequested", status: "pending" }))).toBe("Approvals");
    expect(categoryForEvent(event({ eventType: "planSurfaceUpdated", status: "ok", summary: "planSurfaceUpdated: phase advanced" }))).toBe("Activity");
  });

  test("Flint command activity is presented in plain language", () => {
    // A legacy record: the action exists only inside the recorded title, and the
    // command lives in primaryValue rather than target.
    const row = buildReadableActivityRow({
      id: "tool|event-1",
      kind: "toolExecution",
      category: "Tools",
      runtime: "flint",
      title: "Tool executed: run_command",
      summary: "run_command touched bun test · Permission: not needed · Status: success · Result: exited 0",
      status: "success",
      severity: "info",
      primaryLabel: "Command",
      primaryValue: "bun test tests/runtimeLogsNavigator.test.ts",
      rawEventRefs: [{ eventId: "event-1" }],
    });

    // The action is described; the raw command is not the headline.
    expect(row.title).toBe("Ran the test suite");
    expect(row.title).not.toContain("bun test");
    expect(row.categoryLabel).toBe("Actions");
    expect(row.runtimeLabel).toBe("Flint");
    // The exact command stays reachable, just not as the explanation.
    expect(buildReadableActivityDetail({
      id: "tool|event-1",
      kind: "toolExecution",
      category: "Tools",
      runtime: "flint",
      title: "Tool executed: run_command",
      summary: "",
      status: "success",
      primaryLabel: "Command",
      primaryValue: "bun test tests/runtimeLogsNavigator.test.ts",
      rawEventRefs: [{ eventId: "event-1" }],
    }).command).toBe("bun test tests/runtimeLogsNavigator.test.ts");
    expect(row.description.startsWith("run_command")).toBe(false);
  });

  test("exact event filters switch the navigator to raw proof records", () => {
    expect(filtersRequireRawEvents({ sessionId: "session-a", category: "tools", eventType: "toolExecuted", status: "", cause: "", text: "", logFile: "" })).toBe(true);
    expect(filtersRequireRawEvents({ sessionId: "session-a", category: "tools", eventType: "", status: "", cause: "", text: "", logFile: "" })).toBe(false);
  });
});
