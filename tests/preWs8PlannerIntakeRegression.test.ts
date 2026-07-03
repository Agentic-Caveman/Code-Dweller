import { describe, expect, test } from "bun:test";
import {
  PLAN_END,
  PLAN_START,
  routePlannerResponse,
  routePlannerResponseWithReasoningRecovery,
} from "../src/lib/agenticPlanParser";

describe("pre-WS8 planner intake regressions", () => {
  test("direct assistant response without PLAN_START remains conversation", () => {
    const route = routePlannerResponse("Audit complete. I found three issues.");

    expect(route.kind).toBe("converse");
    expect(route.chat).toContain("Audit complete");
  });

  test("explicit malformed bounded plan still routes to plan intake", () => {
    const route = routePlannerResponse(`Here is the plan.\n${PLAN_START}\nnot json\n${PLAN_END}`);

    expect(route.kind).toBe("plan");
    if (route.kind === "plan") {
      expect(route.planText).toBe("not json");
      expect(route.chat).toBe("Here is the plan.");
    }
  });

  test("reasoning recovery helper remains explicit and opt-in", () => {
    const route = routePlannerResponseWithReasoningRecovery(
      "Visible direct answer.",
      `${PLAN_START}\n{"phases": []}\n${PLAN_END}`,
    );

    expect(route.kind).toBe("plan");
    if (route.kind === "plan") {
      expect(route.source).toBe("reasoning_recovery");
    }
  });

  test("hidden reasoning prose marker mentions do not trigger plan intake", () => {
    const route = routePlannerResponseWithReasoningRecovery(
      "Security audit completed as a read-only review.",
      [
        `JSON object exactly and text outside normal conversation. We can maybe produce plan only now. ${PLAN_START}`,
        "But user asked to review code; I can do it myself.",
        `Later the prompt says ${PLAN_END}, still as prose not an artifact.`,
      ].join("\n"),
    );

    expect(route.kind).toBe("converse");
    expect(route.chat).toContain("Security audit completed");
    expect(route.reasoningRecovery?.accepted).toBe(false);
    expect(route.reasoningRecovery?.rejectionReason).toBe("reasoning_plan_markers_not_delimiter_lines");
  });

  test("hidden valid bounded JSON without phases still routes to backend validation", () => {
    const route = routePlannerResponseWithReasoningRecovery(
      "Visible direct answer.",
      `${PLAN_START}\n{ "goal": "missing phases" }\n${PLAN_END}`,
    );

    expect(route.kind).toBe("plan");
    if (route.kind === "plan") {
      expect(route.planText).toBe('{ "goal": "missing phases" }');
      expect(route.reasoningRecovery?.accepted).toBe(true);
    }
  });
});
