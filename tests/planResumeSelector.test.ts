import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, test } from "bun:test";
import {
  PlanResumeSelector,
  resumablePlanCandidates,
  type PlanResumeCandidate,
} from "../src/components/PlanResumeSelector";
import { PlanTasksPanelView } from "../src/components/PlanTasksPanel";
import type { PlanArtifact, PlanArtifactSlice } from "../src/stores/planArtifactStore";

function plan(overrides: Partial<PlanArtifact> = {}): PlanArtifact {
  return {
    sessionId: "session-a",
    planId: "plan-a",
    title: "Context-Safe Evidence Plan",
    artifactPath: "plans/plan-a.md",
    requestId: "request-a",
    revision: 1,
    currentTaskId: "task-4",
    updatedAt: "2026-08-02T12:00:00Z",
    markdown: "# Context-Safe Evidence Plan",
    status: "interrupted",
    rejectionNote: null,
    interrupted: true,
    interruption: {
      checkpointId: "checkpoint-a",
      state: "ready",
      createdAt: "2026-08-02T11:56:00Z",
      runId: "run-a",
      failureClass: "context_overflow",
      failureMessage: "The provider context window was exceeded.",
      planRevision: 1,
    },
    ...overrides,
  };
}

function slice(current: PlanArtifact, taskCount = 4): PlanArtifactSlice {
  return {
    current,
    tasks: Array.from({ length: taskCount }, (_, index) => ({
      id: `task-${index + 1}`,
      label: `Task ${index + 1}`,
      status: index < 3 ? "done" : "pending",
    })),
    summary: null,
    deliverables: [],
    tasksPanelVisible: true,
    artifactFocusNonce: 0,
  };
}

describe("interrupted-plan selector behavior", () => {
  test("filters by owning session and ready checkpoint, then sorts newest first", () => {
    const newest = plan({ planId: "plan-new", updatedAt: "2026-08-02T13:00:00Z" });
    const older = plan({ planId: "plan-old", updatedAt: "2026-08-02T12:00:00Z" });
    const projections: Record<string, PlanArtifactSlice> = {
      "session-a:plan-new:r1": slice(newest),
      "session-a:plan-old:r1": slice(older),
      "session-b:other:r1": slice(plan({ sessionId: "session-b", planId: "other" })),
      "session-a:not-ready:r1": slice(
        plan({
          planId: "not-ready",
          interrupted: false,
          interruption: { ...newest.interruption!, state: "checkpoint_failed" },
        }),
      ),
      "session-a:complete:r1": slice(plan({ planId: "complete", status: "complete", interrupted: false, interruption: null })),
    };

    expect(resumablePlanCandidates(projections, "session-a").map(({ plan: item }) => item.planId)).toEqual([
      "plan-new",
      "plan-old",
    ]);
    expect(resumablePlanCandidates(projections, "session-b").map(({ plan: item }) => item.planId)).toEqual(["other"]);
    expect(resumablePlanCandidates(projections, null)).toEqual([]);
  });

  test("renders the required identity and interruption details", () => {
    const candidate: PlanResumeCandidate = { plan: plan({ planId: "plan-123456789" }), tasks: slice(plan()).tasks };
    const markup = renderToStaticMarkup(
      createElement(PlanResumeSelector, {
        candidates: [candidate],
        selected: candidate,
        onSelect: () => undefined,
        onResume: () => undefined,
      }),
    );

    expect(markup).toContain("Context-Safe Evidence Plan");
    expect(markup).toContain("…3456789");
    expect(markup).toContain("Current: Task 4");
    expect(markup).toContain("The provider context window was exceeded.");
    expect(markup).toContain("Resume plan");

    const errorMarkup = renderToStaticMarkup(
      createElement(PlanResumeSelector, {
        candidates: [candidate],
        selected: candidate,
        onSelect: () => undefined,
        onResume: () => undefined,
        resumeError: "This plan has no ready resume checkpoint.",
      }),
    );
    expect(errorMarkup).toContain('data-testid="plan-resume-error"');
    expect(errorMarkup).toContain("This plan has no ready resume checkpoint.");
  });

  test("the slim planner renders Resume beneath its own scrollable checklist", () => {
    const current = plan();
    const projection = slice(current, 27);
    const markup = renderToStaticMarkup(
      createElement(PlanTasksPanelView, {
        active: true,
        current: projection.current,
        tasks: projection.tasks,
        projections: { "session-a:plan-a:r1": projection },
        activeSessionId: "session-a",
        selectPlan: () => undefined,
        visible: true,
        dismiss: () => undefined,
        resumePlan: async () => true,
      }),
    );
    expect(markup).toContain('data-testid="plan-task-list"');
    expect(markup).toContain('data-testid="plan-tasks-resume"');
    expect(markup).toContain("Resume plan");
    expect(markup).toContain("3 of 27 tasks done");
  });
});
