import { describe, expect, test } from "bun:test";
import { planProjectionForSession, reducePlanEvent, type PlanArtifactSlice } from "../src/stores/planArtifactStore";
import { usePlanArtifactStore, type PlanProjection } from "../src/stores/planArtifactStore";
import { normalizeExecutionEvent, type ExecutionEvent } from "../src/ipc/executionStream";

function event(fields: Record<string, unknown>): ExecutionEvent {
  return fields as ExecutionEvent;
}

function reduceEvents(events: ExecutionEvent[]): PlanArtifactSlice {
  let state: PlanArtifactSlice = {
    current: null,
    tasks: [],
    summary: null,
    deliverables: [],
    tasksPanelVisible: false,
    artifactFocusNonce: 0,
  };
  for (const next of events) {
    const update = reducePlanEvent(state, next);
    if (update) state = { ...state, ...update };
  }
  return state;
}

describe("CAVEMAN plan provenance and lifecycle projection", () => {
  test("creation carries the owning session provenance", () => {
    const state = reduceEvents([
      event({
        type: "planArtifactCreated",
        sessionId: "session-a",
        planId: "plan-a",
        revision: 3,
        markdown: "# Plan",
        lifecycleStatus: "awaiting_acceptance",
        requiresAcceptance: true,
      }),
    ]);

    expect((state.current as { sessionId?: string } | null)?.sessionId).toBe("session-a");
    expect(state.current?.planId).toBe("plan-a");
    expect(state.current?.revision).toBe(3);
  });

  test("the first task update changes accepted work to implementing", () => {
    const state = reduceEvents([
      event({
        type: "planArtifactCreated",
        sessionId: "session-a",
        planId: "plan-a",
        revision: 1,
        markdown: "# Plan",
        lifecycleStatus: "accepted",
        requiresAcceptance: true,
      }),
      event({
        type: "planTaskListCreated",
        sessionId: "session-a",
        planId: "plan-a",
        revision: 1,
        eventSeq: 2,
        tasks: [{ id: "task-1", label: "First", status: "pending" }],
        lifecycleStatus: "accepted",
      }),
      event({
        type: "planTaskUpdated",
        sessionId: "session-a",
        planId: "plan-a",
        revision: 1,
        eventSeq: 3,
        taskId: "task-1",
        status: "in_progress",
        lifecycleStatus: "implementing",
      }),
    ]);

    expect(state.current?.status).toBe("implementing");
    expect(state.tasks[0]?.status).toBe("in_progress");
  });

  test("the checklist carries the durable current task and timestamp", () => {
    const state = reduceEvents([
      event({
        type: "planArtifactCreated",
        sessionId: "session-a",
        planId: "plan-a",
        revision: 1,
        markdown: "# Plan",
        lifecycleStatus: "awaiting_acceptance",
      }),
      event({
        type: "planTaskListCreated",
        sessionId: "session-a",
        planId: "plan-a",
        revision: 1,
        currentTaskId: "task-2",
        emittedAt: "2026-08-02T12:00:00Z",
        tasks: [{ id: "task-2", label: "Second", status: "pending" }],
        lifecycleStatus: "awaiting_acceptance",
      }),
    ]);

    expect(state.current?.currentTaskId).toBe("task-2");
    expect(state.current?.updatedAt).toBe("2026-08-02T12:00:00Z");
  });

  test("a legacy plan event is normalized at the IPC boundary", () => {
    expect(
      normalizeExecutionEvent({
        type: "planArtifactCreated",
        requiresAcceptance: false,
      }),
    ).toMatchObject({ lifecycleStatus: "auto_accepted" });
    expect(
      normalizeExecutionEvent({
        type: "planTaskUpdated",
        lifecycleStatus: "implementing",
      }),
    ).toEqual({ type: "planTaskUpdated", lifecycleStatus: "implementing" });
  });

  test("cancellation is terminal and clears resume metadata", () => {
    const state = reduceEvents([
      event({
        type: "planArtifactCreated",
        sessionId: "session-a",
        planId: "plan-a",
        revision: 1,
        markdown: "# Plan",
        lifecycleStatus: "implementing",
      }),
      event({
        type: "planInterrupted",
        sessionId: "session-a",
        planId: "plan-a",
        revision: 1,
        checkpointId: "checkpoint-a",
        checkpointState: "ready",
        resumable: true,
        lifecycleStatus: "interrupted",
      }),
      event({
        type: "planCancelled",
        sessionId: "session-a",
        planId: "plan-a",
        revision: 1,
        lifecycleStatus: "cancelled",
      }),
    ]);

    expect(state.current?.status).toBe("cancelled");
    expect(state.current?.interrupted).toBe(false);
    expect(state.current?.interruption).toBeNull();
  });

  test("a same-plan resume event merges without clearing the checklist", () => {
    const state = reduceEvents([
      event({
        type: "planArtifactCreated",
        sessionId: "session-a",
        planId: "plan-a",
        revision: 1,
        markdown: "# Plan",
        lifecycleStatus: "implementing",
        requiresAcceptance: false,
      }),
      event({
        type: "planTaskListCreated",
        sessionId: "session-a",
        planId: "plan-a",
        revision: 1,
        eventSeq: 2,
        tasks: [
          { id: "task-1", label: "First", status: "done" },
          { id: "task-2", label: "Second", status: "pending" },
        ],
        lifecycleStatus: "implementing",
      }),
      event({
        type: "planArtifactCreated",
        sessionId: "session-a",
        planId: "plan-a",
        revision: 1,
        eventSeq: 3,
        markdown: "# Plan",
        lifecycleStatus: "implementing",
        requiresAcceptance: false,
        resumed: true,
      }),
    ]);

    expect(state.current?.status).toBe("implementing");
    expect(state.tasks.map((task) => task.id)).toEqual(["task-1", "task-2"]);
    expect(state.tasks[0]?.status).toBe("done");
  });

  test("workspace-drift resume stays verifying until durable validation", () => {
    const state = reduceEvents([
      event({
        type: "planArtifactCreated",
        sessionId: "session-a",
        planId: "plan-a",
        revision: 1,
        markdown: "# Plan",
        lifecycleStatus: "interrupted",
      }),
      event({
        type: "planTaskListCreated",
        sessionId: "session-a",
        planId: "plan-a",
        revision: 1,
        tasks: [{ id: "task-1", label: "First", status: "pending" }],
        lifecycleStatus: "interrupted",
      }),
      event({
        type: "planInterrupted",
        sessionId: "session-a",
        planId: "plan-a",
        revision: 1,
        checkpointId: "checkpoint-a",
        checkpointState: "ready",
        resumable: true,
        lifecycleStatus: "interrupted",
      }),
      event({
        type: "planResumed",
        sessionId: "session-a",
        planId: "plan-a",
        revision: 1,
        validation: "workspace_drift",
        tasks: [{ id: "task-1", label: "First", status: "pending" }],
        lifecycleStatus: "verifying_resume",
      }),
    ]);

    expect(state.current?.status).toBe("verifying_resume");
    expect(state.current?.interrupted).toBe(false);
    expect(state.tasks[0]?.label).toBe("First");

    const validated = reducePlanEvent(
      state,
      event({
        type: "planResumeValidated",
        sessionId: "session-a",
        planId: "plan-a",
        revision: 1,
        lifecycleStatus: "implementing",
      }),
    );
    expect(validated?.current?.status).toBe("implementing");
  });

  test("duplicate same-revision creation events merge without clearing the checklist", () => {
    const tasks = [{ id: "task-1", label: "First", status: "done" as const }];
    const state = reduceEvents([
      event({
        type: "planArtifactCreated",
        sessionId: "session-a",
        planId: "plan-a",
        revision: 1,
        markdown: "# Plan",
        lifecycleStatus: "implementing",
      }),
      event({
        type: "planTaskListCreated",
        sessionId: "session-a",
        planId: "plan-a",
        revision: 1,
        tasks,
        currentTaskId: null,
        lifecycleStatus: "implementing",
      }),
      event({
        type: "planArtifactCreated",
        sessionId: "session-a",
        planId: "plan-a",
        revision: 1,
        markdown: "# Plan",
        lifecycleStatus: "implementing",
      }),
    ]);
    expect(state.tasks).toEqual(tasks);
  });

  test("resume event ordering cannot erase the checklist", () => {
    const state = reduceEvents([
      event({
        type: "planTaskListCreated",
        sessionId: "session-a",
        planId: "plan-a",
        revision: 1,
        eventSeq: 1,
        tasks: [
          { id: "task-1", label: "Done", status: "done" },
          { id: "task-2", label: "Remaining", status: "pending" },
        ],
        lifecycleStatus: "implementing",
        resumed: true,
      }),
      event({
        type: "planArtifactCreated",
        sessionId: "session-a",
        planId: "plan-a",
        revision: 1,
        eventSeq: 2,
        markdown: "# Plan",
        lifecycleStatus: "implementing",
        requiresAcceptance: false,
        resumed: true,
      }),
    ]);

    expect(state.tasks.map((task) => task.status)).toEqual(["done", "pending"]);
  });

  test("session navigation hides a projection without deleting it", () => {
    const before = usePlanArtifactStore.getState();
    const projection = (sessionId: string, planId: string, label: string): PlanProjection => ({
      current: {
        sessionId,
        planId,
        requestId: `${planId}-request`,
        revision: 1,
        currentTaskId: `${planId}-task`,
        markdown: `# ${label}`,
        status: "implementing",
        rejectionNote: null,
        interrupted: false,
        interruption: null,
      },
      tasks: [{ id: `${planId}-task`, label, status: "pending" }],
      summary: null,
      deliverables: [],
      tasksPanelVisible: true,
      artifactFocusNonce: 0,
    });
    const a = projection("session-a", "plan-a", "Session A");
    const b = projection("session-b", "plan-b", "Session B");

    usePlanArtifactStore.setState({
      projections: {
        "session-a:plan-a:r1": a,
        "session-b:plan-b:r1": b,
      },
      activeProjectionBySession: {
        "session-a": "session-a:plan-a:r1",
        "session-b": "session-b:plan-b:r1",
      },
    });

    try {
      usePlanArtifactStore.getState().selectPlan("session-b", "plan-b", 1);
      expect(planProjectionForSession(usePlanArtifactStore.getState(), "session-b").current?.planId).toBe("plan-b");
      usePlanArtifactStore.getState().selectPlan("session-a", "plan-a", 1);
      const sessionA = planProjectionForSession(usePlanArtifactStore.getState(), "session-a");
      expect(sessionA.current?.planId).toBe("plan-a");
      expect(sessionA.tasks[0]?.label).toBe("Session A");
    } finally {
      usePlanArtifactStore.setState(before, true);
    }
  });
});
