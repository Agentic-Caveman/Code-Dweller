import { describe, expect, test } from "bun:test";
import type { ToolCall } from "./toolTimeline";
import { buildReadableActivityRow } from "./runtimeLogsNavigator";
import {
  parseToolSummaryArgs,
  presentGroupTitle,
  presentPrimaryEntry,
  presentTaskWorkLabel,
  presentToolTitle,
  technicalDetailsLabel,
  type ToolRenderContext,
} from "./toolTimelinePresentation";

function call(toolName: string, summary: string): ToolCall {
  return {
    toolCallId: `call-${toolName}`,
    toolName,
    status: "success",
    target: { summary },
    correlation: { toolCallId: `call-${toolName}`, requestId: "req-1" },
  } as ToolCall;
}

const DELEGATE = call("delegate_agent", "Used delegate_agent (isolation=required, objective=Fix the login bug, then add a test, profile=edit)");
const ACCEPT = call("accept_agent", "Used accept_agent (run_id=sess-1790056127109538900)");
const READ = call("read_agent", "Used read_agent (run_id=sess-1790056127109538900)");
const WAIT = call("wait_agent", "Used wait_agent");
const EDIT = call("edit_file", "Edit main.rs");

const human: ToolRenderContext = { detail: "human" };
const operational: ToolRenderContext = {
  detail: "operational",
  runName: (runId) => (runId === "sess-1790056127109538900" ? "CODING 1" : null),
};
const technical: ToolRenderContext = { detail: "technical" };

describe("delegation tools read as work in Caveman", () => {
  test("protocol names, run ids and isolation enums are gone from the headline", () => {
    const titles = [DELEGATE, READ, ACCEPT, WAIT].map((tool) => presentToolTitle(tool, tool.target.summary!, human));
    expect(titles).toEqual([
      "Delegated work — Fix the login bug, then add a test",
      "Checked delegated result",
      "Accepted result",
      "Waited for delegated work",
    ]);
    for (const title of titles) {
      expect(title).not.toMatch(/_agent|run_id|sess-|required|isolation|profile/);
    }
  });

  test("ordinary tools read as what they did, not as a bare verb", () => {
    // The backend summary is `Edit main.rs`; the reader is told the file that
    // changed, which is the same wording Runtime Logs gives a historical edit.
    expect(presentToolTitle(EDIT, "Edit main.rs", human)).toBe("Updated main.rs");
    expect(presentToolTitle(EDIT, "Edit main.rs", human)).toBe(
      buildReadableActivityRow({
        id: "tool|e1",
        kind: "toolExecution",
        category: "Tools",
        title: "Tool executed: edit_file",
        summary: "edit_file touched main.rs",
        status: "success",
        action: "edit_file",
        target: "main.rs",
        relatedAttempts: [],
        navigationTargets: [],
        technicalEvidence: [],
        rawEventRefs: [],
      }).title,
    );
  });

  test("a delegation group is named as work, not tool usage", () => {
    expect(presentGroupTitle([DELEGATE, WAIT], human)).toBe("Worked with delegated tasks");
    expect(presentGroupTitle([DELEGATE, EDIT], human)).toBe("Worked with delegated tasks / Edited 1 file");
    expect(presentTaskWorkLabel(3, human)).toBe("Work · 3 steps");
  });
});

describe("Agentic names workers and their phase", () => {
  test("worker identity, isolation and acceptance read operationally", () => {
    expect(presentToolTitle(DELEGATE, "", operational)).toBe("Started a worker in isolated workspace — Fix the login bug, then add a test");
    expect(presentToolTitle(call("delegate_agent", "Used delegate_agent (objective=Survey, profile=inspect, soul=RESEARCH)"), "", operational))
      .toBe("Started RESEARCH worker — Survey");
    expect(presentToolTitle(READ, "", operational)).toBe("CODING 1 · result inspected");
    expect(presentToolTitle(ACCEPT, "", operational)).toBe("CODING 1 · accepted into Main workspace");
    expect(presentGroupTitle([DELEGATE], operational)).toBe("Coordinated workers");
    expect(presentTaskWorkLabel(1, operational)).toBe("Task work · 1 action");
  });

  test("an unknown run falls back to a generic worker, never its id", () => {
    const title = presentToolTitle(call("stop_agent", "Used stop_agent (run_id=sess-unknown)"), "", operational);
    expect(title).toBe("Worker · stopped");
  });
});

describe("Code keeps the exact technical record", () => {
  test("headline, group and block labels are the canonical ones", () => {
    expect(presentToolTitle(ACCEPT, ACCEPT.target.summary!, technical)).toBe(ACCEPT.target.summary!);
    expect(presentGroupTitle([DELEGATE], technical)).toBe("1 other action");
    expect(presentTaskWorkLabel(2, technical)).toBe("Task work · 2 tool calls");
    expect(technicalDetailsLabel(technical)).toBe("Raw");
  });
});

describe("tool group summary", () => {
  test("aggregates distinct unrecognized tools without repeating a generic label", () => {
    const tools = [
      call("list_directory", "Listed project"),
      call("list_directory", "Listed models"),
      ...Array.from({ length: 8 }, (_, index) => call(`mcp_extension_${index}`, `Called extension ${index}`)),
    ];
    expect(presentGroupTitle(tools, technical)).toBe("Listed 2 folders / 8 other actions");
    expect(presentGroupTitle(tools, human)).toBe("Listed 2 folders / 8 other actions");
    expect(presentGroupTitle(tools, technical)).not.toContain("Used 1 tool");
  });

  test("retains a single unknown action and recognized action counts", () => {
    expect(presentGroupTitle([call("query_memory", "Queried memory")], technical)).toBe("1 other action");
    expect(presentGroupTitle([EDIT, call("query_memory", "Queried memory")], technical))
      .toBe("Edited 1 file / 1 other action");
  });
});

describe("canonical data is retained", () => {
  test("presentation never mutates the row", () => {
    const frozen = JSON.stringify(ACCEPT);
    presentToolTitle(ACCEPT, ACCEPT.target.summary!, human);
    presentToolTitle(ACCEPT, ACCEPT.target.summary!, operational);
    expect(JSON.stringify(ACCEPT)).toBe(frozen);
  });

  test("physical paths leave the visible lines outside Code, and stay in Technical details", () => {
    const physical = String.raw`C:\Users\me\.codedweller\worker-roots\p-1\sess-2\checkout\src\app.ts`;
    expect(presentPrimaryEntry({ label: "Runs from", value: physical }, human)).toBeNull();
    expect(presentPrimaryEntry({ label: "Path", value: physical }, operational)).toEqual({ label: "Path", value: "src/app.ts" });
    expect(presentPrimaryEntry({ label: "Runs from", value: physical }, technical)).toEqual({ label: "Runs from", value: physical });
    expect(technicalDetailsLabel(human)).toBe("Technical details");
  });

  test("argument parsing survives commas inside values", () => {
    expect(parseToolSummaryArgs(DELEGATE.target.summary)).toEqual({
      isolation: "required",
      objective: "Fix the login bug, then add a test",
      profile: "edit",
    });
    expect(parseToolSummaryArgs("Used wait_agent")).toEqual({});
  });
});
