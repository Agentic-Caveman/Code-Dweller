import { describe, expect, test } from "bun:test";
import {
  buildTaskStateContext,
  isAgenticStatusFollowUp,
  looksLikeAgenticWorkRequest,
  looksLikeTaskStateFollowUp,
  shouldUseAgenticPlanning,
} from "../src/lib/agenticTrigger";
import type { TaskBoardTask } from "../src/ipc/taskBoard";

describe("looksLikeAgenticWorkRequest", () => {
  test("conversational messages are not work requests", () => {
    expect(looksLikeAgenticWorkRequest("hello")).toBe(false);
    expect(looksLikeAgenticWorkRequest("how are you")).toBe(false);
    expect(looksLikeAgenticWorkRequest("")).toBe(false);
    expect(looksLikeAgenticWorkRequest("   ")).toBe(false);
  });

  test("normal questions are not work requests", () => {
    expect(looksLikeAgenticWorkRequest("why is this error happening")).toBe(false);
    expect(looksLikeAgenticWorkRequest("what do you think about rust")).toBe(false);
  });

  test("status follow-ups are not work requests", () => {
    expect(looksLikeAgenticWorkRequest("what is the current status")).toBe(false);
    expect(looksLikeAgenticWorkRequest("how's it going")).toBe(false);
  });

  test("work requests with artifacts/paths trigger", () => {
    expect(looksLikeAgenticWorkRequest("build a benchmark html report from these json files")).toBe(true);
    expect(looksLikeAgenticWorkRequest("create a markdown summary of these logs")).toBe(true);
    expect(looksLikeAgenticWorkRequest("fix the failing test in src/foo.ts")).toBe(true);
  });

  test("a work verb without a concrete artifact does not trigger", () => {
    expect(looksLikeAgenticWorkRequest("make me laugh")).toBe(false);
  });
});

describe("isAgenticStatusFollowUp", () => {
  test("detects status questions", () => {
    expect(isAgenticStatusFollowUp("what is the current status")).toBe(true);
    expect(isAgenticStatusFollowUp("how's it going")).toBe(true);
    expect(isAgenticStatusFollowUp("did it start")).toBe(true);
    expect(isAgenticStatusFollowUp("any progress?")).toBe(true);
  });

  test("does not flag plain conversation", () => {
    expect(isAgenticStatusFollowUp("hello")).toBe(false);
    expect(isAgenticStatusFollowUp("build a html page")).toBe(false);
  });
});

describe("looksLikeTaskStateFollowUp", () => {
  test("artifact-location questions count as task-state follow-ups", () => {
    expect(looksLikeTaskStateFollowUp("where are the output files")).toBe(true);
    expect(looksLikeTaskStateFollowUp("show me the html artifacts")).toBe(true);
  });

  test("greetings do not", () => {
    expect(looksLikeTaskStateFollowUp("hello")).toBe(false);
  });
});

describe("shouldUseAgenticPlanning", () => {
  test("requires agentic mode AND a work request", () => {
    expect(shouldUseAgenticPlanning({ mode: "agentic", message: "hello" })).toBe(false);
    expect(shouldUseAgenticPlanning({ mode: "agentic", message: "how are you" })).toBe(false);
    expect(shouldUseAgenticPlanning({ mode: "agentic", message: "what is the current status" })).toBe(false);
    expect(shouldUseAgenticPlanning({ mode: "agentic", message: "build a benchmark html report from these json files" })).toBe(true);
    expect(shouldUseAgenticPlanning({ mode: "caveman", message: "build a benchmark html report from these json files" })).toBe(false);
    expect(shouldUseAgenticPlanning({ mode: "code", message: "build a benchmark html report from these json files" })).toBe(false);
  });
});

function task(partial: Partial<TaskBoardTask>): TaskBoardTask {
  return {
    id: partial.taskId ?? "task-1",
    taskId: partial.taskId ?? "task-1",
    description: partial.description ?? "desc",
    status: partial.status ?? "queued",
    created: partial.created ?? "2026-06-10T00:00:00Z",
    source: partial.source ?? "agentic-intake",
    stateHistory: partial.stateHistory ?? [],
    ...partial,
  } as TaskBoardTask;
}

describe("buildTaskStateContext", () => {
  test("returns empty for no agentic tasks", () => {
    expect(buildTaskStateContext([task({ source: "user-direct" })])).toBe("");
  });

  test("summarizes latest agentic parent and its subtasks", () => {
    const parent = task({
      taskId: "parent-1",
      taskType: "agentic_parent",
      description: "Build the report",
      status: "delegated",
      agentSummary: "Two of three subtasks done.",
    });
    const child = task({
      taskId: "sub-1",
      description: "Render html",
      status: "pending_agent_review",
      agentic: { parentTaskId: "parent-1" },
    });
    const context = buildTaskStateContext([parent, child]);
    expect(context).toContain("TASK BOARD STATE CONTEXT");
    expect(context).toContain("Build the report");
    expect(context).toContain("pending_agent_review: Render html");
    expect(context).toContain("do not start new work");
  });
});
