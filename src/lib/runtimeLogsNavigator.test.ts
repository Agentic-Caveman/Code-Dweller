import { describe, expect, test } from "bun:test";
import type { RuntimeActivityItem } from "../ipc/logs";
import type { ToolCall } from "./toolTimeline";
import {
  buildReadableActivityRow,
  emptyRuntimeLogsFilters,
  filtersRequireRawEvents,
  LOG_CATEGORY_LABELS,
  queryFromFilters,
} from "./runtimeLogsNavigator";
import { presentToolTitle, type ToolRenderContext } from "./toolTimelinePresentation";

const human: ToolRenderContext = { detail: "human" };

function historical(action: string, target: string): RuntimeActivityItem {
  return {
    id: `history-${action}`,
    kind: "toolExecution",
    category: "Tools",
    title: `Tool executed: ${action}`,
    summary: `${action} touched ${target} · Status: success`,
    status: "success",
    severity: "info",
    eventSeverity: "info",
    recoveryOutcome: "not_applicable",
    action,
    target,
    relatedAttempts: [],
    navigationTargets: [],
    technicalEvidence: [],
    rawEventRefs: [],
  };
}

function live(action: string, target: string): ToolCall {
  const isCommand = action === "run_command";
  return {
    toolCallId: `live-${action}`,
    toolName: action,
    status: "success",
    target: {
      summary: isCommand ? `Run ${target}` : `Edit ${target}`,
      ...(isCommand ? { commandPreview: target } : { path: target }),
    },
    correlation: { toolCallId: `live-${action}` },
  } as ToolCall;
}

describe("Runtime Logs readable filters", () => {
  test("readable status/outcome stays on activity queries", () => {
    const filters = { ...emptyRuntimeLogsFilters, sessionId: "session-a", category: "overview" as const, status: "recovered" };
    expect(filtersRequireRawEvents(filters)).toBe(false);
    expect(queryFromFilters(filters)?.status).toBe("recovered");
  });

  test("technical record filters stay on the raw-event lane", () => {
    expect(filtersRequireRawEvents({ ...emptyRuntimeLogsFilters, sessionId: "s", category: "raw_events" })).toBe(true);
    expect(filtersRequireRawEvents({ ...emptyRuntimeLogsFilters, sessionId: "s", eventType: "toolExecuted" })).toBe(true);
    expect(filtersRequireRawEvents({ ...emptyRuntimeLogsFilters, sessionId: "s", cause: "timeout" })).toBe(true);
    expect(filtersRequireRawEvents({ ...emptyRuntimeLogsFilters, sessionId: "s", logFile: "execution-2026-10-01.jsonl" })).toBe(true);
  });

  test("category vocabulary is the readable five-name model", () => {
    expect(new Set(Object.values(LOG_CATEGORY_LABELS))).toEqual(
      new Set(["Activity", "Actions", "Approvals", "Issues", "Technical records"]),
    );
  });
});

describe("shared live/history tool action projection", () => {
  test.each([
    ["edit_file", "src/main.rs"],
    ["run_command", "bun test src/lib/runtimeLogsNavigator.test.ts"],
  ])("%s has equivalent action semantics live and in history", (action, target) => {
    const liveCall = live(action, target);
    const liveTitle = presentToolTitle(liveCall, liveCall.target.summary, human);
    const historicalTitle = buildReadableActivityRow(historical(action, target)).title;
    expect(historicalTitle).toBe(liveTitle);
  });
});
