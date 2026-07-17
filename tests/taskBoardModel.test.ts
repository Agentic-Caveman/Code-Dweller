import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import {
  isTerminalTaskStatus,
  repairReplacedStaleCard,
  taskCardControls,
  taskReviewDetails,
  taskStatusMeta,
  taskStatusOrder,
  type PlanningRepairOutcome,
} from "../src/components/taskBoardModel";
import type { TaskBoardTask, TaskStatus } from "../src/ipc/taskBoard";

const ALL_STATUSES: TaskStatus[] = [
  "queued",
  "active",
  "needs_planning_review",
  "pending_agent_review",
  "failed_pending_review",
  "awaiting_user_review",
  "pending_user_review",
  "blocked_pending_external_read_grant",
  "completed",
  "failed",
  "cancelled",
];

describe("taskStatusMeta", () => {
  test("every task state maps to a state-shaped icon (not color only)", () => {
    for (const status of ALL_STATUSES) {
      const meta = taskStatusMeta[status];
      expect(meta).toBeDefined();
      expect(typeof meta.icon).not.toBe("undefined");
      expect(meta.label.length).toBeGreaterThan(0);
    }
  });

  test("every task state maps to a full-card tone class", () => {
    for (const status of ALL_STATUSES) {
      expect(taskStatusMeta[status].cardClass).toMatch(/border-/);
      expect(taskStatusMeta[status].cardClass).toMatch(/bg-/);
    }
  });

  test("distinct states use distinct icons for the key groups", () => {
    const icons = new Set(
      ["queued", "active", "failed", "pending_agent_review", "pending_user_review", "completed", "cancelled"].map(
        (status) => taskStatusMeta[status as TaskStatus].icon,
      ),
    );
    expect(icons.size).toBe(7);
  });

  test("severe red tone is reserved for failure/blocking states", () => {
    for (const status of ALL_STATUSES) {
      const severe = taskStatusMeta[status].cardClass.includes("217,85,85");
      const isFailureState =
        status === "failed" ||
        status === "failed_pending_review" ||
        status === "awaiting_user_review";
      expect(severe).toBe(isFailureState);
    }
  });

  test("ordering and terminal classification stay stable", () => {
    expect(taskStatusOrder("active")).toBeLessThan(taskStatusOrder("queued"));
    expect(isTerminalTaskStatus("completed")).toBe(true);
    expect(isTerminalTaskStatus("queued")).toBe(false);
  });
});

describe("taskCardControls", () => {
  test("live/queued work exposes cancel, never verify/archive", () => {
    for (const status of ["queued", "active"] as TaskStatus[]) {
      const controls = taskCardControls({ status });
      expect(controls.cancel).toBe(true);
      expect(controls.verify).toBe(false);
      expect(controls.archive).toBe(false);
    }
  });

  test("pending user review exposes verify and reject-with-notes", () => {
    const controls = taskCardControls({ status: "pending_user_review" });
    expect(controls.verify).toBe(true);
    expect(controls.rejectWithNotes).toBe(true);
    expect(controls.cancel).toBe(false);
  });

  test("agent-review state exposes details plus archive for stuck review artifacts", () => {
    const controls = taskCardControls({ status: "pending_agent_review" });
    expect(controls.verify).toBe(false);
    expect(controls.rejectWithNotes).toBe(false);
    expect(controls.retryFailure).toBe(false);
    expect(controls.acceptPartialFailure).toBe(false);
    expect(controls.abandonFailure).toBe(false);
    expect(controls.insertPrerequisite).toBe(false);
    expect(controls.archive).toBe(true);
    expect(controls.details).toBe(true);
  });

  test("planning review exposes details plus safe archive so stale parse failures are removable", () => {
    const controls = taskCardControls({ status: "needs_planning_review" });
    expect(controls.verify).toBe(false);
    expect(controls.rejectWithNotes).toBe(false);
    expect(controls.retryFailure).toBe(false);
    expect(controls.acceptPartialFailure).toBe(false);
    expect(controls.abandonFailure).toBe(false);
    expect(controls.insertPrerequisite).toBe(false);
    expect(controls.repairPlan).toBe(false);
    expect(controls.archive).toBe(true);
    expect(controls.details).toBe(true);
  });

  test("planning review exposes repair only when parse context is preserved", () => {
    const controls = taskCardControls({
      status: "needs_planning_review",
      agentic: {
        planningRepairContext: {
          originalUserRequest: "Fix the app",
          rawResponse: '{ "phases": [] }',
          parseError: "missing field `fromPhase`",
          failedFieldPath: "phases[].tasks[].inputs[]",
          actionableSchemaCorrection: "Use file_read for repository files/manifests.",
        },
      },
    });
    expect(controls.repairPlan).toBe(true);
    expect(controls.archive).toBe(true);
  });

  test("failure triage is lane-owned: no user decisions while the lane is deciding (spec I1)", () => {
    const controls = taskCardControls({ status: "failed_pending_review" });
    expect(controls.retryFailure).toBe(false);
    expect(controls.acceptPartialFailure).toBe(false);
    expect(controls.abandonFailure).toBe(false);
    expect(controls.insertPrerequisite).toBe(false);
    expect(controls.verify).toBe(false);
    expect(controls.rejectWithNotes).toBe(false);
    expect(controls.archive).toBe(true);
  });

  test("awaiting user review exposes the real failure-lane decisions (spec I1)", () => {
    const controls = taskCardControls({ status: "awaiting_user_review" });
    expect(controls.retryFailure).toBe(true);
    expect(controls.acceptPartialFailure).toBe(true);
    expect(controls.abandonFailure).toBe(true);
    expect(controls.insertPrerequisite).toBe(true);
    expect(controls.verify).toBe(false);
    expect(controls.rejectWithNotes).toBe(false);
    expect(controls.archive).toBe(true);
  });

  test("terminal states expose safe archive only", () => {
    for (const status of ["completed", "failed", "cancelled"] as TaskStatus[]) {
      const controls = taskCardControls({ status });
      expect(controls.archive).toBe(true);
      expect(controls.cancel).toBe(false);
      expect(controls.verify).toBe(false);
    }
  });

  test("held external_read grant exposes grant/deny, not review or failure controls (WS5)", () => {
    const controls = taskCardControls({ status: "blocked_pending_external_read_grant" });
    expect(controls.grantExternalRead).toBe(true);
    expect(controls.denyExternalRead).toBe(true);
    expect(controls.repairPlan).toBe(false);
    // It is a waiting state — never a failure or review state.
    expect(controls.retryFailure).toBe(false);
    expect(controls.acceptPartialFailure).toBe(false);
    expect(controls.abandonFailure).toBe(false);
    expect(controls.verify).toBe(false);
    expect(controls.rejectWithNotes).toBe(false);
    expect(controls.cancel).toBe(false);
    expect(controls.archive).toBe(true);
    expect(controls.details).toBe(true);
  });

  test("non-held states never expose external_read grant/deny controls", () => {
    for (const status of [
      "queued",
      "active",
      "failed_pending_review",
      "pending_user_review",
      "completed",
    ] as TaskStatus[]) {
      const controls = taskCardControls({ status });
      expect(controls.grantExternalRead).toBe(false);
      expect(controls.denyExternalRead).toBe(false);
    }
  });

  test("AWAITING GRANT is a non-red waiting state, not failure review (WS5)", () => {
    const meta = taskStatusMeta.blocked_pending_external_read_grant;
    expect(meta.label).toBe("AWAITING GRANT");
    expect(meta.cardClass.includes("217,85,85")).toBe(false);
    expect(isTerminalTaskStatus("blocked_pending_external_read_grant")).toBe(false);
  });

  test("no pause control exists — backend has no pause command", () => {
    const controls = taskCardControls({ status: "active" }) as Record<string, unknown>;
    expect("pause" in controls).toBe(false);
  });
});

describe("failure lane decision wiring", () => {
  test("typed IPC wrapper and Zustand action call the backend decision command", () => {
    const ipcSource = readFileSync("src/ipc/taskBoard.ts", "utf-8");
    const storeSource = readFileSync("src/stores/taskBoardStore.ts", "utf-8");
    expect(ipcSource).toContain('failureDecision: "task_board_failure_decision"');
    expect(ipcSource).toContain("export function taskBoardFailureDecision");
    expect(storeSource).toContain("failureDecision:");
    expect(storeSource).toContain("taskBoardFailureDecision(taskId, decision)");
  });

  test("TaskBoardCard renders real failed_pending_review controls and required inputs", () => {
    const appSource = readFileSync("src/App.tsx", "utf-8");
    expect(appSource).toContain("data-task-failure-retry-button");
    expect(appSource).toContain("data-task-failure-accept-partial-button");
    expect(appSource).toContain("data-task-failure-abandon-button");
    expect(appSource).toContain("data-task-failure-insert-prerequisite-button");
    expect(appSource).toContain("data-task-failure-reason-input");
    expect(appSource).toContain("data-task-prerequisite-title-input");
    expect(appSource).toContain("data-task-prerequisite-criteria-input");
    expect(appSource).toContain("data-review-attempt-ledger");
    expect(appSource).toContain("failureDecision(task.taskId");
  });

  test("Planning Review repair control replans via CAVEMAN with the failure reason, then archives stale repair cards", () => {
    const appSource = readFileSync("src/App.tsx", "utf-8");
    expect(appSource).toContain("data-task-next-step");
    expect(appSource).toContain("Next: use Repair plan");
    expect(appSource).toContain("data-task-prompt");
    expect(appSource).toContain("max-h-[132px] overflow-y-auto overscroll-contain");
    expect(appSource).toContain("max-h-[260px] flex-col gap-2 overflow-y-auto overscroll-contain");
    expect(appSource).toContain("return createPortal(");
    expect(appSource).toContain("document.body");
    expect(appSource).toContain("data-task-planning-repair-button");
    expect(appSource).toContain("<span>Repair</span>");
    expect(appSource).toContain("function replayablePlanningRepairContext");
    expect(appSource).toContain("Original user request");
    expect(appSource).toContain("Raw failed planner response");
    expect(appSource).toContain("repairReplacedStaleCard(useTaskBoardStore.getState().tasks, task.taskId, response)");
    // Repair must go back through CAVEMAN planning — never a silent
    // deterministic re-intake of the failed raw response.
    expect(appSource).not.toContain("agenticPlanIntake({");
    expect(appSource).toContain("agenticPlanRequest({");
    expect(appSource).toContain("displayUserRequest: repairContext.originalUserRequest");
    expect(appSource).toContain("Repair and replan this malformed task-board plan.");
    expect(appSource).toContain("context.parseError");
    expect(appSource).toContain("context.actionableSchemaCorrection");
    expect(appSource).toContain("await removeTask(task.taskId)");
    expect(appSource).toContain("data-planning-repair-context");

    const plannerSource = readFileSync("src-tauri/src/agentic_planner.rs", "utf-8");
    const boardSource = readFileSync("src-tauri/src/task_board.rs", "utf-8");
    expect(plannerSource).toContain("pub display_user_request: Option<String>");
    expect(plannerSource).toContain("&display_user_request");
    expect(boardSource).toContain("parent.has_unread_activity = Some(true)");
    expect(boardSource).toContain("existing.has_unread_activity = Some(true)");
  });
});

function fullTask(): TaskBoardTask {
  return {
    id: "task-1",
    taskId: "task-1",
    description: "Render the html report",
    status: "pending_agent_review",
    created: "2026-06-10T00:00:00Z",
    source: "agentic-intake",
    completionCriteria: "Report exists and renders",
    agentSummary: "Wrote report.html",
    reviewerNotes: "Verify the chart section",
    error: null,
    lastEvidenceFingerprint: "abc123",
    rejectionHistory: [
      { rejectedAt: "2026-06-10T01:00:00Z", rejectedBy: "REVIEWER", reason: "Missing chart", summaryAtRejection: "" },
    ],
    agentic: {
      parentTaskId: "parent-1",
      phaseId: "phase_build",
      soulId: "CODING",
      reviewerVerdict: { decision: "reject", summary: "chart missing", findings: ["no chart svg"] },
      attemptLedger: [
        {
          at: "2026-06-10T01:00:00Z",
          actor: "REVIEWER",
          decision: "reject",
          summary: "chart missing",
          modelCalled: true,
          correctionPacket: {
            status: "revise",
            severity: "major",
            acceptedWork: ["report body is usable"],
            requiredDelta: ["add chart"],
            doNotRedo: ["do not rewrite report body"],
            nextWorkerInstruction: "Add only the missing chart.",
          },
          rejectionClass: "semantic_mismatch",
          targetedFiles: ["report.html"],
          requiredAction: "add_chart",
          deltaFingerprint: "delta-1",
        },
      ],
      expectedDeliverables: [{ id: "report_html", kind: "file", path: "the_cave/report.html", description: "" }],
      evidenceChecks: [{ id: "report_exists", description: "file exists", severity: "hard_blocker", satisfied: false }],
      blockedReason: null,
    },
    stateHistory: [],
  } as TaskBoardTask;
}

describe("taskReviewDetails", () => {
  test("surfaces verdict, notes, evidence, deliverables, and history when present", () => {
    const details = taskReviewDetails(fullTask());
    expect(details.completionCriteria).toBe("Report exists and renders");
    expect(details.agentSummary).toBe("Wrote report.html");
    expect(details.reviewVerdict).toBe("reject — chart missing");
    expect(details.reviewFindings).toEqual(["no chart svg"]);
    expect(details.reviewerNotes).toBe("Verify the chart section");
    expect(details.expectedDeliverables[0]).toEqual({ id: "report_html", kind: "file", path: "the_cave/report.html" });
    expect(details.evidenceChecks[0].satisfied).toBe(false);
    expect(details.rejectionHistory[0].reason).toBe("Missing chart");
    expect(details.lastEvidenceFingerprint).toBe("abc123");
    expect(details.soulId).toBe("CODING");
    expect(details.phaseId).toBe("phase_build");
    expect(details.attemptLedger[0].correctionPacket?.requiredDelta).toEqual(["add chart"]);
    expect(details.attemptLedger[0].deltaFingerprint).toBe("delta-1");
    expect(details.planningRepairContext).toBeNull();
  });

  test("missing data yields nulls/empties, never invented values", () => {
    const details = taskReviewDetails({
      id: "task-2",
      taskId: "task-2",
      description: "plain",
      status: "queued",
      created: "2026-06-10T00:00:00Z",
      source: "user-direct",
      stateHistory: [],
    } as TaskBoardTask);
    expect(details.completionCriteria).toBeNull();
    expect(details.reviewVerdict).toBeNull();
    expect(details.reviewFindings).toEqual([]);
    expect(details.expectedDeliverables).toEqual([]);
    expect(details.evidenceChecks).toEqual([]);
    expect(details.rejectionHistory).toEqual([]);
    expect(details.planningRepairContext).toBeNull();
  });

  test("surfaces planning parse repair context without inventing executable details", () => {
    const details = taskReviewDetails({
      id: "plan-review-1",
      taskId: "plan-review-1",
      description: "Fix live regression",
      status: "needs_planning_review",
      created: "2026-06-10T00:00:00Z",
      source: "agentic-intake",
      error: "plan parse failed: missing field `fromPhase`",
      agentic: {
        executable: false,
        blockedReason: "plan_parse_error",
        planningRepairContext: {
          originalUserRequest: "Fix live regression",
          rawResponse: '{ "kind": "dependency", "manifests": ["package.json"] }',
          parseError: "missing field `fromPhase`",
          failedFieldPath: "phases[].tasks[].inputs[]",
          actionableSchemaCorrection: "Use file_read for repository files/manifests.",
        },
      },
      stateHistory: [],
    } as TaskBoardTask);

    expect(details.planningRepairContext?.parseError).toContain("fromPhase");
    expect(details.planningRepairContext?.rawResponse).toContain("manifests");
    expect(details.planningRepairContext?.actionableSchemaCorrection).toContain("file_read");
    expect(details.expectedDeliverables).toEqual([]);
    expect(details.evidenceChecks).toEqual([]);
  });
});

describe("repairReplacedStaleCard", () => {
  const reviewCard = (taskId: string, description: string): TaskBoardTask =>
    ({
      id: taskId,
      taskId,
      description,
      status: "needs_planning_review",
      created: "2026-06-10T00:00:00Z",
      source: "agentic-intake",
      stateHistory: [],
    } as TaskBoardTask);

  const outcome = (
    kind: PlanningRepairOutcome["outcome"],
    parentTaskId: string | null,
  ): PlanningRepairOutcome => ({ outcome: kind, parentTaskId });

  test("created always replaces the stale card", () => {
    expect(repairReplacedStaleCard([], "stale-1", outcome("created", null))).toBe(true);
  });

  test("parse_failed removes the stale card once its replacement parent exists", () => {
    const tasks = [reviewCard("parent-99", "Fix live regression")];
    expect(repairReplacedStaleCard(tasks, "stale-1", outcome("parse_failed", "parent-99"))).toBe(true);
  });

  test("needs_planning_review (validation failure) also removes the stale card", () => {
    const tasks = [reviewCard("parent-99", "Fix live regression")];
    expect(
      repairReplacedStaleCard(tasks, "stale-1", outcome("needs_planning_review", "parent-99")),
    ).toBe(true);
  });

  test("no replacement when the parent id is not yet on the board", () => {
    expect(repairReplacedStaleCard([], "stale-1", outcome("parse_failed", "parent-99"))).toBe(false);
  });

  test("matches by id, never by description — identical request text does not cross-match", () => {
    // Two independent review cards with identical descriptions. Repairing one
    // must never remove it just because the other shares its request text.
    const staleId = "stale-1";
    const twin = "stale-2";
    const tasks = [reviewCard(staleId, "same request"), reviewCard(twin, "same request")];
    // Backend re-wrote the same parent (updated in place) → its id is returned.
    expect(repairReplacedStaleCard(tasks, staleId, outcome("parse_failed", staleId))).toBe(false);
    // A distinct new parent id does replace it; the twin is untouched.
    expect(repairReplacedStaleCard(tasks, staleId, outcome("parse_failed", twin))).toBe(true);
  });

  test("blocked / inference_failed never remove the stale card", () => {
    const tasks = [reviewCard("parent-99", "x")];
    expect(repairReplacedStaleCard(tasks, "stale-1", outcome("blocked", "parent-99"))).toBe(false);
    expect(repairReplacedStaleCard(tasks, "stale-1", outcome("inference_failed", null))).toBe(false);
  });
});
