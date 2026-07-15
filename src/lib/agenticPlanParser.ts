// ---------------------------------------------------------------------------
// agenticPlanParser — the promotion attachment and the planner router.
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
//   • bare JSON object from the standalone planner        → it was work
//   • clean prose with no delimiters                      → it chose to converse
//   • delimiters present but the JSON is unparseable      → backend repair path
//
// Only the text INSIDE the delimiters is stripped and handed to the backend
// plan intake; everything outside renders as an ordinary chat bubble.
// ---------------------------------------------------------------------------

export const PLAN_START = "%%PLAN_START%%";
export const PLAN_END = "%%PLAN_END%%";


export type PlannerRouteSource = "visible" | "reasoning_recovery" | "none";

export type ReasoningRecoveryRejectionReason =
  | "reasoning_marker_mentions_only"
  | "reasoning_plan_not_json"
  | "reasoning_plan_markers_not_delimiter_lines";

export interface ReasoningRecoveryDiagnostic {
  source: "reasoning_recovery";
  visibleLength: number;
  reasoningLength: number;
  visibleContainsPlanStart: boolean;
  reasoningContainsDelimiterLineStart: boolean;
  accepted: boolean;
  rejectionReason?: ReasoningRecoveryRejectionReason;
  startOffset?: number;
  endOffset?: number;
  extractedLength?: number;
}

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
    '"phases": [',
    "{",
    '"id": "phase_1",',
    '"description": "short phase description",',
    '"dependsOn": null,',
    '"tasks": [',
    "{",
    '"description": "what the worker does",',
    '"completionCriteria": "specific, measurable definition of done",',
    '"inputs": [],',
    '"output": { "kind": "the_cave", "path": "task-folder", "deliverables": ["artifact.md"] },',
    '"evidenceRequirements": [ { "id": "e1", "kind": "file_artifact", "checks": "what must be verifiably true" } ]',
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
    "",
    "Every task must declare an evidenceRequirements array; every entry must declare a kind from: file_artifact, command_output, browser_observation, web_citation, inline_analysis.",
    "Never include a soul or worker field on any task — the backend derives the worker from the declared evidence kinds and output kind. If one task would need evidence kinds no single worker serves, split it into dependent tasks.",
  ].join("\n");
}

export function buildPlanOnlyInstruction(userName: string): string {
  return [
    "This request was classified as multi-step work.",
    "",
    "Respond only by producing a task-board plan as one JSON object. Do not write prose, delimiters, markdown, or a closing sentence. Do not attempt the task yourself - you have no tools in this turn, and the plan is the deliverable, not the work.",
    `The application will tell ${userName} when the plan has been queued; do not include that message in your output.`,
    "",
    "Decompose it and produce a task-board plan as one JSON object.",
    "",
    "{",
    '"phases": [',
    "{",
    '"id": "phase_1",',
    '"description": "short phase description",',
    '"dependsOn": null,',
    '"tasks": [',
    "{",
    '"description": "what the worker does",',
    '"completionCriteria": "specific, measurable definition of done",',
    '"inputs": [],',
    '"output": { "kind": "the_cave", "path": "task-folder", "deliverables": ["artifact.md"] },',
    '"evidenceRequirements": [ { "id": "e1", "kind": "file_artifact", "checks": "what must be verifiably true" } ]',
    "}",
    "]",
    "}",
    "]",
    "}",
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
    "",
    "Every task must declare an evidenceRequirements array; every entry must declare a kind from: file_artifact, command_output, browser_observation, web_citation, inline_analysis.",
    "Never include a soul or worker field on any task — the backend derives the worker from the declared evidence kinds and output kind. If one task would need evidence kinds no single worker serves, split it into dependent tasks.",
  ].join("\n");
}

/** The model emitted a delimited plan; route its inner JSON to backend intake. */
export interface PlannerPlanRoute {
  kind: "plan";
  source: PlannerRouteSource;
  /** Raw text between the delimiters — handed verbatim to the backend parser. */
  planText: string;
  /** Prose the model wrote outside the delimiters (may be empty). */
  chat: string;
  reasoningRecovery?: ReasoningRecoveryDiagnostic;
}

/** The model chose to converse; render the whole response as a chat bubble. */
export interface PlannerConverseRoute {
  kind: "converse";
  source: PlannerRouteSource;
  chat: string;
  reasoningRecovery?: ReasoningRecoveryDiagnostic;
}

export type PlannerRoute = PlannerPlanRoute | PlannerConverseRoute;

interface DelimiterLineBlock {
  inner: string;
  startOffset: number;
  endOffset: number;
}

function extractDelimiterLinePlanBlock(raw: string): DelimiterLineBlock | null {
  const startPattern = new RegExp(`^[\\t ]*${escapeRegExp(PLAN_START)}[\\t ]*(?:\\r?\\n|$)`, "m");
  const startMatch = startPattern.exec(raw);
  if (!startMatch) return null;
  const innerStart = startMatch.index + startMatch[0].length;
  const endPattern = new RegExp(`^[\\t ]*${escapeRegExp(PLAN_END)}[\\t ]*(?:\\r?\\n|$)`, "m");
  endPattern.lastIndex = 0;
  const endMatch = endPattern.exec(raw.slice(innerStart));
  if (!endMatch) return null;
  const endOffset = innerStart + endMatch.index;
  return {
    inner: raw.slice(innerStart, endOffset),
    startOffset: startMatch.index,
    endOffset,
  };
}

function escapeRegExp(raw: string): string {
  return raw.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
}

function isJsonObject(raw: string): "ok" | "not_json" {
  const trimmed = raw.trim();
  if (!trimmed.startsWith("{") || !trimmed.endsWith("}")) return "not_json";
  try {
    const parsed: unknown = JSON.parse(trimmed);
    return parsed && typeof parsed === "object" && !Array.isArray(parsed) ? "ok" : "not_json";
  } catch {
    return "not_json";
  }
}

/**
 * Route a (possibly noisy) model response. Presence of the start delimiter is
 * the artifact: with it, the turn was a plan (even if the inner JSON later fails
 * to parse — that is the backend repair path, not a converse). Without it, the
 * model conversed.
 */
export function routePlannerResponse(raw: string): PlannerRoute {
  const trimmed = raw.trim();
  const startIdx = raw.indexOf(PLAN_START);
  if (startIdx === -1) {
    if (isJsonObject(trimmed) === "ok") {
      return { kind: "plan", source: "visible", planText: trimmed, chat: "" };
    }
    return { kind: "converse", source: "none", chat: trimmed };
  }
  const innerStart = startIdx + PLAN_START.length;
  const endIdx = raw.indexOf(PLAN_END, innerStart);
  const planText = (endIdx === -1 ? raw.slice(innerStart) : raw.slice(innerStart, endIdx)).trim();
  const before = raw.slice(0, startIdx);
  const after = endIdx === -1 ? "" : raw.slice(endIdx + PLAN_END.length);
  const chat = `${before}\n${after}`.replace(/\n{3,}/g, "\n\n").trim();
  return { kind: "plan", source: "visible", planText, chat };
}

export function routePlannerResponseWithReasoningRecovery(
  visibleContent: string,
  reasoningContent: string,
): PlannerRoute {
  const visibleRoute = routePlannerResponse(visibleContent);
  if (visibleRoute.kind === "plan") return visibleRoute;
  const baseDiagnostic: ReasoningRecoveryDiagnostic = {
    source: "reasoning_recovery",
    visibleLength: visibleContent.length,
    reasoningLength: reasoningContent.length,
    visibleContainsPlanStart: visibleContent.includes(PLAN_START),
    reasoningContainsDelimiterLineStart: false,
    accepted: false,
  };
  const block = extractDelimiterLinePlanBlock(reasoningContent);
  if (!block) {
    const trimmedReasoning = reasoningContent.trim();
    if (isJsonObject(trimmedReasoning) === "ok") {
      return {
        kind: "plan",
        source: "reasoning_recovery",
        planText: trimmedReasoning,
        chat: "",
        reasoningRecovery: {
          ...baseDiagnostic,
          accepted: true,
          extractedLength: trimmedReasoning.length,
        },
      };
    }
    if (!reasoningContent.includes(PLAN_START) && !reasoningContent.includes(PLAN_END)) return visibleRoute;
    return {
      ...visibleRoute,
      reasoningRecovery: {
        ...baseDiagnostic,
        rejectionReason: reasoningContent.includes(PLAN_START)
          ? "reasoning_plan_markers_not_delimiter_lines"
          : "reasoning_marker_mentions_only",
      },
    };
  }
  const trimmedPlan = block.inner.trim();
  const jsonCheck = isJsonObject(trimmedPlan);
  if (jsonCheck !== "ok") {
    return {
      ...visibleRoute,
      reasoningRecovery: {
        ...baseDiagnostic,
        reasoningContainsDelimiterLineStart: true,
        rejectionReason: "reasoning_plan_not_json",
        startOffset: block.startOffset,
        endOffset: block.endOffset,
        extractedLength: trimmedPlan.length,
      },
    };
  }
  return {
    kind: "plan",
    source: "reasoning_recovery",
    planText: trimmedPlan,
    chat: "",
    reasoningRecovery: {
      ...baseDiagnostic,
      reasoningContainsDelimiterLineStart: true,
      accepted: true,
      startOffset: block.startOffset,
      endOffset: block.endOffset,
      extractedLength: trimmedPlan.length,
    },
  };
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
