import { describe, expect, test } from "bun:test";
import { reducePlanEvent, type PlanArtifactSlice } from "../src/stores/planArtifactStore";
import type { ExecutionEvent } from "../src/ipc/executionStream";

const baseState: PlanArtifactSlice = {
  current: null,
  tasks: [],
  summary: null,
  deliverables: [],
  tasksPanelVisible: false,
  artifactFocusNonce: 0,
};

function event(payload: Record<string, unknown>): ExecutionEvent {
  return payload as unknown as ExecutionEvent;
}

describe("reducePlanEvent strips the ⟦SPOKEN⟧ block from displayed markdown", () => {
  test("implementationSummaryCreated summary is cleaned", () => {
    const update = reducePlanEvent(
      baseState,
      event({
        type: "implementationSummaryCreated",
        markdown: "⟦SPOKEN⟧ I wrote the report and saved it.⟦/SPOKEN⟧\nSummary\nWhat was built: a report.",
      }),
    );
    expect(update?.summary).toBe("Summary\nWhat was built: a report.");
    expect(update?.summary ?? "").not.toContain("⟦SPOKEN⟧");
  });

  test("planArtifactCreated plan markdown is cleaned", () => {
    const update = reducePlanEvent(
      baseState,
      event({
        type: "planArtifactCreated",
        planId: "p1",
        markdown: "⟦SPOKEN⟧ Here is the plan.⟦/SPOKEN⟧\n# Implementation Plan",
      }),
    );
    expect(update?.current?.markdown).toBe("# Implementation Plan");
    expect(update?.current?.markdown ?? "").not.toContain("SPOKEN");
  });

  test("markdown with no block is untouched", () => {
    const update = reducePlanEvent(
      baseState,
      event({ type: "implementationSummaryCreated", markdown: "Summary\nAll done." }),
    );
    expect(update?.summary).toBe("Summary\nAll done.");
  });
});
