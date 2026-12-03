import { describe, expect, test } from "bun:test";
import {
  classifyRun,
  toWorkspaceRunInput,
  evidenceDisposition,
  humanRunLabel,
  planProgressWindow,
  projectInputs,
  projectSources,
  projectWorkspacePanel,
  workspaceMenuActions,
  workspaceToggleAttention,
  type WorkspaceProjectionInput,
  type WorkspaceRunInput,
} from "./workspacePanelProjection";
import { modeExperiencePolicy } from "./interactionModePolicy";
import type { InteractionMode } from "../stores/chatHistoryStore";
import type { PlanTask } from "../ipc/planGate";

function idle(mode: InteractionMode, overrides: Partial<WorkspaceProjectionInput> = {}): WorkspaceProjectionInput {
  return {
    mode,
    project: { label: null, branch: null },
    workspace: { state: "ready", value: { placement: "unassigned", finalization: null } },
    runs: { state: "ready", value: [] },
    edits: { pendingFiles: 0, appliedFiles: 0, added: 0, removed: 0 },
    git: { state: "ready", value: { changedFiles: 0 } },
    inputs: [],
    sources: { state: "ready", value: [] },
    outputs: [],
    plan: null,
    progressExpanded: false,
    ...overrides,
  };
}

const project = { label: "sample_project", branch: "main" };
const direct = { state: "ready" as const, value: { placement: "direct" as const, finalization: null } };

function project3(mode: InteractionMode, input: WorkspaceProjectionInput) {
  return projectWorkspacePanel(input, modeExperiencePolicy(mode));
}
const view = (mode: InteractionMode, overrides: Partial<WorkspaceProjectionInput> = {}) =>
  project3(mode, idle(mode, overrides));
const ids = (mode: InteractionMode, overrides: Partial<WorkspaceProjectionInput> = {}) =>
  view(mode, overrides).sections.map((section) => section.id);
const labels = (mode: InteractionMode, overrides: Partial<WorkspaceProjectionInput> = {}, id = "changes") =>
  view(mode, overrides).sections.find((section) => section.id === id)?.rows.map((row) => row.label) ?? [];

function run(overrides: Partial<WorkspaceRunInput> & { id: string }): WorkspaceRunInput {
  return { displayName: "CODING 1", status: "working", ...overrides };
}

describe("an idle session shows no dead capability rows", () => {
  test.each(["caveman", "agentic", "code"] as const)("%s: nothing happening keeps only the Sources attachment entry point", (mode) => {
    const model = view(mode);
    expect(model.sections.map((section) => section.id)).toEqual(["sources"]);
    expect(model.sections[0]?.rows).toEqual([]);
    expect(model.sections[0]?.summary).toBeUndefined();
    expect(model.escalation).toBeNull();
  });

  test("no dead zero-count capability rows appear", () => {
    const every = ["progress", "subagents", "changes", "git", "inputs", "sources", "outputs"];
    for (const mode of ["caveman", "agentic", "code"] as const) {
      for (const id of ids(mode, { project, workspace: direct })) expect(every).toContain(id);
    }
  });

  test("an ordinary project folder shows no Git section or unavailable warning", () => {
    const model = view("code", {
      project: { label: "notes", branch: null },
      workspace: direct,
      git: null,
    });
    expect(model.sections.some((section) => section.id === "git")).toBe(false);
    expect(model.sections.flatMap((section) => section.rows).some((row) => /git/i.test(row.label))).toBe(false);
  });
});

describe("truthful change phases stay distinct across Office and Coding workspace interfaces (§4.1, matrix D)", () => {
  const phases: Array<[string, Partial<WorkspaceProjectionInput>, Record<InteractionMode, string | null>]> = [
    [
      "private worker result awaiting integration",
      { runs: { state: "ready", value: [run({ id: "r1", status: "ready_for_review", sourceDisposition: "pending_private_integration", resultState: "ready_for_review", privateWorkspace: true })] } },
      { caveman: "Changes ready to review", agentic: "CODING 1 changes ready to review", code: "CODING 1 changes ready to review" },
    ],
    [
      "worker result already in the effective workspace",
      { runs: { state: "ready", value: [run({ id: "r1", status: "ready_for_review", sourceDisposition: "already_in_effective_workspace", resultState: "ready_for_review" })] } },
      { caveman: null, agentic: null, code: null },
    ],
    [
      "direct Main project changes",
      { project, workspace: direct, git: { state: "ready", value: { changedFiles: 7 } } },
      { caveman: null, agentic: "Changes", code: null },
    ],
    [
      "integration conflict",
      { runs: { state: "ready", value: [run({ id: "r1", status: "completed", integrationState: "conflict", conflictPaths: ["a.ts"] })] } },
      { caveman: "Changes need conflict resolution", agentic: "CODING 1 changes need conflict resolution", code: "CODING 1 changes need conflict resolution" },
    ],
  ];

  test.each(phases)("%s", (_name, overrides, expected) => {
    for (const mode of ["caveman", "agentic", "code"] as const) {
      if (expected[mode] === null) expect(labels(mode, overrides)).toEqual([]);
      else expect(labels(mode, overrides)).toContain(expected[mode]!);
      // Never the generic label that erases the decision boundary.
      expect(labels(mode, overrides).join("|")).not.toMatch(/files updated/);
    }
  });

  test("isolated Main with changes is ready to apply to project — never 'project files changed'", () => {
    const isolated: Partial<WorkspaceProjectionInput> = {
      project,
      workspace: { state: "ready", value: { placement: "isolated", finalization: { state: "ready", canIntegrate: true, conflictPaths: [], blockers: [] } } },
      git: { state: "ready", value: { changedFiles: 3 } },
      edits: { pendingFiles: 0, appliedFiles: 3, added: 10, removed: 1 },
    };
    // Office suppresses ordinary developer bookkeeping but never an unresolved
    // decision boundary.
    expect(labels("caveman", isolated)).toEqual(["Ready to apply to project"]);
    expect(labels("agentic", isolated)).toEqual(["Changes", "Ready to apply to project"]);
    expect(labels("code", isolated)).toEqual(["Ready to apply to project"]);
    for (const mode of ["caveman", "agentic", "code"] as const) {
      expect(labels(mode, isolated).join("|")).not.toContain("project files changed");
    }
  });

  test("an isolated Main with nothing to apply offers nothing to apply", () => {
    expect(ids("caveman", {
      project,
      workspace: { state: "ready", value: { placement: "isolated", finalization: { state: "ready", canIntegrate: true, conflictPaths: [], blockers: [] } } },
    })).toEqual(["sources"]);
  });

  test("Main finalization conflict and blockers stay visible in Caveman, humanly", () => {
    const conflict = labels("caveman", {
      project,
      workspace: { state: "ready", value: { placement: "isolated", finalization: { state: "conflict", canIntegrate: false, conflictPaths: ["x.ts"], blockers: [] } } },
    });
    expect(conflict).toEqual(["Changes need conflict resolution"]);
    const blocked = view("caveman", {
      project,
      git: { state: "ready", value: { changedFiles: 2 } },
      workspace: { state: "ready", value: { placement: "isolated", finalization: { state: "ready", canIntegrate: false, conflictPaths: [], blockers: ["CODING 2 still owns a private result"] } } },
    });
    const changes = blocked.sections.find((section) => section.id === "changes")!;
    expect(changes.rows.map((row) => row.label)).toEqual(["Ready to apply to project", "Delegated work must finish before applying"]);
    expect(changes.attention).toBe("action_required");
    expect(changes.defaultOpen).toBe(true);
  });

  test("pending proposals are proposals, not applied changes", () => {
    expect(labels("caveman", { edits: { pendingFiles: 2, appliedFiles: 0, added: 0, removed: 0 } })).toEqual(["Changes ready to review"]);
    expect(labels("code", { project, workspace: direct, edits: { pendingFiles: 2, appliedFiles: 3, added: 0, removed: 0 } }))
      .toEqual(["2 proposals ready to review"]);
  });
});

describe("loading, unavailable and stale are never zero (§4.3, matrix E)", () => {
  test("workspace status failure is said, and placement-dependent claims are withheld", () => {
    const model = view("caveman", {
      project,
      workspace: { state: "unavailable", value: null },
      git: { state: "ready", value: { changedFiles: 5 } },
    });
    expect(model.sections.find((section) => section.id === "changes")?.rows.map((row) => row.label)).toEqual(["Workspace status unavailable"]);
  });

  test("git failure is 'unavailable', not 'no changes'", () => {
    const changes = view("code", { project, workspace: direct, git: { state: "unavailable", value: null } })
      .sections.find((section) => section.id === "changes")!;
    expect(changes.rows.map((row) => row.label)).toEqual(["Git status unavailable"]);
    expect(changes.attention).toBe("error");
  });

  test("a retained reading is marked stale", () => {
    expect(labels("code", { project, workspace: direct, git: { state: "stale", value: { changedFiles: 4 } } }))
      .toEqual(["Git status may be out of date"]);
  });

  test("still loading shows nothing rather than a false zero", () => {
    expect(ids("code", { project, workspace: direct, git: { state: "loading", value: null } })).toEqual(["git", "sources"]);
  });

  test("sources and the roster report failure instead of emptiness", () => {
    expect(labels("caveman", { sources: { state: "unavailable", value: null } }, "sources")).toEqual(["Sources could not be refreshed"]);
    expect(labels("agentic", { runs: { state: "unavailable", value: null } }, "subagents")).toEqual(["Subagent status unavailable"]);
    expect(labels("caveman", { runs: { state: "unavailable", value: null } }, "subagents")).toEqual(["Agent status unavailable"]);
  });
});

describe("Subagent lifecycle: active and actionable surface, resolved history compacts (§4.2)", () => {
  const completed = run({ id: "done", displayName: "RESEARCH 1", status: "completed", resultState: "accepted" });
  const working = run({ id: "live", displayName: "CODING 1", status: "working" });
  const review = run({ id: "review", displayName: "REVIEWER 1", status: "ready_for_review", sourceDisposition: "pending_private_integration", resultState: "ready_for_review" });

  test("Caveman shows active work in human words and drops resolved history", () => {
    const model = view("caveman", { runs: { state: "ready", value: [completed, working] } });
    const delegated = model.sections.find((section) => section.id === "subagents")!;
    expect(delegated.title).toBe("Agents");
    expect(delegated.rows.map((row) => `${row.label} ${row.detail}`)).toEqual(["Coding task working"]);
    expect(delegated.history).toBeUndefined();
    expect(JSON.stringify(model)).not.toContain("CODING 1");
  });

  test("Caveman's live panel is not occupied once everything is resolved", () => {
    expect(ids("caveman", { runs: { state: "ready", value: [completed] } })).toEqual(["sources"]);
  });

  test("Agentic and Code lead with live work and keep history discoverable", () => {
    for (const mode of ["agentic", "code"] as const) {
      const subagents = view(mode, { runs: { state: "ready", value: [completed, working, review] } })
        .sections.find((section) => section.id === "subagents")!;
      expect(subagents.rows.map((row) => row.id)).toEqual(["live", "review"]);
      expect(subagents.history?.map((row) => row.id)).toEqual(["done"]);
      expect(subagents.summary).toBeUndefined();
      expect(subagents.attention).toBe("action_required");
    }
  });

  test("a discarded initialization failure is completed history, not unavailable status", () => {
    const projected = (kind: "initialization_discarded" | "workspace_unavailable") => toWorkspaceRunInput({
      sessionId: "empty-init",
      run: { displayName: "CODING 4", status: "completed", detail: {
        workspace: { kind }, result: { state: "no_result_yet" },
      } },
    } as Parameters<typeof toWorkspaceRunInput>[0]);
    const discarded = projected("initialization_discarded");
    expect(classifyRun(discarded)).toMatchObject({ lifecycle: "historical", attention: "normal", operational: "completed" });
    expect(classifyRun(projected("workspace_unavailable"))).toMatchObject({ lifecycle: "actionable", attention: "error" });
    expect(workspaceToggleAttention({ runs: [discarded], tasks: [], pendingFiles: 0 })).toBe("normal");
  });

  test("conflict, fallout, failed cleanup, unresolved failure and unavailable truth are actionable in every mode", () => {
    const broken = [
      run({ id: "c", status: "completed", integrationState: "conflict" }),
      run({ id: "f", status: "completed", falloutUnresolved: true }),
      run({ id: "k", status: "completed", cleanupFailed: true }),
      run({ id: "x", status: "failed", sourceDisposition: "pending_private_integration" }),
      run({ id: "u", status: "completed", truthUnavailable: true }),
    ];
    for (const entry of broken) expect(classifyRun(entry)).toMatchObject({ lifecycle: "actionable", attention: "error" });
    for (const mode of ["caveman", "agentic", "code"] as const) {
      const overrides = { runs: { state: "ready" as const, value: broken } };
      const agents = view(mode, overrides).sections.find((section) => section.id === "subagents")!;
      expect(agents.rows).toHaveLength(3);
      expect(agents.attention).toBe("error");
      expect(agents.expandable).toEqual({ expanded: false, hiddenCount: 2 });
      const expanded = view(mode, { ...overrides, expandedSections: { subagents: true } })
        .sections.find((section) => section.id === "subagents")!;
      expect(expanded.rows).toHaveLength(5);
    }
  });

  test("a failed run becomes history once its result is discarded", () => {
    expect(classifyRun(run({ id: "x", status: "failed", resultState: "discarded" })).lifecycle).toBe("historical");
  });

  test("a failed run without work left to review decays to history rather than pinning attention", () => {
    expect(classifyRun(run({ id: "x", status: "failed" }))).toMatchObject({ lifecycle: "historical", attention: "normal" });
    expect(classifyRun(run({ id: "x", status: "failed", sourceDisposition: "already_in_effective_workspace" })))
      .toMatchObject({ lifecycle: "historical", attention: "normal" });
  });

  test("a stopped run with unreviewed private changes still needs a decision", () => {
    expect(classifyRun(run({ id: "s", status: "stopped", sourceDisposition: "pending_private_integration", resultState: "ready_for_review" })))
      .toMatchObject({ lifecycle: "actionable", attention: "action_required" });
    expect(classifyRun(run({ id: "s", status: "stopped" }))).toMatchObject({ lifecycle: "historical", attention: "normal" });
  });

  test("the closed Workspace toggle's dot signals attention, never mere content", () => {
    const attention = (overrides: { runs?: WorkspaceRunInput[]; tasks?: PlanTask[]; pendingFiles?: number }) =>
      workspaceToggleAttention({
        runs: overrides.runs ?? [],
        tasks: overrides.tasks ?? [],
        pendingFiles: overrides.pendingFiles ?? 0,
      });
    expect(attention({
      runs: [run({ id: "x", status: "failed" }), run({ id: "d", status: "completed", resultState: "accepted" })],
      tasks: [{ id: "t1", label: "Task 1", status: "done" }],
    })).toBe("normal");
    expect(attention({ runs: [run({ id: "r", status: "ready_for_review" })] })).toBe("action_required");
    expect(attention({ runs: [run({ id: "s", status: "stopped", sourceDisposition: "pending_private_integration", resultState: "ready_for_review" })] }))
      .toBe("action_required");
    expect(attention({ tasks: [{ id: "t1", label: "Task 1", status: "blocked" }] })).toBe("action_required");
    expect(attention({ pendingFiles: 2 })).toBe("action_required");
    expect(attention({ runs: [run({ id: "c", status: "completed", integrationState: "conflict" })] })).toBe("error");
    expect(attention({ runs: [run({ id: "x", status: "failed", sourceDisposition: "pending_private_integration" })] })).toBe("error");
  });

  test("significant multi-agent work offers the automation view without switching", () => {
    const model = view("caveman", {
      runs: { state: "ready", value: [run({ id: "a" }), run({ id: "b", displayName: "CODING 2" }), run({ id: "c", displayName: "RESEARCH 1", status: "waiting_capacity" })] },
    });
    expect(model.escalation).toEqual({ activeRuns: 3, label: "3 delegated tasks are working on this project", actionLabel: "View automation" });
    expect(view("agentic", { runs: { state: "ready", value: [run({ id: "a" }), run({ id: "b" })] } }).escalation).toBeNull();
  });
});

describe("Progress exists only for a real structured task list (§4.7)", () => {
  const tasks = (statuses: string[]): PlanTask[] => statuses.map((status, index) => ({ id: `t${index + 1}`, label: `Task ${index + 1}`, status }));

  test("no tasks, no Progress — never a run count dressed up as progress", () => {
    for (const mode of ["caveman", "agentic", "code"] as const) {
      expect(ids(mode, { runs: { state: "ready", value: [run({ id: "a" }), run({ id: "b", status: "completed" })] } })).not.toContain("progress");
      expect(ids(mode, { plan: { tasks: [], currentTaskId: null } })).not.toContain("progress");
    }
  });

  test("a short plan that has not started shows every task", () => {
    expect(planProgressWindow(tasks(["in_progress", "pending", "pending"]), "t1", false).visible.map((task) => task.id)).toEqual(["t1", "t2", "t3"]);
  });

  test("a finished task falls off the top even in a short plan", () => {
    const window = planProgressWindow(tasks(["done", "in_progress", "pending"]), "t2", false);
    expect(window.visible.map((task) => task.id)).toEqual(["t2", "t3"]);
    expect(window.completed).toBe(1);
  });

  test("a short hidden completed prefix is expandable through the legacy Progress toggle", () => {
    const list = tasks(["done", "done", "in_progress"]);
    const compact = view("agentic", {
      plan: { tasks: list, currentTaskId: "t3" },
      progressExpanded: false,
      expandedSections: { progress: true },
    }).sections[0];
    expect(compact.rows.map((row) => row.id)).toEqual(["progress:completed", "task:t3"]);
    expect(compact.expandable).toEqual({ expanded: false, hiddenCount: 2 });

    const expanded = view("agentic", {
      plan: { tasks: list, currentTaskId: "t3" },
      progressExpanded: true,
      expandedSections: { progress: false },
    }).sections[0];
    expect(expanded.rows.map((row) => row.id)).toEqual(["task:t1", "task:t2", "task:t3"]);
    expect(expanded.expandable).toEqual({ expanded: true, hiddenCount: 0 });
  });

  test("the compact window is four rows starting at the current task, and rolls as work advances", () => {
    const ten = tasks(["in_progress", "pending", "pending", "pending", "pending", "pending", "pending", "pending", "pending", "pending"]);
    expect(planProgressWindow(ten, "t1", false).visible.map((task) => task.id)).toEqual(["t1", "t2", "t3", "t4"]);
    const advanced = ten.map((task, index) => ({ ...task, status: index === 0 ? "done" : index === 1 ? "in_progress" : "pending" }));
    const window = planProgressWindow(advanced, "t2", false);
    expect(window.visible.map((task) => task.id)).toEqual(["t2", "t3", "t4", "t5"]);
    expect(window.completed).toBe(1);
    expect(window.hiddenCount).toBe(6);
  });

  test("without a current id the window starts at the first in-progress, then the first unfinished task", () => {
    const seven = (statuses: string[]) => tasks([...statuses, "pending", "pending", "pending"]);
    expect(planProgressWindow(seven(["done", "done", "pending", "in_progress"]), null, false).visible[0].id).toBe("t4");
    expect(planProgressWindow(seven(["done", "done", "pending", "pending"]), null, false).visible[0].id).toBe("t3");
  });

  test("near the end the current task still leads; finished work is never backfilled above it", () => {
    const ten = tasks([...Array(8).fill("done"), "in_progress", "pending"]);
    const window = planProgressWindow(ten, "t9", false);
    expect(window.visible.map((task) => task.id)).toEqual(["t9", "t10"]);
    expect(window.completed).toBe(8);
    const last = planProgressWindow(tasks([...Array(9).fill("done"), "in_progress"]), "t10", false);
    expect(last.visible.map((task) => task.id)).toEqual(["t10"]);
  });

  test("a blocked or failed current task stays visible and truthful", () => {
    const model = view("caveman", { plan: { tasks: tasks(["done", "error", "pending", "pending", "pending", "pending"]), currentTaskId: "t2" } });
    const progress = model.sections[0];
    expect(progress.rows[0]).toMatchObject({ id: "progress:completed", label: "1 completed" });
    expect(progress.rows.find((row) => row.id === "task:t2")).toMatchObject({ tone: "error", attention: "error" });
    expect(progress.attention).toBe("error");
  });

  test("a finished plan shows its last four tasks and a truthful count", () => {
    const window = planProgressWindow(tasks(Array(10).fill("done")), "t10", false);
    expect(window.visible.map((task) => task.id)).toEqual(["t7", "t8", "t9", "t10"]);
    expect(window.completed).toBe(10);
    expect(window.complete).toBe(true);
    const progress = view("agentic", { plan: { tasks: tasks(Array(10).fill("done")), currentTaskId: "t10" } }).sections[0];
    expect(progress.rows[0]).toMatchObject({ id: "progress:completed", label: "6 completed" });
    expect(progress.expandable).toEqual({ expanded: false, hiddenCount: 6 });
  });

  test("expanded shows the whole list in plan order", () => {
    const list = tasks(["done", "in_progress", "pending", "pending", "pending", "pending"]);
    const model = view("agentic", { plan: { tasks: list, currentTaskId: "t2" }, progressExpanded: true });
    // Expanded, the list itself is the record — no separate completed line.
    expect(model.sections[0].rows.map((row) => row.id)).toEqual(list.map((task) => `task:${task.id}`));
    expect(model.sections[0].expandable).toEqual({ expanded: true, hiddenCount: 0 });
    expect(model.sections[0].summary).toBe("1/6");
  });

  test("Progress leads in Office and in both Coding modes", () => {
    const withPlan = { plan: { tasks: tasks(["in_progress"]), currentTaskId: "t1" }, runs: { state: "ready" as const, value: [run({ id: "a" })] } };
    expect(ids("caveman", withPlan)).toEqual(["progress", "subagents", "sources"]);
    expect(ids("agentic", withPlan)).toEqual(["progress", "subagents", "sources"]);
    expect(ids("code", withPlan)).toEqual(["progress", "subagents", "sources"]);
  });
});

describe("Office/Coding interface, sources, outputs and menu", () => {
  test("Agentic and Code show changes; only Code promotes Git tools and Office omits normal Git bookkeeping", () => {
    const edits = { pendingFiles: 1, appliedFiles: 2, added: 147, removed: 44 };
    const input = { project, workspace: direct, edits };
    const agentic = view("agentic", input);
    const code = view("code", input);
    const caveman = view("caveman", input);
    expect(agentic.sections.map((section) => section.id)).not.toContain("git");
    expect(code.sections.map((section) => section.id)).toContain("git");
    expect(agentic.sections[0]?.title).toBe("Changes");
    expect(agentic.sections[0]?.summary).toBeUndefined();
    expect(agentic.sections[0]?.rows.map((row) => row.label)).toEqual([
      "1 proposal ready to review",
    ]);
    expect(code.sections.find((section) => section.id === "changes")).toEqual(agentic.sections[0]);
    expect(caveman.sections[0]?.title).toBe("Changes");
    expect(caveman.sections[0]?.summary).toBeUndefined();
    expect(caveman.sections[0]?.rows.map((row) => row.label)).toEqual(["Changes ready to review"]);
  });

  test("placement is not rendered as a giant project header; actionable finalization remains", () => {
    const privateMain = view("code", {
      project,
      workspace: {
        state: "ready",
        value: {
          placement: "isolated",
          finalization: { state: "ready", canIntegrate: true, conflictPaths: [], blockers: [] },
        },
      },
      git: { state: "ready", value: { changedFiles: 1 } },
    });
    expect(privateMain.sections.slice(0, 2).map((section) => section.id)).toEqual(["git", "changes"]);
    expect(privateMain.sections[0]?.title).toBe("Git tools");
    expect(privateMain.sections[1]?.rows.map((row) => row.label)).toContain("Ready to apply to project");
    expect(JSON.stringify(privateMain)).not.toMatch(/Takeover workspace|Private Main workspace|\b[RMW]\b/);
  });

  test("outputs appear only when something was produced, and open in Artifacts", () => {
    const outputs = view("caveman", { outputs: [{ key: "file:E:/p/report.md", label: "report.md" }] }).sections;
    expect(outputs).toEqual([{
      id: "outputs",
      title: "Outputs",
      attention: "normal",
      defaultOpen: true,
      rows: [{ id: "file:E:/p/report.md", label: "report.md", attention: "normal", action: { kind: "open_output", key: "file:E:/p/report.md" } }],
      summary: undefined,
    }, {
      id: "sources",
      title: "Sources",
      attention: "normal",
      defaultOpen: false,
      rows: [],
      summary: undefined,
    }]);
  });

  test("Code's Git section shows current diff stats, the supplied branch label, and Git tools", () => {
    const model = view("code", {
      project: { label: "project", branch: "(detached at abc123)" },
      workspace: direct,
      git: { state: "ready", value: { changedFiles: 2 } },
      liveDiff: { state: "ready", value: { added: 12, removed: 4 } },
    });
    expect(model.sections.map((section) => section.id)).toEqual(["git", "sources"]);
    expect(model.sections[0]).toMatchObject({
      title: "Git tools",
      rows: [
        { id: "git:changes", label: "Changes", action: { kind: "open_diff" }, stats: { added: 12, removed: 4 } },
        { id: "git:branch", label: "(detached at abc123)", action: { kind: "open_branch" } },
        { id: "git:action", label: "Commit / Push / PR", action: { kind: "open_git" } },
      ],
    });
  });

  test("missing or unavailable live diff stays explicit and never falls back to edit history", () => {
    const missing = view("code", {
      project,
      workspace: direct,
      edits: { pendingFiles: 0, appliedFiles: 8, added: 120, removed: 45 },
    });
    const missingChanges = missing.sections.find((section) => section.id === "git")?.rows[0];
    expect(missingChanges).toMatchObject({ id: "git:changes", label: "Loading changes…" });
    expect(missingChanges?.stats).toBeUndefined();
    expect(missing.sections.find((section) => section.id === "changes")).toBeUndefined();

    const unavailable = view("code", {
      project,
      workspace: direct,
      liveDiff: { state: "unavailable", value: null },
    }).sections.find((section) => section.id === "git");
    expect(unavailable?.rows[0]).toMatchObject({ id: "git:changes", label: "Changes unavailable", attention: "error" });
  });

  test("Agentic gets a simple Changes row only for actual Git changes", () => {
    const model = view("agentic", {
      project,
      workspace: direct,
      git: { state: "ready", value: { changedFiles: 2 } },
    });
    expect(model.sections.map((section) => section.id)).not.toContain("git");
    expect(model.sections.find((section) => section.id === "changes")?.rows).toEqual([
      { id: "main:changes", label: "Changes", attention: "normal", action: { kind: "open_diff" } },
    ]);
    expect(JSON.stringify(model)).not.toContain("Live Diff");
  });

  test("Sources show three compact rows until expanded, with details and count kept out of overview", () => {
    const sources = [
      { id: "s1", label: "E:\\repo\\src\\one.ts", detail: "lines 1-4", kind: "citation" as const, openable: true },
      { id: "s2", label: "https://www.example.org/a/b", detail: "lines 8-9", kind: "citation" as const, openable: true },
      { id: "s3", label: "three.txt", detail: "citation note", kind: "citation" as const, openable: true },
      { id: "s4", label: "four.txt", detail: "detail 4", kind: "citation" as const, openable: true },
      { id: "s5", label: "five.txt", detail: "detail 5", kind: "citation" as const, openable: true },
      { id: "s6", label: "six.txt", detail: "detail 6", kind: "citation" as const, openable: true },
      { id: "s7", label: "seven.txt", detail: "detail 7", kind: "citation" as const, openable: true },
    ];
    const overview = view("agentic", { sources: { state: "ready", value: sources } }).sections.find((section) => section.id === "sources")!;
    expect(overview.rows.map((row) => row.label)).toEqual(["one.ts", "example.org", "three.txt"]);
    expect(overview.rows.every((row) => row.detail === undefined)).toBe(true);
    expect(overview.summary).toBeUndefined();
    expect(overview.defaultOpen).toBe(true);
    expect(overview.expandable).toEqual({ expanded: false, hiddenCount: 4 });

    const expanded = view("agentic", {
      sources: { state: "ready", value: sources },
      expandedSections: { sources: true },
    }).sections.find((section) => section.id === "sources")!;
    expect(expanded.rows.map((row) => row.label)).toEqual(sources.map((source) => source.label));
    expect(expanded.rows[0]?.detail).toBe("lines 1-4");
    expect(expanded.expandable).toEqual({ expanded: true, hiddenCount: 0 });
  });

  test("provider Sources group in overview while expanded Sources retain every file and range", () => {
    const citations = [
      { sourceId: "serena1", label: "src/serena/one.rs", sourcePath: "src/serena/one.rs", lineStart: 1, lineEnd: 2, toolName: "mcp__serena__read_file" },
      { sourceId: "serena2", label: "src/serena/two.rs", sourcePath: "src/serena/two.rs", lineStart: 3, lineEnd: 4, toolName: "serena_find_symbol" },
      { sourceId: "serena3", label: "src/serena/three.rs", sourcePath: "src/serena/three.rs", lineStart: 5, lineEnd: 6, toolName: "Serena.references" },
      { sourceId: "serena4", label: "src/serena/four.rs", sourcePath: "src/serena/four.rs", lineStart: 7, lineEnd: 8, toolName: "serena_read" },
      { sourceId: "web1", label: "Search result one", sourceUrl: "https://example.org/one", toolName: "web_search" },
      { sourceId: "web2", label: "Search result two", sourceUrl: "https://example.org/two", toolName: "search_query" },
      { sourceId: "web3", label: "Search result three", sourceUrl: "https://example.org/three", toolName: "web__run" },
      { sourceId: "web4", label: "Search result four", sourceUrl: "https://example.org/four", toolName: "web.run" },
      { sourceId: "code", label: "src/components/WorkspaceCard.tsx", sourcePath: "src/components/WorkspaceCard.tsx", lineStart: 9, lineEnd: 12, toolName: "rg" },
    ];
    const sources = projectSources(citations);
    expect(sources.map((source) => source.overviewLabel)).toEqual([
      "Serena", "Serena", "Serena", "Serena",
      "Web search", "Web search", "Web search", "Web search",
      undefined,
    ]);

    const overview = view("agentic", { sources: { state: "ready", value: sources } })
      .sections.find((section) => section.id === "sources")!;
    expect(overview.rows.map((row) => row.label)).toEqual(["Serena", "Web search", "WorkspaceCard.tsx"]);
    expect(overview.rows.map((row) => row.action)).toEqual([
      { kind: "expand_sources" },
      { kind: "expand_sources" },
      { kind: "open_source", sourceId: "code" },
    ]);
    expect(overview.expandable).toEqual({ expanded: false, hiddenCount: 6 });

    const expanded = view("agentic", {
      sources: { state: "ready", value: sources },
      expandedSections: { sources: true },
    }).sections.find((section) => section.id === "sources")!;
    expect(expanded.rows.map((row) => row.label)).toEqual([
      "src/serena/one.rs", "src/serena/two.rs", "src/serena/three.rs", "src/serena/four.rs",
      "https://example.org/one", "https://example.org/two", "https://example.org/three", "https://example.org/four",
      "src/components/WorkspaceCard.tsx",
    ]);
    expect(expanded.rows.slice(0, 4).map((row) => row.detail)).toEqual([
      "lines 1-2", "lines 3-4", "lines 5-6", "lines 7-8",
    ]);
    expect(expanded.expandable).toEqual({ expanded: true, hiddenCount: 0 });
  });

  test("an expanded Sources control remains reversible after its rows shrink", () => {
    const providers = [
      { id: "s1", label: "src/serena/one.rs", kind: "citation" as const, overviewLabel: "Serena", openable: true },
      { id: "s2", label: "src/serena/two.rs", kind: "citation" as const, overviewLabel: "Serena", openable: true },
      { id: "w1", label: "https://example.org/one", kind: "citation" as const, overviewLabel: "Web search", openable: true },
      { id: "w2", label: "https://example.org/two", kind: "citation" as const, overviewLabel: "Web search", openable: true },
    ];
    const compact = view("agentic", { sources: { state: "ready", value: providers } })
      .sections.find((section) => section.id === "sources")!;
    expect(compact.rows.map((row) => row.label)).toEqual(["Serena", "Web search"]);
    expect(compact.expandable).toEqual({ expanded: false, hiddenCount: 2 });

    const expandedProviders = view("agentic", {
      sources: { state: "ready", value: providers }, expandedSections: { sources: true },
    }).sections.find((section) => section.id === "sources")!;
    expect(expandedProviders.expandable).toEqual({ expanded: true, hiddenCount: 0 });

    const oneFile = [{
      id: "current", label: "src/current.ts", detail: "lines 2-3", kind: "citation" as const, openable: true,
    }];
    const shrunk = view("agentic", {
      sources: { state: "ready", value: oneFile }, expandedSections: { sources: true },
    }).sections.find((section) => section.id === "sources")!;
    expect(shrunk.rows[0]).toMatchObject({ label: "src/current.ts", detail: "lines 2-3" });
    expect(shrunk.expandable).toEqual({ expanded: true, hiddenCount: 0 });

    const restored = view("agentic", {
      sources: { state: "ready", value: oneFile }, expandedSections: { sources: false },
    }).sections.find((section) => section.id === "sources")!;
    expect(restored.rows[0]?.label).toBe("current.ts");
    expect(restored.rows[0]?.detail).toBeUndefined();
    expect(restored.expandable).toBeUndefined();
  });

  test("a single provider row does not claim there are more rows merely because provenance is compacted", () => {
    const sources = projectSources([
      { sourceId: "s1", label: "src/knowledge.rs:10-12", sourcePath: "src/knowledge.rs", lineStart: 10, lineEnd: 12, toolName: "serena_find_symbol" },
      { sourceId: "s2", label: "src/knowledge.rs:40-44", sourcePath: "src/knowledge.rs", lineStart: 40, lineEnd: 44, toolName: "serena_find_referencing_symbols" },
    ]);
    expect(sources).toHaveLength(1);
    expect(sources[0]).toMatchObject({ label: "src/knowledge.rs", detail: "2 cited ranges", overviewLabel: "Serena" });

    const overview = view("agentic", { sources: { state: "ready", value: sources } })
      .sections.find((section) => section.id === "sources")!;
    expect(overview.rows.map((row) => row.label)).toEqual(["Serena"]);
    expect(overview.rows[0]?.detail).toBeUndefined();
    expect(overview.expandable).toBeUndefined();
  });

  test("source stale status remains visible after the three-row overview cap", () => {
    const sources = Array.from({ length: 5 }, (_, index) => ({
      id: `s${index + 1}`, label: `source-${index + 1}.ts`, kind: "citation" as const, openable: true,
    }));
    const section = view("agentic", { sources: { state: "stale", value: sources } })
      .sections.find((entry) => entry.id === "sources")!;
    expect(section.rows.map((row) => row.id)).toEqual(["s1", "s2", "s3", "sources:stale"]);
    expect(section.expandable).toEqual({ expanded: false, hiddenCount: 2 });
  });

  test("Outputs expose three rows with an expandable remainder", () => {
    const outputs = Array.from({ length: 5 }, (_, index) => ({ key: `k${index + 1}`, label: `file-${index + 1}.txt` }));
    const overview = view("agentic", { outputs }).sections.find((section) => section.id === "outputs")!;
    expect(overview.rows.map((row) => row.id)).toEqual(["k1", "k2", "k3"]);
    expect(overview.summary).toBeUndefined();
    expect(overview.expandable).toEqual({ expanded: false, hiddenCount: 2 });
    const expanded = view("agentic", { outputs, expandedSections: { outputs: true } })
      .sections.find((section) => section.id === "outputs")!;
    expect(expanded.rows.map((row) => row.id)).toEqual(["k1", "k2", "k3", "k4", "k5"]);
    expect(expanded.summary).toBeUndefined();
    expect(expanded.expandable).toEqual({ expanded: true, hiddenCount: 0 });
  });

  test("Changes cap live rows while keeping attention from hidden rows", () => {
    const runs = [
      run({ id: "r1", status: "ready_for_review", sourceDisposition: "pending_private_integration", resultState: "ready_for_review" }),
      run({ id: "r2", status: "ready_for_review", sourceDisposition: "pending_private_integration", resultState: "ready_for_review" }),
      run({ id: "r3", status: "ready_for_review", sourceDisposition: "pending_private_integration", resultState: "ready_for_review" }),
      run({ id: "r4", status: "completed", integrationState: "conflict" }),
      run({ id: "r5", status: "completed", integrationState: "conflict" }),
    ];
    const overview = view("agentic", { runs: { state: "ready", value: runs } })
      .sections.find((section) => section.id === "changes")!;
    expect(overview.rows.map((row) => row.id)).toEqual(["run:r1:review", "run:r2:review", "run:r3:review"]);
    expect(overview.attention).toBe("error");
    expect(overview.expandable).toEqual({ expanded: false, hiddenCount: 2 });
    const expanded = view("agentic", {
      runs: { state: "ready", value: runs }, expandedSections: { changes: true },
    }).sections.find((section) => section.id === "changes")!;
    expect(expanded.rows.map((row) => row.id)).toHaveLength(5);
    expect(expanded.expandable).toEqual({ expanded: true, hiddenCount: 0 });
  });

  test("Agents cap live rows but retain hidden attention and operational history", () => {
    const runs = [
      run({ id: "r1", status: "working" }),
      run({ id: "r2", status: "working" }),
      run({ id: "r3", status: "working" }),
      run({ id: "r4", status: "failed", sourceDisposition: "pending_private_integration" }),
      run({ id: "r5", status: "ready_for_review" }),
      run({ id: "history", status: "completed", resultState: "accepted" }),
    ];
    const overview = view("code", { runs: { state: "ready", value: runs } })
      .sections.find((section) => section.id === "subagents")!;
    expect(overview.rows.map((row) => row.id)).toEqual(["r1", "r2", "r3"]);
    expect(overview.attention).toBe("error");
    expect(overview.expandable).toEqual({ expanded: false, hiddenCount: 2 });
    expect(overview.history?.map((row) => row.id)).toEqual(["history"]);
    expect(overview.summary).toBeUndefined();
    const expanded = view("code", {
      runs: { state: "ready", value: runs }, expandedSections: { subagents: true },
    }).sections.find((section) => section.id === "subagents")!;
    expect(expanded.rows.map((row) => row.id)).toEqual(["r1", "r2", "r3", "r4", "r5"]);
  });

  test("citations stay in Sources while real attachments and captures project as Inputs", () => {
    expect(projectSources(
      [{ sourceId: "c1", label: "Web search: tauri" }, { sourceId: "c1", label: "dup" }],
    )).toEqual([
      { id: "c1", label: "Web search: tauri", kind: "citation", openable: true },
    ]);
    expect(projectInputs([
      { inputId: "i1", kind: "document", content: "…", filename: "requirements.pdf" },
      { inputId: "i2", kind: "document", content: "pasted text", filename: null },
      { inputId: "i3", kind: "image", content: "…", filename: null },
      { inputId: "i4", kind: "document", content: "[ATTACHED FOLDER]", filename: "docs/" },
    ])).toEqual([
      { id: "i1", label: "requirements.pdf", kind: "document" },
      { id: "i3", label: "Pasted image", kind: "image" },
      { id: "i4", label: "docs/", kind: "folder" },
    ]);
  });

  test("Inputs are their own bounded optional section", () => {
    const inputs = Array.from({ length: 5 }, (_, index) => ({
      id: `i${index + 1}`,
      label: `input-${index + 1}.pdf`,
      kind: "document" as const,
    }));
    const overview = view("caveman", { inputs }).sections.find((section) => section.id === "inputs")!;
    expect(overview.rows.map((row) => row.id)).toEqual(["i1", "i2", "i3"]);
    expect(overview.expandable).toEqual({ expanded: false, hiddenCount: 2 });
    const expanded = view("caveman", { inputs, expandedSections: { inputs: true } })
      .sections.find((section) => section.id === "inputs")!;
    expect(expanded.rows).toHaveLength(5);
    expect(expanded.expandable).toEqual({ expanded: true, hiddenCount: 0 });
  });

  test("citation ranges collapse to one source file instead of inflating the source count", () => {
    expect(projectSources([
        { sourceId: "c1", label: "knowledge.rs:490-505" },
        { sourceId: "c2", label: "knowledge.rs:588-613" },
        { sourceId: "c3", label: "knowledge.rs:490-505" },
        { sourceId: "c4", label: "bootstrap.rs:125-140" },
      ])).toEqual([
      { id: "c1", label: "knowledge.rs", detail: "2 cited ranges", kind: "citation", openable: true },
      { id: "c4", label: "bootstrap.rs", detail: "lines 125-140", kind: "citation", openable: true },
    ]);
  });

  test("the menu offers every surface; Agentic and Code use the same Coding order", () => {
    const sets = (["caveman", "agentic", "code"] as const).map((mode) =>
      workspaceMenuActions(modeExperiencePolicy(mode), true).map((action) => action.id).sort());
    expect(sets[0]).toEqual(sets[1]);
    expect(sets[1]).toEqual(sets[2]);
    expect(workspaceMenuActions(modeExperiencePolicy("agentic"), true))
      .toEqual(workspaceMenuActions(modeExperiencePolicy("code"), true));
    expect(workspaceMenuActions(modeExperiencePolicy("code"), true)[0].label).toBe("Code");
    expect(workspaceMenuActions(modeExperiencePolicy("code"), true).map((action) => action.id))
      .not.toContain("backgroundTasks");
    expect(workspaceMenuActions(modeExperiencePolicy("caveman"), false).map((action) => action.id)).not.toContain("projectRoot");
  });

  test("worker names humanise by soul", () => {
    expect(humanRunLabel("RESEARCH 3")).toBe("Research task");
    expect(humanRunLabel("GENERALIST 1")).toBe("General task");
    expect(humanRunLabel("something odd!")).toBe("Delegated task");
  });
});

describe("the same state, three presentations", () => {
  test("re-projecting under another mode never mutates the input", () => {
    const state = idle("caveman", {
      project,
      workspace: direct,
      runs: { state: "ready", value: [run({ id: "a" })] },
      git: { state: "ready", value: { changedFiles: 7 } },
      outputs: [{ key: "k", label: "report.md" }],
    });
    const frozen = JSON.stringify(state);
    for (const mode of ["caveman", "agentic", "code", "caveman"] as const) projectWorkspacePanel(state, modeExperiencePolicy(mode));
    expect(JSON.stringify(state)).toBe(frozen);
  });
});

describe("evidence disposition comes from run truth", () => {
  test("pending, applied and conflict are distinct; unknown stays unknown", () => {
    expect(evidenceDisposition(run({ id: "a", status: "ready_for_review", sourceDisposition: "pending_private_integration", resultState: "ready_for_review" }))).toBe("pending_review");
    expect(evidenceDisposition(run({ id: "b", status: "completed", sourceDisposition: "pending_private_integration", resultState: "accepted", integrationState: "integrated" }))).toBe("applied");
    expect(evidenceDisposition(run({ id: "c", status: "ready_for_review", sourceDisposition: "already_in_effective_workspace" }))).toBe("applied");
    expect(evidenceDisposition(run({ id: "d", status: "completed", integrationState: "conflict" }))).toBe("conflict");
    expect(evidenceDisposition(run({ id: "e", status: "working" }))).toBeNull();
    expect(evidenceDisposition(null)).toBeNull();
  });
});
