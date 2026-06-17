import { describe, expect, test } from "bun:test";
import {
  PLAN_END,
  PLAN_START,
  buildPromotionAttachment,
  routePlannerResponse,
  stripPlanDelimitedRegion,
} from "../src/lib/agenticPlanParser";

describe("buildPromotionAttachment", () => {
  const attachment = buildPromotionAttachment();

  test("carries the delimiter protocol and the plan skeleton", () => {
    expect(attachment).toContain(PLAN_START);
    expect(attachment).toContain(PLAN_END);
    expect(attachment).toContain('"phases"');
    expect(attachment).toContain('"soul": "CODING"');
  });

  test("is one-directional — never names the converse alternative", () => {
    const lower = attachment.toLowerCase();
    expect(lower).not.toContain("if it's a conversation");
    expect(lower).not.toContain("just answer");
    expect(lower).not.toContain("otherwise");
  });
});

describe("routePlannerResponse", () => {
  test("clean prose with no delimiters is a converse outcome", () => {
    const route = routePlannerResponse("Sure — a recursive function calls itself until a base case.");
    expect(route.kind).toBe("converse");
    if (route.kind === "converse") {
      expect(route.chat).toContain("recursive function");
    }
  });

  test("prose mentioning JSON but without delimiters still converses", () => {
    // Routing keys on the delimiter artifact, never on JSON-looking content.
    const route = routePlannerResponse('I could return { "phases": [] } but let me clarify first.');
    expect(route.kind).toBe("converse");
  });

  test("a delimited plan is extracted and routes to intake", () => {
    const raw = [
      "Here's my plan.",
      PLAN_START,
      '{ "goal": "ship it", "phases": [] }',
      PLAN_END,
      "Starting now.",
    ].join("\n");
    const route = routePlannerResponse(raw);
    expect(route.kind).toBe("plan");
    if (route.kind === "plan") {
      expect(route.planText).toContain('"phases"');
      expect(route.planText).not.toContain(PLAN_START);
      expect(route.chat).toContain("Here's my plan.");
      expect(route.chat).toContain("Starting now.");
      expect(route.chat).not.toContain(PLAN_START);
    }
  });

  test("an unclosed plan region is still a plan (backend repair path)", () => {
    const raw = `${PLAN_START}\n{ "phases": [`;
    const route = routePlannerResponse(raw);
    expect(route.kind).toBe("plan");
    if (route.kind === "plan") {
      expect(route.planText).toContain('"phases"');
    }
  });

  test("a plan with no surrounding prose yields empty chat", () => {
    const raw = `${PLAN_START}{ "phases": [] }${PLAN_END}`;
    const route = routePlannerResponse(raw);
    expect(route.kind).toBe("plan");
    if (route.kind === "plan") {
      expect(route.chat).toBe("");
    }
  });
});

describe("stripPlanDelimitedRegion", () => {
  test("removes a closed plan region but keeps surrounding prose", () => {
    const raw = `before ${PLAN_START}{ "phases": [] }${PLAN_END} after`;
    expect(stripPlanDelimitedRegion(raw)).toBe("before  after");
  });

  test("suppresses everything after an unclosed start delimiter", () => {
    const raw = `visible ${PLAN_START}{ "phases": [`;
    expect(stripPlanDelimitedRegion(raw)).toBe("visible ");
  });

  test("suppresses a trailing partial start delimiter mid-stream", () => {
    expect(stripPlanDelimitedRegion("answer %%PLAN_STAR")).toBe("answer ");
    expect(stripPlanDelimitedRegion("answer %%")).toBe("answer ");
  });

  test("leaves ordinary prose untouched", () => {
    expect(stripPlanDelimitedRegion("just a normal reply")).toBe("just a normal reply");
  });
});
