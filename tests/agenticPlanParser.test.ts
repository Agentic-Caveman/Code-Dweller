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

  test("emits the approved active chat-stream promotion nudge exactly", () => {
    expect(attachment).toBe([
      "This request looks like it might be suitable for task-board planning.",
      "",
      "Use the normal response path when that fits the request.",
      "",
      "Use the available live tools as usual when memory, repository, file, or project context is needed.",
      "",
      `When the request is suitable for task-board planning and the work is ready to hand off to task-board workers, you must include a task-board plan as one JSON object wrapped EXACTLY in ${PLAN_START} and ${PLAN_END}.`,
      "",
      `Text outside those delimiters is normal conversation. Only the JSON between the delimiters is parsed as a plan. A response without ${PLAN_START} is a normal assistant response, not a plan failure.`,
      "",
      PLAN_START,
      "{",
      "\"goal\": \"one sentence\",",
      "\"phases\": [",
      "{",
      "\"phase\": 1,",
      "\"label\": \"short label\",",
      "\"tasks\": [",
      "{",
      "\"id\": \"t1\",",
      "\"description\": \"what the worker does\",",
      "\"soul\": \"CODING | RESEARCH | WRITER | GENERALIST\",",
      "\"completionCriteria\": \"specific, measurable definition of done\",",
      "\"inputs\": [],",
      "\"output\": { \"kind\": \"the_cave\", \"path\": \"task-folder\", \"deliverables\": [\"artifact.md\"] },",
      "\"dependsOn\": []",
      "}",
      "]",
      "}",
      "]",
      "}",
      PLAN_END,
      "",
      "Inside plan JSON only, inputs[].kind values are planner metadata: file_read, codebase_search, web_search, dependency, external_read.",
      "",
      "Use file_read for repository files or manifests:",
      "{ \"kind\": \"file_read\", \"path\": \"package.json\" }",
      "{ \"kind\": \"file_read\", \"path\": \"bun.lock\" }",
      "{ \"kind\": \"file_read\", \"path\": \"src-tauri/Cargo.toml\" }",
      "",
      "Use dependency only for a deliverable from an earlier task:",
      "{ \"kind\": \"dependency\", \"fromPhase\": \"phase_1\", \"deliverable\": \"findings.md\" }",
      "",
      "Inside plan JSON only, output.kind values are planner routing metadata: the_cave, source_root_write, none.",
    ].join("\n"));
  });

  test("does not include standalone planner contract text", () => {
    expect(attachment).not.toContain("AGENTIC PLANNING RESPONSE CONTRACT");
    expect(attachment).not.toContain("Do not call tools");
    expect(attachment).not.toContain("Do not explain");
    expect(attachment).not.toContain("Return exactly one JSON object and nothing else");
    expect(attachment).not.toContain("Do NOT use outputRoot or sourceInputs");
  });

  test("shows dependency shape and routes repository manifests through file_read", () => {
    expect(attachment).toContain(
      '{ "kind": "dependency", "fromPhase": "phase_1", "deliverable": "findings.md" }',
    );
    expect(attachment).toContain('{ "kind": "file_read", "path": "package.json" }');
    expect(attachment).toContain('{ "kind": "file_read", "path": "bun.lock" }');
    expect(attachment).toContain('{ "kind": "file_read", "path": "src-tauri/Cargo.toml" }');
    expect(attachment).not.toContain('"manifests"');
    expect(attachment).not.toContain('{ "kind": "dependency", "manifests"');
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

  test("malformed JSON only routes to plan intake when delimiters are present", () => {
    const route = routePlannerResponse(`${PLAN_START}\n{ "phases": [ }\n${PLAN_END}`);
    expect(route.kind).toBe("plan");
    if (route.kind === "plan") {
      expect(route.planText).toBe('{ "phases": [ }');
    }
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
