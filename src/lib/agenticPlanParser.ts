// ---------------------------------------------------------------------------
// agenticPlanParser — the promotion attachment and the delimiter-based router.
//
// In the promote-on-signal design the trigger net (`agenticTrigger.ts`) decides
// whether to PRESS the model toward planning. The press is a one-directional
// attachment appended to the normal streamed turn: it carries the plan format
// skeleton and nothing else. It deliberately does NOT name the conversational
// alternative — the soul (CODE_DWELLER.md / AGENTIC_CAVEMAN.md) already holds
// the converse behavior, and a counterweight here would cancel the press.
//
// The model's job is therefore not to answer a meta-question ("is this a
// task?") but to respond with a primed affordance. Routing keys on the ARTIFACT,
// never on a self-classification claim:
//   • plan JSON wrapped in %%PLAN_START%% / %%PLAN_END%%  → it was work
//   • clean prose with no delimiters                      → it chose to converse
//   • delimiters present but the JSON is unparseable      → backend repair path
//
// Only the text INSIDE the delimiters is stripped and handed to the backend
// plan intake; everything outside renders as an ordinary chat bubble.
// ---------------------------------------------------------------------------

export const PLAN_START = "%%PLAN_START%%";
export const PLAN_END = "%%PLAN_END%%";

/**
 * The one-directional promotion appended to the user turn when the net fires.
 * It presses toward planning and carries the format skeleton; it never tells the
 * model to converse instead (the soul owns that branch).
 */
export function buildPromotionAttachment(): string {
  return [
    "This looks like it might be work to build. If it is, return your execution",
    `plan as one JSON object wrapped EXACTLY in ${PLAN_START} and ${PLAN_END}`,
    "delimiters, with nothing else between them. Use this plan format:",
    "",
    PLAN_START,
    "{",
    '  "goal": "one sentence",',
    '  "phases": [',
    "    {",
    '      "phase": 1,',
    '      "label": "short label",',
    '      "tasks": [',
    "        {",
    '          "id": "t1",',
    '          "description": "what the worker does",',
    '          "soul": "CODING | RESEARCH | WRITER | GENERALIST",',
    '          "completionCriteria": "specific, measurable definition of done",',
    '          "inputs": [',
    '            { "kind": "file_read", "path": "src/example.ts" },',
    '            { "kind": "codebase_search", "root": "source_root", "query": "search terms" },',
    '            { "kind": "dependency", "fromPhase": "phase_1", "deliverable": "findings.md" }',
    "          ],",
    '          "output": { "kind": "the_cave", "path": "audits/example", "deliverables": ["findings.md"] },',
    '          "dependsOn": []',
    "        }",
    "      ]",
    "    }",
    "  ]",
    "}",
    PLAN_END,
    "",
    "Input kinds: file_read | codebase_search | web_search | dependency | external_read",
    "Output kinds: the_cave (artifact output) | source_root_write (edit source) | none (coordination only)",
    "Do NOT use outputRoot or sourceInputs — those names are deprecated.",
  ].join("\n");
}

/** The model emitted a delimited plan; route its inner JSON to backend intake. */
export interface PlannerPlanRoute {
  kind: "plan";
  /** Raw text between the delimiters — handed verbatim to the backend parser. */
  planText: string;
  /** Prose the model wrote outside the delimiters (may be empty). */
  chat: string;
}

/** The model chose to converse; render the whole response as a chat bubble. */
export interface PlannerConverseRoute {
  kind: "converse";
  chat: string;
}

export type PlannerRoute = PlannerPlanRoute | PlannerConverseRoute;

/**
 * Route a (possibly noisy) model response. Presence of the start delimiter is
 * the artifact: with it, the turn was a plan (even if the inner JSON later fails
 * to parse — that is the backend repair path, not a converse). Without it, the
 * model conversed.
 */
export function routePlannerResponse(raw: string): PlannerRoute {
  const startIdx = raw.indexOf(PLAN_START);
  if (startIdx === -1) {
    return { kind: "converse", chat: raw.trim() };
  }
  const innerStart = startIdx + PLAN_START.length;
  const endIdx = raw.indexOf(PLAN_END, innerStart);
  const planText = (endIdx === -1 ? raw.slice(innerStart) : raw.slice(innerStart, endIdx)).trim();
  const before = raw.slice(0, startIdx);
  const after = endIdx === -1 ? "" : raw.slice(endIdx + PLAN_END.length);
  const chat = `${before}\n${after}`.replace(/\n{3,}/g, "\n\n").trim();
  return { kind: "plan", planText, chat };
}

/**
 * The visible text for a (possibly mid-stream) response: the plan-delimited
 * region is suppressed so raw JSON never flashes in the chat bubble. Handles an
 * unclosed plan region (suppress to end) and a trailing partial start delimiter
 * (e.g. the stream is part-way through emitting "%%PLAN_STAR").
 */
export function stripPlanDelimitedRegion(raw: string): string {
  const startIdx = raw.indexOf(PLAN_START);
  if (startIdx !== -1) {
    const endIdx = raw.indexOf(PLAN_END, startIdx + PLAN_START.length);
    const before = raw.slice(0, startIdx);
    const after = endIdx === -1 ? "" : raw.slice(endIdx + PLAN_END.length);
    return `${before}${after}`;
  }
  return trimTrailingPartialDelimiter(raw);
}

/** Drop a trailing prefix of PLAN_START so a half-streamed delimiter never shows. */
function trimTrailingPartialDelimiter(raw: string): string {
  const maxPartial = Math.min(PLAN_START.length - 1, raw.length);
  for (let len = maxPartial; len > 0; len--) {
    if (PLAN_START.startsWith(raw.slice(raw.length - len))) {
      return raw.slice(0, raw.length - len);
    }
  }
  return raw;
}
