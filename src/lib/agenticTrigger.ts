// ---------------------------------------------------------------------------
// agenticTrigger — promote-on-signal trigger semantics for planning modes.
//
// Agentic Caveman / Code Dweller mode does NOT mean every message becomes a
// plan. But asking the model to verbalize "is this a task?" is something models
// (especially small ones) do poorly. So the gate is intentionally recall-biased:
// it FIRES the planning promotion whenever any meaningful work signal is present,
// and the model is handed a one-directional promotion attachment that presses
// toward planning. The model — not this gate — makes the final call by either
// emitting a delimited plan (it was work) or replying in prose (it chose to
// converse). False fires are cheap; the soul already knows how to converse.
//
// The real cost is a false NEGATIVE (a legitimate work request silently routed
// to chat with zero signal to the model), so the net errs toward firing. It only
// stays quiet for obvious conversational openers, definitional questions, and
// status / prior-work follow-ups that carry no work signal.
//
// Deterministic string logic only — no model classifier here. The promotion
// attachment itself lives in `agenticPlanParser.ts`.
// ---------------------------------------------------------------------------

import type { TaskBoardTask } from "../ipc/taskBoard";

/**
 * A status/progress follow-up about work that may already be running.
 *
 * Requires an interrogative shape around the status noun — a bare "status",
 * "progress", or "update" anywhere in the message is NOT enough. This keeps
 * declarative work requests like "fix the status bar color" or "update the
 * progress bar component" out of the follow-up bucket so the net can fire.
 */
export function isAgenticStatusFollowUp(text: string): boolean {
  const normalized = text.toLowerCase().replace(/\s+/g, " ").trim();
  if (!normalized) return false;
  const interrogative = /\b(what'?s|what is|where'?s|where is|how'?s|how is|hows|any|is there|give me an?)\b/;
  const statusNoun = /\b(status|progress|update)\b/;
  const localStatusQuestion =
    /\b(what'?s|what is|where'?s|where is|how'?s|how is|hows|any|is there|give me an?)\b[^.!?\n]{0,80}\b(status|progress|update)\b/.test(
      normalized,
    ) ||
    /\b(status|progress|update)\b[^.!?\n]{0,80}\b(what'?s|what is|where'?s|where is|how'?s|how is|hows|any|is there|give me an?)\b/.test(
      normalized,
    );
  return (
    /\b(how'?s|how is)\s+(it|that|this)\s+(going|coming|doing|progressing)\b/.test(normalized) ||
    /\bwhat'?s happening\b/.test(normalized) ||
    /\bwhere are we\b/.test(normalized) ||
    /\b(did it start|is it stuck|is anything running|what happened)\b/.test(normalized) ||
    // Keep the generic "any update/status?" suppressor local and short. Long
    // pasted implementation plans often contain unrelated "any" and "update"
    // tokens in distant sections; combining them suppresses real work.
    (normalized.length <= 320 && interrogative.test(normalized) && statusNoun.test(normalized)) ||
    localStatusQuestion
  );
}

/**
 * A question about what the assistant already did ("what did you change",
 * "what have you done"). Past-tense reflection, never a new work order — so it
 * suppresses the net even though it may contain a work verb like "change".
 */
function isPriorWorkQuestion(normalized: string): boolean {
  return /^(what|which|how|why)\s+(did|have|has)\s+(you|we|i)\b/.test(normalized);
}

/**
 * An obvious conversational / definitional opener: greetings, "what is …",
 * "explain …", "how does …", "why is …". These converse even when they mention
 * an artifact noun ("what is a recursive function"), so they suppress the net —
 * but ONLY when no work verb is present, so "how do I build a script" still
 * fires on "build".
 */
function isDefinitionalOpener(normalized: string): boolean {
  return (
    /^(hi|hey|hello|yo|sup|greetings|good (morning|afternoon|evening))\b/.test(normalized) ||
    /^how are you\b/.test(normalized) ||
    /^what do you think\b/.test(normalized) ||
    /^(what|what'?s|whats) (is|are|a|an)\b/.test(normalized) ||
    /^(explain|describe|tell me about)\b/.test(normalized) ||
    /^(how|why) (do|does|is|are|did|would|should|can|long|much|many)\b/.test(normalized)
  );
}

const DIRECT_WORK_VERB =
  /\b(build|create|make|write|generate|implement|add|fix|update|change|modify|refactor|edit|delete|remove|rename|move|install|configure|deploy|run|execute|test|debug|check|scan|search|find|read|parse|convert|export|import|analyze|audit|review|diagnose|optimize|clean|format)\b|\bset ?up\b/;

const SOFT_WORK_VERB = /\b(help me|can you|could you|i need|i want|i'?d like|let'?s|we should|we need)\b/;

const ARTIFACT_SIGNAL =
  /\b(file|files|folder|folders|directory|directories|repo|repository|codebase|function|functions|component|components|module|modules|class|classes|method|methods|variable|variables|config|configuration|setting|settings|database|api|endpoint|endpoints|script|scripts|tool|tools|plugin|plugins|app|apps|feature|features|page|pages|form|forms|button|buttons|table|tables|chart|charts|report|reports|document|documents|template|templates|style|styles|test|tests|spec|specs|readme|changelog)\b|[a-z]:\\|\b[\w-]+\.(ts|tsx|js|jsx|mjs|cjs|json|html|css|scss|md|txt|rs|py|toml|yaml|yml|csv|png|jpg|svg|sh|bat|ps1|log|rb|go|java|cpp)\b/;

const STATE_SIGNAL =
  /\b(broken|error|errors|bug|bugs|issue|issues|failing|missing|wrong|slow|crash|crashes|warning|warnings|exception|undefined|null|empty|duplicate)\b|\bnot working\b/;

const PLAN_DOCUMENT_SIGNAL =
  /\b(implementation plan|execution plan|agentic plan|acceptance criteria|completion criteria|verification plan|awaiting implementation review)\b|^\s*plan\s*:/m;

/**
 * Recall-biased work-signal net. Fires when ANY work verb, soft verb, artifact,
 * or state/problem signal is present — meaning "this MIGHT be work to build,"
 * not "this is definitely work." The model resolves the ambiguity via the soul.
 */
export function looksLikeAgenticWorkRequest(text: string): boolean {
  const normalized = text.toLowerCase().replace(/\s+/g, " ").trim();
  if (!normalized) return false;
  // Follow-ups about running/past work are never new work orders.
  if (isAgenticStatusFollowUp(normalized)) return false;
  if (isPriorWorkQuestion(normalized)) return false;
  const hasDirectVerb = DIRECT_WORK_VERB.test(normalized);
  const hasSoftVerb = SOFT_WORK_VERB.test(normalized);
  // Definitional openers converse — but a real work verb overrides the opener.
  if (isDefinitionalOpener(normalized) && !hasDirectVerb && !hasSoftVerb) return false;
  return (
    hasDirectVerb ||
    hasSoftVerb ||
    ARTIFACT_SIGNAL.test(normalized) ||
    STATE_SIGNAL.test(normalized) ||
    PLAN_DOCUMENT_SIGNAL.test(normalized)
  );
}

/** A question about prior task state/artifacts (not a new work request). */
export function looksLikeTaskStateFollowUp(text: string): boolean {
  const normalized = text.toLowerCase();
  return (
    isAgenticStatusFollowUp(normalized) ||
    /\b(where|what|which|show|find)\b.*\b(file|files|artifact|artifacts|deliverable|deliverables|html|output|path|paths)\b/.test(
      normalized,
    )
  );
}

export interface AgenticPlanningGateOptions {
  mode: string;
  message: string;
  tasks?: TaskBoardTask[];
}

/**
 * Whether to attach the planning promotion to this turn. Requires Agentic
 * Caveman or Code Dweller mode AND a fired work-signal net. A fire does not
 * force a plan — it presses the model toward one; the model may still converse.
 */
/**
 * PLAN-GATE-001: whether a CAVEMAN-mode turn should run the forced-choice
 * plan/direct classifier. A fire does not force plan-first; only the classifier
 * may promote the turn to the backend plan-first workflow.
 */
export function shouldRunPlanDirectClassifier(options: { mode: string; message: string }): boolean {
  if (options.mode !== "caveman") return false;
  return looksLikeAgenticWorkRequest(options.message);
}

export function shouldUsePlanFirstWorkflow(options: { mode: string; message: string }): boolean {
  return shouldRunPlanDirectClassifier(options);
}

export function shouldUseAgenticPlanning(options: AgenticPlanningGateOptions): boolean {
  if (options.mode !== "agentic" && options.mode !== "code") return false;
  if (options.tasks?.some(isNonTerminalAgenticParentTask)) return false;
  return looksLikeAgenticWorkRequest(options.message);
}

// ---------------------------------------------------------------------------
// Task-state context for status follow-ups (Electron's
// latestAgenticTaskStateContext, adapted to the Tauri task snapshot shape).
// Appended to the model payload only — never to the visible chat message.
// ---------------------------------------------------------------------------

const AGENTIC_TASK_SOURCES = new Set(["agentic-intake", "chat-agentic"]);

function taskTimestamp(task: TaskBoardTask): number {
  const last = task.stateHistory[task.stateHistory.length - 1]?.at ?? task.created;
  const parsed = Date.parse(last);
  return Number.isFinite(parsed) ? parsed : 0;
}

const NON_TERMINAL_AGENTIC_PARENT_STATUSES = new Set([
  "queued",
  "active",
  "delegated",
  "needs_planning_review",
  "pending_agent_review",
  "failed_pending_review",
  "awaiting_user_review",
  "pending_user_review",
  "blocked_pending_external_read_grant",
]);

function isNonTerminalAgenticParentTask(task: TaskBoardTask): boolean {
  return (
    (AGENTIC_TASK_SOURCES.has(task.source) || task.taskType === "agentic_parent") &&
    task.taskType === "agentic_parent" &&
    NON_TERMINAL_AGENTIC_PARENT_STATUSES.has(task.status)
  );
}

/** Compact, human-readable snapshot of the latest agentic work for the model. */
export function buildTaskStateContext(tasks: TaskBoardTask[]): string {
  const agentic = tasks
    .filter((task) => AGENTIC_TASK_SOURCES.has(task.source) || task.taskType === "agentic_parent")
    .sort((a, b) => taskTimestamp(b) - taskTimestamp(a));
  const latest = agentic.find((task) => task.taskType === "agentic_parent") ?? agentic[0];
  if (!latest) return "";
  const children = tasks.filter((task) => task.agentic?.parentTaskId === latest.taskId);
  const childLines = children.map(
    (child) => `- ${child.status}: ${child.description}${child.error ? ` (error: ${child.error})` : ""}`,
  );
  return [
    "TASK BOARD STATE CONTEXT (for answering status questions only — do not start new work):",
    `Latest agentic work: ${latest.description}`,
    `Status: ${latest.status}`,
    latest.error ? `Error: ${latest.error}` : "",
    latest.agentSummary ? `Summary: ${latest.agentSummary}` : "",
    childLines.length ? `Subtasks:\n${childLines.join("\n")}` : "",
  ]
    .filter(Boolean)
    .join("\n");
}
