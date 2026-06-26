// ---------------------------------------------------------------------------
// agenticPlanParser — the promotion attachment and the delimiter-based router.
//
// In the promote-on-signal design the trigger net (`agenticTrigger.ts`) decides
// whether to PRESS the model toward planning. The press is a one-directional
// attachment appended to the normal streamed turn: it is a nudge that preserves
// the normal conversational/tool-capable path while defining the delimited plan
// artifact when the request is ready for task-board planning.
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
 * The promotion appended to the user turn when the net fires. It nudges toward
 * planning without overriding normal live chat/tool behavior.
 */
export function buildPromotionAttachment(): string {
  return [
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
    '"goal": "one sentence",',
    '"phases": [',
    "{",
    '"phase": 1,',
    '"label": "short label",',
    '"tasks": [',
    "{",
    '"id": "t1",',
    '"description": "what the worker does",',
    '"soul": "CODING | RESEARCH | WRITER | GENERALIST",',
    '"completionCriteria": "specific, measurable definition of done",',
    '"inputs": [],',
    '"output": { "kind": "the_cave", "path": "task-folder", "deliverables": ["artifact.md"] },',
    '"dependsOn": []',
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
    '{ "kind": "file_read", "path": "package.json" }',
    '{ "kind": "file_read", "path": "bun.lock" }',
    '{ "kind": "file_read", "path": "src-tauri/Cargo.toml" }',
    "",
    "Use codebase_search for repository text/code search:",
    '{ "kind": "codebase_search", "query": "auth OR login OR token" }',
    "",
    "Use web_search for live web research:",
    '{ "kind": "web_search", "query": "current release notes" }',
    "",
    "Use dependency only for a deliverable from an earlier task:",
    '{ "kind": "dependency", "fromPhase": "phase_1", "deliverable": "findings.md" }',
    "",
    "Use external_read for explicitly granted paths outside approved roots:",
    '{ "kind": "external_read", "path": "E:\\\\outside-root\\\\context.txt", "grantRequired": true }',
    "",
    "Inside plan JSON only, output.kind values are planner routing metadata: the_cave, source_root_write, none.",
    '{ "kind": "the_cave", "path": "task-folder", "deliverables": ["artifact.md"] }',
    '{ "kind": "source_root_write", "path": "src/main.rs" }',
    '{ "kind": "none", "reason": "coordination only" }',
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

function extractBoundedPlanBlock(raw: string): string | null {
  const startIdx = raw.indexOf(PLAN_START);
  if (startIdx === -1) return null;
  const innerStart = startIdx + PLAN_START.length;
  const endIdx = raw.indexOf(PLAN_END, innerStart);
  if (endIdx === -1) return null;
  return raw.slice(startIdx, endIdx + PLAN_END.length);
}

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

export function routePlannerResponseWithReasoningRecovery(
  visibleContent: string,
  reasoningContent: string,
): PlannerRoute {
  const visibleRoute = routePlannerResponse(visibleContent);
  if (visibleRoute.kind === "plan") return visibleRoute;
  const boundedReasoningPlan = extractBoundedPlanBlock(reasoningContent);
  if (!boundedReasoningPlan) return visibleRoute;
  return routePlannerResponse(boundedReasoningPlan);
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
