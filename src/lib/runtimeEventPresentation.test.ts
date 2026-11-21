import { describe, expect, test } from "bun:test";
import type { RuntimeActivityItem } from "../ipc/logs";
import { buildReadableActivityDetail, buildReadableActivityRow } from "./runtimeLogsNavigator";
import { presentReadableResult } from "./toolTimelinePresentation";
import { groupIntoTurns } from "./runtimeLogTurns";
import { readableTurnTitle } from "../components/LogsWorkspace";

function record(kind: RuntimeActivityItem["kind"], action: string, extra: Partial<RuntimeActivityItem> = {}): RuntimeActivityItem {
  return {
    id: `${kind}|${action}`, kind, action, category: "Overview", title: `Activity: ${action}`,
    summary: action, status: null, severity: "info", eventSeverity: "info",
    primaryValue: action, primaryLabel: "Event type",
    relatedAttempts: [], navigationTargets: [], technicalEvidence: [], rawEventRefs: [],
    ...extra,
  };
}

describe("typed runtime event semantics", () => {
  test("assistantFinalized is recorded finalization, not an unknown red operation", () => {
    const row = buildReadableActivityRow(record("finalAnswer", "answered", {
      primaryValue: "assistantFinalized", severity: "error", eventSeverity: "error",
    }));
    expect(row.title).toBe("Assistant response finalized");
    expect(row.description).toContain("does not confirm delivery");
    expect(row.statusLabel).toBe("Finalized");
    expect(row.severity).toBe("info");
    expect(row.primaryValue).toBeNull();
    expect(row.hasReadableDetail).toBe(false);
  });

  test("unknown model events remain readable without invented outcomes", () => {
    const row = buildReadableActivityRow(record("modelRun", "unexpectedModelLifecycleName"));
    expect(row.title).toBe("Model activity recorded");
    expect(row.statusLabel).toBe("Recorded");
    expect(row.primaryValue).toBeNull();
    expect(row.salient).toBe(false);
    expect(row.hasReadableDetail).toBe(false);
  });

  test("request-finalization failure doesn't append the enum failed as a sentence", () => {
    const activity = record("requestFinalization", "finalized_request", { taskOutcome: "failed", consequence: "failed" });
    const row = buildReadableActivityRow(activity);
    expect(row.title).toBe("Request finished unsuccessfully");
    expect(row.statusLabel).toBe("Failed");
    expect(row.description).not.toMatch(/incident summary/i);
    expect(buildReadableActivityDetail(activity).narrative).not.toMatch(/\bfailed\.\s*failed\b/i);
    expect(presentReadableResult("failed")).toBeNull();
    expect(buildReadableActivityRow(record("requestFinalization", "finalized_request", {
      taskOutcome: "failed", knownCause: "validation_failed",
    })).description).toBe("A recorded check did not pass.");
  });

  test("failed turn uses its actual error rather than the earlier prepared event", () => {
    const prepared = record("modelRun", "modelRequestPrepared", { requestId: "req-a", startedAt: "2026-11-11T07:29:57Z" });
    const error = record("error", "errorOccurred", {
      requestId: "req-a", startedAt: "2026-11-11T07:29:58Z", severity: "error", eventSeverity: "error",
      summary: 'inference HTTP 404 Not Found: {"error":{"message":"No endpoints found that support image input"}}',
    });
    const finalized = record("requestFinalization", "finalized_request", {
      requestId: "req-a", startedAt: "2026-11-11T07:29:59Z", taskOutcome: "failed", status: "failed",
    });
    const turn = groupIntoTurns([prepared, finalized, error])[0];
    expect(turn).toBeDefined();
    expect(readableTurnTitle(turn!)).toContain("image");
    expect(readableTurnTitle(turn!)).not.toContain("Prepared a model request");
    expect(readableTurnTitle(turn!)).not.toContain("{\"error\"");
  });
});
