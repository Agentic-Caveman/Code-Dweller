import { describe, expect, test } from "bun:test";
import {
  PLAN_END,
  PLAN_START,
  buildPlanOnlyInstruction,
  buildPromotionAttachment,
  routePlannerResponse,
  routePlannerResponseWithReasoningRecovery,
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
      "\"phases\": [",
      "{",
      "\"id\": \"phase_1\",",
      "\"description\": \"short phase description\",",
      "\"dependsOn\": null,",
      "\"tasks\": [",
      "{",
      "\"description\": \"what the worker does\",",
      "\"completionCriteria\": \"specific, measurable definition of done\",",
      "\"inputs\": [],",
      "\"output\": { \"kind\": \"the_cave\", \"path\": \"task-folder\", \"deliverables\": [\"artifact.md\"] },",
      "\"evidenceRequirements\": [ { \"id\": \"e1\", \"kind\": \"file_artifact\", \"checks\": \"what must be verifiably true\" } ]",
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
      "Use codebase_search for repository text/code search:",
      "{ \"kind\": \"codebase_search\", \"query\": \"auth OR login OR token\" }",
      "",
      "Use web_search for live web research:",
      "{ \"kind\": \"web_search\", \"query\": \"current release notes\" }",
      "",
      "Use dependency only for a deliverable from an earlier task:",
      "{ \"kind\": \"dependency\", \"fromPhase\": \"phase_1\", \"deliverable\": \"findings.md\" }",
      "",
      "Use external_read for explicitly granted paths outside approved roots:",
      "{ \"kind\": \"external_read\", \"path\": \"E:\\\\outside-root\\\\context.txt\", \"grantRequired\": true }",
      "",
      "Inside plan JSON only, output.kind values are planner routing metadata: the_cave, source_root_write, none.",
      "{ \"kind\": \"the_cave\", \"path\": \"task-folder\", \"deliverables\": [\"artifact.md\"] }",
      "{ \"kind\": \"source_root_write\", \"path\": \"src/main.rs\" }",
      "{ \"kind\": \"none\", \"reason\": \"coordination only\" }",
      "",
      "Every task must declare an evidenceRequirements array; every entry must declare a kind from: file_artifact, command_output, browser_observation, web_citation, inline_analysis.",
      "Never include a soul or worker field on any task — the backend derives the worker from the declared evidence kinds and output kind. If one task would need evidence kinds no single worker serves, split it into dependent tasks.",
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

  test("shows complete examples for every planner input and output kind", () => {
    for (const required of [
      '{ "kind": "file_read", "path": "package.json" }',
      '{ "kind": "codebase_search", "query": "auth OR login OR token" }',
      '{ "kind": "web_search", "query": "current release notes" }',
      '{ "kind": "dependency", "fromPhase": "phase_1", "deliverable": "findings.md" }',
      '{ "kind": "external_read", "path": "E:\\\\outside-root\\\\context.txt", "grantRequired": true }',
      '{ "kind": "the_cave", "path": "task-folder", "deliverables": ["artifact.md"] }',
      '{ "kind": "source_root_write", "path": "src/main.rs" }',
      '{ "kind": "none", "reason": "coordination only" }',
    ]) {
      expect(attachment).toContain(required);
    }
    expect(attachment).not.toContain('"keyword": "auth"');
  });
});

describe("buildPlanOnlyInstruction", () => {
  test("standalone planner prompt emits JSON only and leaves the queued message to the app", () => {
    const instruction = buildPlanOnlyInstruction("SampleUser");

    expect(instruction).toContain("one JSON object");
    expect(instruction).toContain("Do not write prose, delimiters, markdown, or a closing sentence");
    expect(instruction).toContain("The application will tell SampleUser when the plan has been queued");
    expect(instruction).not.toContain(PLAN_START);
    expect(instruction).not.toContain(PLAN_END);
    expect(instruction).not.toContain("After the closing");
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

  test("bare JSON object from grammar-constrained planner routes to intake", () => {
    const route = routePlannerResponse('{ "goal": "ship it", "phases": null }');
    expect(route.kind).toBe("plan");
    if (route.kind === "plan") {
      expect(route.planText).toBe('{ "goal": "ship it", "phases": null }');
      expect(route.chat).toBe("");
    }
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

describe("routePlannerResponseWithReasoningRecovery", () => {
  const plan = `${PLAN_START}\n{ "goal": "ship it", "phases": [] }\n${PLAN_END}`;

  test("visible plan still routes normally", () => {
    const route = routePlannerResponseWithReasoningRecovery(`visible\n${plan}`, "private text");
    expect(route.kind).toBe("plan");
    if (route.kind === "plan") expect(route.planText).toContain('"phases"');
  });

  test("bounded plan inside reasoningContent routes for promoted turns", () => {
    const route = routePlannerResponseWithReasoningRecovery("", `thinking\n${plan}\nmore thinking`);
    expect(route.kind).toBe("plan");
    if (route.kind === "plan") {
      expect(route.planText).toContain('"goal"');
      expect(route.chat).toBe("");
      expect(route.source).toBe("reasoning_recovery");
    }
  });

  test("arbitrary reasoningContent without a bounded plan does not route", () => {
    const route = routePlannerResponseWithReasoningRecovery("", "private reasoning only");
    expect(route.kind).toBe("converse");
    if (route.kind === "converse") expect(route.chat).toBe("");
  });

  test("bare JSON object in reasoningContent recovers grammar-constrained planner output", () => {
    const route = routePlannerResponseWithReasoningRecovery(
      "",
      '{ "goal": "ship it", "phases": [{ "phase": 1, "tasks": [] }] }',
    );

    expect(route.kind).toBe("plan");
    if (route.kind === "plan") {
      expect(route.source).toBe("reasoning_recovery");
      expect(route.planText).toContain('"phases"');
      expect(route.reasoningRecovery?.accepted).toBe(true);
    }
  });

  test("partial reasoningContent plan marker does not route", () => {
    const route = routePlannerResponseWithReasoningRecovery("", `${PLAN_START}\n{ "phases": [] }`);
    expect(route.kind).toBe("converse");
  });

  test("reasoning prose that mentions plan markers does not recover as a plan", () => {
    const reasoning = [
      `Need include ${PLAN_START} JSON object exactly and text outside normal conversation.`,
      "I can do this directly with tools, then write the report.",
      `The instruction also mentions ${PLAN_END} later, but this is still prose.`,
    ].join("\n");

    const route = routePlannerResponseWithReasoningRecovery("Security audit completed.", reasoning);

    expect(route.kind).toBe("converse");
    expect(route.chat).toBe("Security audit completed.");
    expect(route.reasoningRecovery?.accepted).toBe(false);
    expect(route.reasoningRecovery?.rejectionReason).toBe("reasoning_plan_markers_not_delimiter_lines");
  });

  test("reasoning delimiter block with non-json does not recover as a plan", () => {
    const route = routePlannerResponseWithReasoningRecovery(
      "Visible direct answer.",
      `thinking\n${PLAN_START}\nnot json\n${PLAN_END}\nmore thinking`,
    );

    expect(route.kind).toBe("converse");
    expect(route.chat).toBe("Visible direct answer.");
    expect(route.reasoningRecovery?.accepted).toBe(false);
    expect(route.reasoningRecovery?.rejectionReason).toBe("reasoning_plan_not_json");
  });

  test("reasoning delimiter block with valid JSON but no phases still recovers for backend validation", () => {
    const route = routePlannerResponseWithReasoningRecovery(
      "Visible direct answer.",
      `${PLAN_START}\n{ "goal": "ship it" }\n${PLAN_END}`,
    );

    expect(route.kind).toBe("plan");
    if (route.kind === "plan") {
      expect(route.planText).toBe('{ "goal": "ship it" }');
      expect(route.reasoningRecovery?.accepted).toBe(true);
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
