import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, test } from "bun:test";
import {
  PlanResumeSelector,
  resumablePlanCandidates,
  type PlanResumeCandidate,
} from "../src/components/PlanResumeSelector";
import {
  reducePlanEvent,
  type PlanArtifactSlice,
} from "../src/stores/planArtifactStore";
import type { ExecutionEvent } from "../src/ipc/executionStream";

function reduceEvents(events: ExecutionEvent[]): PlanArtifactSlice {
  let state: PlanArtifactSlice = {
    current: null,
    tasks: [],
    summary: null,
    deliverables: [],
    tasksPanelVisible: false,
    artifactFocusNonce: 0,
  };
  for (const event of events) {
    const update = reducePlanEvent(state, event);
    if (update) state = { ...state, ...update };
  }
  return state;
}

function interruptedPlanEvents(planId: string, sessionId = "session-a"): ExecutionEvent[] {
  return [
    {
      type: "planArtifactCreated",
      sessionId,
      planId,
      revision: 1,
      title: "Context-Safe Evidence Plan",
      artifactPath: `plans/${planId}.md`,
      markdown: "# Context-Safe Evidence Plan",
      lifecycleStatus: "implementing",
    },
    {
      type: "planTaskListCreated",
      sessionId,
      planId,
      revision: 1,
      tasks: [
        { id: "task-1", label: "Inventory", status: "done" },
        { id: "task-2", label: "Implement storage", status: "done" },
        { id: "task-3", label: "Validate drift", status: "pending" },
      ],
      currentTaskId: "task-3",
      lifecycleStatus: "implementing",
    },
    {
      type: "planInterrupted",
      sessionId,
      planId,
      revision: 1,
      checkpointId: `checkpoint-${planId}`,
      checkpointState: "ready",
      resumable: true,
      failureClass: "context_overflow",
      failureMessage: "The context window was exceeded.",
      lifecycleStatus: "interrupted",
    },
  ] as ExecutionEvent[];
}

describe("CAVEMAN plan recovery actions", () => {
  test("a stopped plan becomes a resumable shared selector candidate", () => {
    const projection = reduceEvents(interruptedPlanEvents("plan-a"));
    const candidates = resumablePlanCandidates(
      { "session-a:plan-a:r1": projection },
      "session-a",
    );

    expect(candidates).toHaveLength(1);
    expect(candidates[0]?.plan.planId).toBe("plan-a");
    expect(candidates[0]?.plan.currentTaskId).toBe("task-3");
    expect(candidates[0]?.tasks.map((task) => task.status)).toEqual([
      "done",
      "done",
      "pending",
    ]);

    const candidate = candidates[0] as PlanResumeCandidate;
    const markup = renderToStaticMarkup(
      createElement(PlanResumeSelector, {
        candidates,
        selected: candidate,
        onSelect: () => undefined,
        onResume: () => undefined,
        compact: true,
      }),
    );
    expect(markup).toContain('data-testid="plan-tasks-resume"');
    expect(markup).toContain("Context-Safe Evidence Plan");
    expect(markup).toContain("Current: Validate drift");
    expect(markup).toContain("The context window was exceeded.");
  });

  test("multiple interrupted plans require a selection and show durable identity", () => {
    const first = reduceEvents(interruptedPlanEvents("plan-123456789"));
    const second = reduceEvents(interruptedPlanEvents("plan-second"));
    const candidates = resumablePlanCandidates(
      {
        "session-a:plan-123456789:r1": first,
        "session-a:plan-second:r1": second,
      },
      "session-a",
    );

    expect(candidates).toHaveLength(2);
    const markup = renderToStaticMarkup(
      createElement(PlanResumeSelector, {
        candidates,
        selected: null,
        onSelect: () => undefined,
        onResume: () => undefined,
      }),
    );
    expect(markup).toContain('data-plan-resume-options');
    expect(markup).toContain('data-plan-resume-option="plan-123456789"');
    expect(markup).toContain("…3456789");
    expect(markup).toContain("Select an interrupted plan to resume it.");
    expect(markup).toContain("disabled");
  });

  test("session ownership excludes another session without deleting its projection", () => {
    const sessionA = reduceEvents(interruptedPlanEvents("plan-a", "session-a"));
    const sessionB = reduceEvents(interruptedPlanEvents("plan-b", "session-b"));
    const projections = {
      "session-a:plan-a:r1": sessionA,
      "session-b:plan-b:r1": sessionB,
    };

    expect(resumablePlanCandidates(projections, "session-a").map(({ plan }) => plan.planId)).toEqual([
      "plan-a",
    ]);
    expect(resumablePlanCandidates(projections, "session-b").map(({ plan }) => plan.planId)).toEqual([
      "plan-b",
    ]);
    expect(Object.keys(projections)).toHaveLength(2);
  });
});
