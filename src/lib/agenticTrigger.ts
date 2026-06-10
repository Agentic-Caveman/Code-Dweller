// ---------------------------------------------------------------------------
// agenticTrigger — Electron-parity trigger semantics for Agentic Caveman mode.
//
// Agentic Caveman mode does NOT mean every message becomes a plan. Planning is
// a per-message decision: the mode must be on AND the message must look like a
// work request. Conversational messages, questions, and status follow-ups stay
// on the normal inference path. Ported from Electron's
// `electron/inferenceIpc.ts` (shouldUseAgenticPlanning + heuristics).
//
// Deterministic string logic only — no model classifier in this pass.
// ---------------------------------------------------------------------------

import type { TaskBoardTask } from "../ipc/taskBoard";

/** A status/progress follow-up about work that may already be running. */
export function isAgenticStatusFollowUp(text: string): boolean {
  const normalized = text.toLowerCase().replace(/\s+/g, " ").trim();
  if (!normalized) return false;
  return (
    /\b(how'?s|how is)\s+(it|that|this)\s+(going|coming|doing|progressing)\b/.test(normalized) ||
    /\b(status|progress|update|what'?s happening|where are we)\b/.test(normalized) ||
    /\b(did it start|is it stuck|is anything running|what happened)\b/.test(normalized)
  );
}

/** A work request: a work verb plus a concrete artifact/path/target. */
export function looksLikeAgenticWorkRequest(text: string): boolean {
  const normalized = text.toLowerCase();
  if (!normalized.trim()) return false;
  if (isAgenticStatusFollowUp(normalized)) return false;
  const hasWorkVerb =
    /\b(read|build|create|write|implement|fix|change|update|make|generate|run|verify|test|refactor|add|remove|diagnose|investigate)\b/.test(
      normalized,
    );
  const hasArtifactOrPath =
    /(?:[a-z]:\\|\/|\bfile\b|\bfiles\b|\bfolder\b|\bhtml\b|\bcss\b|\bjs\b|\bts\b|\btsx\b|\btxt\b|\bjson\b|\bmarkdown\b|\bmd\b|\breport\b|\bsummary\b|\blogs?\b|\bgame\b|\bapp\b|\bpage\b|\bcomponent\b|\btask\b|\bscript\b)/i.test(
      text,
    );
  return hasWorkVerb && hasArtifactOrPath;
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
}

/** Planning requires Agentic Caveman mode AND a work-request message. */
export function shouldUseAgenticPlanning(options: AgenticPlanningGateOptions): boolean {
  if (options.mode !== "agentic") return false;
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
