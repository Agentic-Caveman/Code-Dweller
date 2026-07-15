import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { eventTab } from "../src/lib/viewportEventRouting";
import { shouldUsePlanFirstWorkflow, shouldUseAgenticPlanning } from "../src/lib/agenticTrigger";
import { dispatchSlashCommand, SLASH_COMMANDS, type SlashCommandContext } from "../src/lib/slashCommands";
import { reducePlanEvent, type PlanArtifactSlice } from "../src/stores/planArtifactStore";
import type { ExecutionEvent } from "../src/ipc/executionStream";

// PLAN-GATE-001 frontend contracts: event routing to the Artifacts tab, the
// plan store reduction, /plan arming, and trigger-net gating by mode.
const planTasksPanelSource = readFileSync(new URL("../src/components/PlanTasksPanel.tsx", import.meta.url), "utf8");

function ev(fields: Record<string, unknown>): ExecutionEvent {
  return fields as unknown as ExecutionEvent;
}

describe("viewport routing of plan lifecycle events", () => {
  const artifactEvents = [
    "planArtifactCreated",
    "planAccepted",
    "planRejected",
    "planRevisionRequested",
    "planTaskListCreated",
    "planTaskUpdated",
    "planTaskGateBlocked",
    "implementationSummaryCreated",
  ];

  test("plan lifecycle events land on the artifacts tab", () => {
    for (const type of artifactEvents) {
      expect(eventTab(ev({ type }))).toBe("artifacts");
    }
  });

  test("agentic planner events stay off the artifacts tab", () => {
    for (const type of ["planMaterialized", "planSurface", "planParseError"]) {
      expect(eventTab(ev({ type }))).not.toBe("artifacts");
    }
  });
});

describe("plan artifact store reduction", () => {
  const empty: PlanArtifactSlice = { current: null, tasks: [], summary: null, tasksPanelVisible: false, artifactFocusNonce: 0 };

  function reduceAll(events: ExecutionEvent[]): PlanArtifactSlice {
    let state = empty;
    for (const event of events) {
      const update = reducePlanEvent(state, event);
      if (update) state = { ...state, ...update };
    }
    return state;
  }

  test("plan creation awaiting acceptance", () => {
    const state = reduceAll([
      ev({ type: "planArtifactCreated", planId: "p1", revision: 1, markdown: "# Plan", requiresAcceptance: true }),
    ]);
    expect(state.current?.status).toBe("awaiting_acceptance");
    expect(state.current?.revision).toBe(1);
    expect(state.current?.markdown).toBe("# Plan");
  });

  test("auto-accepted plan when acceptance not required", () => {
    const state = reduceAll([
      ev({ type: "planArtifactCreated", planId: "p1", revision: 1, markdown: "# Plan", requiresAcceptance: false }),
    ]);
    expect(state.current?.status).toBe("auto_accepted");
  });

  test("revision supersedes the previous plan and clears tasks/summary", () => {
    const state = reduceAll([
      ev({ type: "planArtifactCreated", planId: "p1", revision: 1, markdown: "v1", requiresAcceptance: true }),
      ev({ type: "planTaskListCreated", tasks: [{ id: "t1", label: "a", status: "pending" }] }),
      ev({ type: "implementationSummaryCreated", markdown: "old summary" }),
      ev({ type: "planArtifactCreated", planId: "p1", revision: 2, markdown: "v2", requiresAcceptance: true }),
    ]);
    expect(state.current?.revision).toBe(2);
    expect(state.current?.markdown).toBe("v2");
    expect(state.tasks).toEqual([]);
    expect(state.summary).toBeNull();
  });

  test("accept / reject transitions with note", () => {
    const created = ev({ type: "planArtifactCreated", planId: "p1", revision: 1, markdown: "v1", requiresAcceptance: true });
    expect(reduceAll([created, ev({ type: "planAccepted" })]).current?.status).toBe("accepted");
    expect(reduceAll([created, ev({ type: "planAccepted", auto: true })]).current?.status).toBe("auto_accepted");
    const rejected = reduceAll([created, ev({ type: "planRejected", note: "too broad" })]);
    expect(rejected.current?.status).toBe("rejected");
    expect(rejected.current?.rejectionNote).toBe("too broad");
  });

  test("task list + updates drive the floating panel", () => {
    const state = reduceAll([
      ev({ type: "planArtifactCreated", planId: "p1", revision: 1, markdown: "v1", requiresAcceptance: false }),
      ev({ type: "planTaskListCreated", tasks: [
        { id: "t1", label: "first", status: "pending" },
        { id: "t2", label: "second", status: "pending" },
      ] }),
      ev({ type: "planTaskUpdated", taskId: "t1", status: "done" }),
      ev({ type: "planTaskUpdated", taskId: "t2", status: "in_progress" }),
      ev({ type: "planTaskUpdated", taskId: "t2", status: "bogus" }),
    ]);
    expect(state.tasksPanelVisible).toBe(true);
    expect(state.tasks.find((t) => t.id === "t1")?.status).toBe("done");
    expect(state.tasks.find((t) => t.id === "t2")?.status).toBe("in_progress");
  });

  test("events before a plan exists are ignored", () => {
    expect(reducePlanEvent(empty, ev({ type: "planAccepted" }))).toBeNull();
    expect(reducePlanEvent(empty, ev({ type: "planRejected" }))).toBeNull();
    expect(reducePlanEvent(empty, ev({ type: "toolCallStarted" }))).toBeNull();
  });
});

describe("plan task completion display", () => {
  test("summary alone cannot mark the checklist complete", () => {
    expect(planTasksPanelSource).toContain("const complete = done.length === tasks.length");
    expect(planTasksPanelSource).not.toContain("summary !== null || done.length === tasks.length");
  });
});

describe("plan-first trigger gating", () => {
  const work = "fix the failing test in src/foo.ts";

  test("fires only in caveman mode on work-shaped messages", () => {
    expect(shouldUsePlanFirstWorkflow({ mode: "caveman", message: work })).toBe(true);
    expect(shouldUsePlanFirstWorkflow({ mode: "caveman", message: "why is this error happening" })).toBe(false);
    expect(shouldUsePlanFirstWorkflow({ mode: "agentic", message: work })).toBe(false);
    expect(shouldUsePlanFirstWorkflow({ mode: "code", message: work })).toBe(false);
  });

  test("agentic/code promotion path is unchanged", () => {
    expect(shouldUseAgenticPlanning({ mode: "agentic", message: work })).toBe(true);
    expect(shouldUseAgenticPlanning({ mode: "code", message: work })).toBe(true);
    expect(shouldUseAgenticPlanning({ mode: "caveman", message: work })).toBe(false);
  });
});

describe("/plan slash command", () => {
  function makeContext(overrides: Partial<SlashCommandContext> = {}): {
    context: SlashCommandContext;
    calls: string[];
    messages: string[];
  } {
    const calls: string[] = [];
    const messages: string[] = [];
    const context: SlashCommandContext = {
      startNewSession: async () => {},
      openModelCenter: () => {},
      interrupt: async () => false,
      steer: async () => false,
      insertAssistantMessage: (content: string) => {
        messages.push(content);
        return "msg";
      },
      runCompact: async () => ({ compactFired: false }) as never,
      getSessionGoal: () => null,
      setSessionGoal: async () => {},
      listSkills: async () => [],
      readSkill: async () => ({ id: "", name: "", content: "" }),
      sendSkill: async () => {},
      createLoop: async () => ({ ok: true }),
      listLoops: async () => [],
      stopLoop: async () => ({ ok: true }),
      armPlanFirst: () => {
        calls.push("armPlanFirst");
      },
      ...overrides,
    };
    return { context, calls, messages };
  }

  test("/plan is a registered command", () => {
    expect(SLASH_COMMANDS.some((command) => command.name === "plan")).toBe(true);
  });

  test("/plan arms plan-first and confirms in chat", async () => {
    const { context, calls, messages } = makeContext();
    const result = await dispatchSlashCommand("/plan", context);
    expect(result.handled).toBe(true);
    expect(result.commandName).toBe("plan");
    expect(calls).toEqual(["armPlanFirst"]);
    expect(messages.length).toBe(1);
    expect(messages[0]).toContain("Plan-first armed");
  });

  // STEER-001: /interrupt with a message steers the running turn; bare
  // /interrupt keeps the stop behavior.
  test("/interrupt <message> steers instead of stopping", async () => {
    const steered: string[] = [];
    let interrupted = false;
    const { context, messages } = makeContext({
      steer: async (text: string) => {
        steered.push(text);
        return true;
      },
      interrupt: async () => {
        interrupted = true;
        return true;
      },
    });
    const result = await dispatchSlashCommand("/interrupt focus on the tests instead", context);
    expect(result.handled).toBe(true);
    expect(steered).toEqual(["focus on the tests instead"]);
    expect(interrupted).toBe(false);
    expect(messages.length).toBe(0);
  });

  test("/interrupt <message> with no active run keeps the draft and explains", async () => {
    const { context, messages } = makeContext({ steer: async () => false });
    const result = await dispatchSlashCommand("/interrupt do the other thing", context);
    expect(result.handled).toBe(true);
    expect(result.keepInput).toBe(true);
    expect(messages[0]).toContain("Nothing is running to steer");
  });

  test("bare /interrupt still stops active generation", async () => {
    let interrupted = false;
    const { context, messages } = makeContext({
      interrupt: async () => {
        interrupted = true;
        return true;
      },
    });
    const result = await dispatchSlashCommand("/interrupt", context);
    expect(result.handled).toBe(true);
    expect(interrupted).toBe(true);
    expect(messages[0]).toContain("Interrupted active generation");
  });
});
