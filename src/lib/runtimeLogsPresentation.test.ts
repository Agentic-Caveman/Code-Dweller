import { describe, expect, test } from "bun:test";
import type { RuntimeActivityItem } from "../ipc/logs";
import type { ToolCall } from "./toolTimeline";
import {
  buildReadableActivityDetail,
  buildReadableActivityRow,
  LOG_CATEGORY_LABELS,
  resolveAttentionSummary,
} from "./runtimeLogsNavigator";
import {
  isUnresolvedActivity,
  presentActivityTitle,
  presentAttentionSummary,
  presentReadableCause,
  presentReadableOutcome,
  presentReadableResult,
  presentToolTitle,
  type ToolRenderContext,
} from "./toolTimelinePresentation";

const human: ToolRenderContext = { detail: "human" };

const REPO_CHECK = "rtk git status --short; rtk git branch --show-current; rtk git diff --check";

/** A recorded activity, with only the fields the projection may read. */
function recorded(overrides: Partial<RuntimeActivityItem> & { action?: string | null } = {}): RuntimeActivityItem {
  return {
    id: "tool|event-1",
    kind: "toolExecution",
    category: "Tools",
    title: "Tool executed: edit_file",
    summary: "edit_file touched src/sessions.rs · Status: success",
    status: "success",
    severity: "info",
    eventSeverity: "info",
    recoveryOutcome: "not_applicable",
    relatedAttempts: [],
    navigationTargets: [],
    technicalEvidence: [],
    rawEventRefs: [],
    ...overrides,
  };
}

function liveCall(toolName: string, target: string, status = "success"): ToolCall {
  const isCommand = toolName === "run_command" || toolName === "flint";
  return {
    toolCallId: `live-${toolName}`,
    toolName,
    status,
    target: {
      summary: isCommand ? `Run ${target}` : `Edit ${target}`,
      ...(isCommand ? { commandPreview: target } : { path: target }),
    },
    correlation: { toolCallId: `live-${toolName}` },
  } as ToolCall;
}

/** Every string the readable surface is allowed to show for one activity. */
function readableSurface(activity: RuntimeActivityItem): string {
  const row = buildReadableActivityRow(activity);
  const detail = buildReadableActivityDetail(activity);
  return [
    row.title,
    row.description,
    row.primaryValue ?? "",
    row.categoryLabel,
    row.statusLabel,
    detail.title,
    detail.narrative,
    detail.result,
    detail.affected ?? "",
    detail.duration ?? "",
    detail.started ?? "",
  ].join("\n");
}

const FORBIDDEN = [
  "edit_file",
  "write_file",
  "run_command",
  "git_diff",
  "runStatusChanged",
  "command_failed",
  "expected_text_changed",
  "background-job",
  "Tool executed",
  "READABLE DETAIL",
  "tool call",
  "request chat",
];

describe("readable activity titles state meaning, not tool names", () => {
  test("a repository check is described as a repository check", () => {
    expect(buildReadableActivityRow(recorded({ action: "git_diff" })).title).toBe("Checked repository changes");
    expect(buildReadableActivityRow(recorded({ action: "git_status" })).title).toBe("Checked repository status");
  });

  test("the compound repository integrity check reads as one check", () => {
    expect(presentActivityTitle({ action: "run_command", target: REPO_CHECK, outcome: "succeeded" }))
      .toBe("Checked repository status and diff integrity");
  });

  test("the raw command never becomes the explanation", () => {
    const surface = readableSurface(recorded({ action: "run_command", target: REPO_CHECK }));
    expect(surface).not.toContain("rtk git");
    // It is still available, just not as prose.
    expect(buildReadableActivityDetail(recorded({ action: "run_command", target: REPO_CHECK })).command).toBe(REPO_CHECK);
  });

  test("an edit reads as an edit, without the duplicated verb", () => {
    const row = buildReadableActivityRow(recorded({ action: "edit_file", target: "src/sessions.rs" }));
    expect(row.title).toBe("Updated src/sessions.rs");
    expect(row.title).not.toMatch(/Edit\s+Edit/);
    expect(row.title).not.toContain("edit_file");
  });

  test("a failed edit names the file that could not be updated", () => {
    const failed = recorded({
      action: "edit_file",
      target: "src/sessions.rs",
      status: "failed",
      eventSeverity: "error",
      knownCause: "expected_text_changed",
    });
    const row = buildReadableActivityRow(failed);
    expect(row.title).toBe("Couldn’t update src/sessions.rs");
    expect(row.description).toContain("expected text had changed");
  });

  test("a failed repository check is attributed to the check, not to status=failed", () => {
    const row = buildReadableActivityRow(recorded({ action: "git_diff", status: "failed", eventSeverity: "error" }));
    expect(row.title).toBe("Repository check failed");
    expect(row.description).not.toContain("status=failed");
  });
});

describe("technical facts stay out of the readable layer", () => {
  test("a known cause code becomes a sentence and an unknown one stays honest", () => {
    expect(presentReadableCause("command_failed")).toBe("The command exited unsuccessfully.");
    expect(presentReadableCause("expected_text_changed"))
      .toBe("The edit could not be applied because the expected text had changed.");
    // No fabricated root cause.
    expect(presentReadableCause("quantum_flux")).toBeNull();
    expect(presentReadableCause(null)).toBeNull();
  });

  test("an unmapped cause is admitted, not invented", () => {
    const row = buildReadableActivityRow(recorded({
      action: "read_file",
      target: "src/a.rs",
      status: "failed",
      eventSeverity: "error",
      knownCause: "quantum_flux",
    }));
    expect(row.description).toBe("The action failed. A more specific cause was not recorded.");
  });

  test("a raw result object is refused by the readable layer", () => {
    expect(presentReadableResult('output: {"background":true,"handle":"cmd-ba754ab4"}')).toBeNull();
    expect(presentReadableResult('{"ok":false,"status":"failed"}')).toBeNull();
    expect(presentReadableResult("Result not recorded")).toBeNull();
  });

  test("a background launch response is not presented as the task result", () => {
    const row = buildReadableActivityRow(recorded({
      action: "run_command",
      target: REPO_CHECK,
      status: "running",
      consequence: 'output: {"background":true,"handle":"cmd-ba754ab4-4d21"}',
    }));
    expect(row.description).not.toContain("cmd-ba754ab4");
    expect(row.description).not.toContain('{"background"');
  });

  test("a launch that later failed is described by its terminal outcome", () => {
    const detail = buildReadableActivityDetail(recorded({
      action: "run_command",
      target: REPO_CHECK,
      status: "failed",
      eventSeverity: "error",
      attentionState: "needs_attention",
      knownCause: "command_failed",
      consequence: 'output: {"background":true,"handle":"cmd-ba754ab4-4d21"}',
    }));
    expect(detail.title).toBe("Checked repository status and diff integrity");
    expect(detail.result).toBe("Needs attention");
    expect(detail.narrative).toContain("The command exited unsuccessfully.");
  });

  test("no identifier, cause code or event name reaches the readable surface", () => {
    const surface = readableSurface(recorded({
      action: "edit_file",
      target: "src/sessions.rs",
      status: "failed",
      eventSeverity: "error",
      knownCause: "stale_base",
      requestId: "chat-b24f9c2e-1a7d-4f31-9d0a-9f2b6c5e7a11",
      runId: "run-9931",
      toolCallId: "hQ0-7712",
      startedAt: "2026-09-30T00:42:58.599Z",
      finishedAt: "2026-09-30T00:43:29.579Z",
      durationMs: 30_980,
    }));
    for (const forbidden of FORBIDDEN) {
      expect(surface).not.toContain(forbidden);
    }
    expect(surface).not.toContain("2026-09-30T00:42:58.599Z");
    expect(surface).not.toContain("chat-b24f9c2e");
    expect(surface).not.toContain("hQ0-7712");
  });

  test("exact ISO time is replaced by local time, and the readable time keeps seconds", () => {
    const detail = buildReadableActivityDetail(recorded({
      action: "read_file",
      target: "src/sessions.rs",
      startedAt: "2026-09-30T00:42:58.599Z",
      durationMs: 30_980,
    }));
    expect(detail.started).not.toBeNull();
    expect(detail.started).not.toContain("2026-09-30");
    expect(detail.duration).toBe("31 seconds");
  });
});

describe("outcomes are stated in words, and recovery is preserved", () => {
  test("a missing finalization record is not read as success", () => {
    const legacy = recorded({ action: "read_file", target: "src/a.rs", status: null, taskOutcome: null });
    expect(buildReadableActivityRow(legacy).statusLabel).toBe("Result not recorded");
    expect(presentReadableOutcome({ status: "recorded" }).outcome).toBe("unknown");
  });

  test("a recovered failure reads as recovered, not as an open problem", () => {
    const recovered = recorded({
      action: "edit_file",
      target: "src/sessions.rs",
      status: "failed",
      eventSeverity: "error",
      recoveryOutcome: "recovered",
    });
    const row = buildReadableActivityRow(recovered);
    expect(row.statusLabel).toBe("Recovered");
    // Visible in Issues without reading as an unresolved red failure.
    expect(row.categoryLabel).toBe("Issues");
    expect(row.severity).toBe("info");
    expect(row.description).toContain("A later attempt linked to this one succeeded.");
    expect(isUnresolvedActivity(recovered)).toBe(false);
  });

  test("an unresolved failure stays unresolved even when the request was answered", () => {
    const answered = recorded({
      action: "run_command",
      target: REPO_CHECK,
      status: "failed",
      eventSeverity: "error",
      attentionState: "needs_attention",
      taskOutcome: "answered",
    });
    expect(isUnresolvedActivity(answered)).toBe(true);
    expect(buildReadableActivityRow(answered).statusLabel).toBe("Needs attention");
  });

  test("cancelled work is named as cancelled", () => {
    expect(presentReadableOutcome({ taskOutcome: "cancelled" })).toEqual({ label: "Cancelled", outcome: "cancelled" });
  });
});

describe("needs attention is human text, never an opaque id", () => {
  const BACKGROUND_ATTENTION = {
    attentionId: "background-job:cmd-ba754ab4-4d21-4c33-9f8a-2f1c6b0d5e77",
    title: "Background command failed",
    bodyPreview: "A background command failed. Use read_command_job for its retained output.",
  };

  test("the attention record's own title wins", () => {
    expect(presentAttentionSummary([BACKGROUND_ATTENTION], () => null)).toBe("Background command failed");
    expect(resolveAttentionSummary([BACKGROUND_ATTENTION], () => null)).toBe("Background command failed");
  });

  test("a resolvable incident describes the activity instead of the id", () => {
    const summary = presentAttentionSummary(
      [{ attentionId: "background-job:cmd-42" }],
      () => "Checked repository status and diff integrity",
    );
    expect(summary).toBe("Checked repository status and diff integrity");
    expect(summary).not.toContain("background-job");
    expect(summary).not.toContain("cmd-42");
  });

  test("an unresolvable id falls back to honest generic wording", () => {
    expect(presentAttentionSummary([{ attentionId: "background-job:cmd-9f" }], () => null))
      .toBe("An unresolved runtime issue was recorded");
    expect(presentAttentionSummary(undefined, () => null))
      .toBe("An unresolved runtime issue was recorded");
  });
});

describe("live and historical presentation agree", () => {
  test.each([
    ["edit_file", "src/sessions.rs"],
    ["write_file", "src/new.ts"],
    ["read_file", "src/a.rs"],
    ["run_command", "bun test src/lib/runtimeLogsNavigator.test.ts"],
    ["git_diff", "src/a.rs"],
  ])("%s is described the same way live and in history", (action, target) => {
    const live = presentToolTitle(liveCall(action, target), `Used ${action}`, human);
    const historical = buildReadableActivityRow(recorded({ action, target })).title;
    expect(historical).toBe(live);
  });

  test("a live failure and its recorded failure read the same way", () => {
    const target = "src/sessions.rs";
    expect(presentToolTitle(liveCall("edit_file", target, "failed"), "Used edit_file", human))
      .toBe(buildReadableActivityRow(recorded({ action: "edit_file", target, status: "failed" })).title);
  });

  test("an unclassified action never prints its protocol name", () => {
    expect(presentActivityTitle({ action: "quantum_widget", outcome: "failed" })).toBe("A runtime operation failed");
    expect(presentActivityTitle({ action: "quantum_widget", outcome: "succeeded" }, "Used quantum_widget"))
      .toBe("Used quantum_widget");
  });
});

describe("evidence coverage is not task success", () => {
  test("coverage and outcome are separate facts", () => {
    // Complete coverage with no finalization record: full history, unknown result.
    const row = buildReadableActivityRow(recorded({ status: null }));
    expect(row.statusLabel).toBe("Result not recorded");
    expect(LOG_CATEGORY_LABELS.overview).toBe("Activity");
  });
});
