import { groupTitle, type ToolCall } from "./toolTimeline";
import { logicalWorkspacePath } from "./workspaceDisplayPath";
import type { ModeExperiencePolicy } from "./interactionModePolicy";

/**
 * How a tool row reads in each mode, from the same canonical row.
 *
 * The timeline mechanics (disclosure, render window, collapse on answer) are
 * untouched; this only decides the words. Caveman sees what happened as work
 * a person would describe — "Delegated work", "Accepted result" — never
 * `delegate_agent`, run ids or worker checkout paths. Agentic names the
 * workers. Code keeps the backend's exact technical summary. The canonical
 * row is never rewritten, and a "Technical details" disclosure still opens it
 * in full in every mode.
 *
 * The same layer also owns the readable meaning of a *recorded* activity, so
 * a historical row and a live row for the same action read the same way. One
 * mapping, two surfaces — see "shared activity semantics" below.
 */
export type ToolDetail = ModeExperiencePolicy["toolDetail"];

export interface ToolRenderContext {
  detail: ToolDetail;
  /** Resolves a delegated run id to its worker name ("CODING 1"). */
  runName?: (runId: string) => string | null;
}

export const TECHNICAL_TOOL_CONTEXT: ToolRenderContext = { detail: "technical" };

const KNOWN_TOOL_ACTIONS: Record<string, string> = {
  run_command: "Run",
  edit_file: "Edit",
  write_file: "Write",
  write_file_chunked: "Write",
  read_file: "Read",
  read_json: "Read",
  list_directory: "List",
  search_large_file: "Search",
};

/** One deterministic action phrase shared by live and historical tool rows. */
export function presentKnownToolAction(toolName: string, target?: string | null, fallback?: string): string {
  const verb = KNOWN_TOOL_ACTIONS[toolName.trim().toLowerCase()];
  const value = target?.trim();
  if (!verb) return fallback?.trim() || toolName.replace(/_/g, " ");
  if (value) return `${verb} ${value}`;
  return fallback?.trim() || `${verb} ${toolName === "run_command" ? "command" : "item"}`;
}

const AGENT_TOOLS = new Set([
  "delegate_agent",
  "wait_agent",
  "read_agent",
  "accept_agent",
  "message_agent",
  "stop_agent",
  "takeover_agent",
  "list_agents",
]);

export function isAgentTool(toolName: string): boolean {
  return AGENT_TOOLS.has(toolName);
}

const ARG_KEYS = ["isolation", "message", "objective", "profile", "run_id", "runId", "soul"];

/**
 * The backend renders a tool it has no dedicated label for as
 * `Used name (key=value, key=value)`. Values are free text and may contain
 * commas, so the split is on known keys, not on separators.
 */
export function parseToolSummaryArgs(summary: string | undefined): Record<string, string> {
  if (!summary) return {};
  const open = summary.indexOf("(");
  const close = summary.lastIndexOf(")");
  if (open === -1 || close <= open) return {};
  const body = summary.slice(open + 1, close);
  const pattern = new RegExp(`(?:^|,\\s*)(${ARG_KEYS.join("|")})=`, "g");
  const marks = [...body.matchAll(pattern)].map((match) => ({
    key: match[1],
    start: match.index ?? 0,
    valueStart: (match.index ?? 0) + match[0].length,
  }));
  const out: Record<string, string> = {};
  marks.forEach((mark, index) => {
    const end = index + 1 < marks.length ? marks[index + 1].start : body.length;
    const value = body.slice(mark.valueStart, end).trim();
    if (value) out[mark.key === "runId" ? "run_id" : mark.key] = value;
  });
  return out;
}

function soulName(soul: string | undefined): string | null {
  const trimmed = soul?.trim();
  if (!trimmed) return null;
  return trimmed.toLowerCase() === "default" ? "GENERALIST" : trimmed.toUpperCase();
}

function withObjective(label: string, objective: string | undefined): string {
  const text = objective?.trim();
  return text ? `${label} — ${text}` : label;
}

function humanAgentTitle(tool: ToolCall, args: Record<string, string>): string {
  switch (tool.toolName) {
    case "delegate_agent":
      return withObjective("Delegated work", args.objective);
    case "wait_agent":
      return "Waited for delegated work";
    case "read_agent":
      return "Checked delegated result";
    case "accept_agent":
      return "Accepted result";
    case "message_agent":
      return "Sent delegated work a follow-up";
    case "stop_agent":
      return "Stopped delegated work";
    case "takeover_agent":
      return "Took over delegated work";
    default:
      return "Checked on delegated work";
  }
}

function operationalAgentTitle(tool: ToolCall, args: Record<string, string>, context: ToolRenderContext): string {
  const runId = args.run_id;
  const worker = (runId ? context.runName?.(runId) : null) ?? "Worker";
  switch (tool.toolName) {
    case "delegate_agent": {
      const soul = soulName(args.soul);
      const started = soul ? `Started ${soul} worker` : "Started a worker";
      const placement = args.isolation === "required" ? " in isolated workspace" : "";
      return withObjective(`${started}${placement}`, args.objective);
    }
    case "wait_agent":
      return "Waiting on workers";
    case "read_agent":
      return `${worker} · result inspected`;
    case "accept_agent":
      return `${worker} · accepted into Main workspace`;
    case "message_agent":
      return `${worker} · correction sent`;
    case "stop_agent":
      return `${worker} · stopped`;
    case "takeover_agent":
      return `${worker} · taken over`;
    default:
      return "Checked worker roster";
  }
}

// ---------------------------------------------------------------------------
// Shared activity semantics
//
// One deterministic mapping from "what the runtime recorded" to "what a person
// would say about it", used by the live Workstation and by Runtime Logs. The
// audit's rule is that a readable row states meaning — actor + action + target
// + outcome — and never the event name, tool name, raw status or cause code.
//
// Everything here is a lookup or a small deterministic decision. Nothing
// invents a cause: an unmapped cause yields `null`, and the caller says so
// honestly instead of dressing an unknown code up as an explanation.
// ---------------------------------------------------------------------------

export type ActivityOutcome = "succeeded" | "failed" | "recovered";

/**
 * What each recorded cause actually means, in the words the audit asks for.
 *
 * A key here is a claim: the runtime wrote that code because that thing
 * happened. Adding a key without that evidence would fabricate a root cause,
 * so the set is deliberately limited to codes whose meaning the runtime
 * guarantees. Anything else returns `null`.
 */
const KNOWN_CAUSES: Record<string, string> = {
  command_failed: "The command exited unsuccessfully.",
  execution_failed: "The command exited unsuccessfully.",
  process_failed: "The command exited unsuccessfully.",
  nonzero_exit: "The command exited unsuccessfully.",
  expected_text_changed: "The edit could not be applied because the expected text had changed.",
  stale_base: "The edit could not be applied because the file changed since it was read.",
  text_not_found: "The edit could not be applied because the expected text was not found.",
  file_not_found: "The referenced file could not be found.",
  path_not_found: "The referenced folder could not be found.",
  permission_denied: "The action was declined and did not run.",
  permission_required: "The action is waiting for your approval.",
  timeout: "The action took too long and was stopped.",
  timed_out: "The action took too long and was stopped.",
  cancelled: "The action was cancelled before it finished.",
  aborted: "The action was stopped before it finished.",
  model_unavailable: "Code Dweller could not reach a model to continue.",
  no_model: "Code Dweller could not reach a model to continue.",
  validation_failed: "A recorded check did not pass.",
};

/** The readable sentence for a recorded cause, or null when it is unknown. */
export function presentReadableCause(cause?: string | null): string | null {
  const key = cause?.trim().toLowerCase();
  if (!key) return null;
  return KNOWN_CAUSES[key] ?? null;
}

/**
 * Values that are evidence, not prose.
 *
 * A recorded result may be a serialized payload (`{"background":true,...}`), a
 * handle, or a run of raw output. Printing it in a readable row explains
 * nothing and looks like corruption, so the readable layer refuses it and the
 * exact value stays in Technical details.
 */
export function isTechnicalPayload(value?: string | null): boolean {
  const text = value?.trim();
  if (!text) return true;
  if (/^[[{]/.test(text) || /"[^"]+"\s*:/.test(text)) return true;
  // A path, command or handle is technical too, but a short one is a usable
  // affected-item label; only reject the long ones that carry arguments.
  return text.length > 160;
}

/** The recorded result as a readable outcome, or null when it is evidence. */
export function presentReadableResult(result?: string | null): string | null {
  const text = result?.trim();
  if (!text || isTechnicalPayload(text)) return null;
  if (/^result not recorded$/i.test(text)) return null;
  const exit = text.match(/^exited\s+(-?\d+)$/i);
  if (exit) return `The command exited with code ${exit[1]}.`;
  return text;
}

/** What a recorded status means to a reader, never the status itself. */
export function presentReadableOutcome(input: {
  status?: string | null;
  recoveryOutcome?: string | null;
  attentionState?: string | null;
  taskOutcome?: string | null;
}): { label: string; outcome: ActivityOutcome | "cancelled" | "unknown" } {
  const lower = (value?: string | null) => value?.trim().toLowerCase() ?? "";
  const recovery = lower(input.recoveryOutcome);
  const attention = lower(input.attentionState);
  const task = lower(input.taskOutcome);
  const status = lower(input.status);

  if ([task, status].some((value) => value.includes("cancel"))) return { label: "Cancelled", outcome: "cancelled" };
  if (recovery === "recovered") return { label: "Recovered", outcome: "recovered" };
  if (attention === "needs_attention" || recovery === "unresolved") {
    return { label: "Needs attention", outcome: "failed" };
  }
  if (task === "answered") return { label: "Answered", outcome: "succeeded" };
  if (["completed", "complete", "success", "succeeded", "done", "answered"].includes(task)) {
    return { label: "Completed", outcome: "succeeded" };
  }
  if (["failed", "failure", "error", "blocked"].includes(task) || status === "failed" || status === "error") {
    return { label: "Failed", outcome: "failed" };
  }
  if (["success", "succeeded", "ok", "completed"].includes(status)) {
    return { label: "Succeeded", outcome: "succeeded" };
  }
  // "Recorded" is not a verdict. A missing finalization record must not read
  // as a quiet success, so the default stays explicitly unknown.
  return { label: "Outcome unknown", outcome: "unknown" };
}

/**
 * Whether a failure is still outstanding.
 *
 * Two rules the audit insists on need one definition in one place: an
 * unresolved problem must never look resolved just because a final answer
 * arrived, and a failed attempt followed by a success must read as recovered.
 * The readable row, the row badge and the Issues view all answer from this.
 */
export function isUnresolvedActivity(input: {
  recoveryOutcome?: string | null;
  attentionState?: string | null;
  taskOutcome?: string | null;
  status?: string | null;
}): boolean {
  const lower = (value?: string | null) => value?.trim().toLowerCase() ?? "";
  if (lower(input.recoveryOutcome) === "recovered") return false;
  if (lower(input.attentionState) === "needs_attention") return true;
  if (lower(input.recoveryOutcome) === "unresolved") return true;
  if (["failed", "failure", "error", "blocked"].includes(lower(input.taskOutcome))) return true;
  return ["failed", "failure", "error"].includes(lower(input.status));
}

/** Repository questions, answered in the reader's language. */
const REPOSITORY_CHECKS: Record<string, { done: string; failed: string }> = {
  git_diff: { done: "Checked repository changes", failed: "Repository check failed" },
  git_status: { done: "Checked repository status", failed: "Repository check failed" },
  git_branch: { done: "Checked the current branch", failed: "Repository check failed" },
  git_log: { done: "Read the commit history", failed: "Repository check failed" },
  git_blame: { done: "Checked who changed a line", failed: "Repository check failed" },
  git_show: { done: "Inspected a committed change", failed: "Repository check failed" },
};

/**
 * Shell commands, described by the work they do. Ordered: the first match
 * wins, so the compound "status + branch + diff --check" check is recognised
 * as one repository-integrity check before the individual git patterns below.
 */
const COMMAND_READINGS: Array<{ pattern: RegExp; done: string }> = [
  { pattern: /\bgit\s+status\b|\bgit\s+branch\s+--show-current\b|\bgit\s+diff\s+--check\b/i, done: "Checked repository status and diff integrity" },
  { pattern: /\bgit\s+diff\b/i, done: "Checked repository changes" },
  { pattern: /\bgit\s+status\b/i, done: "Checked repository status" },
  { pattern: /\bgit\s+log\b/i, done: "Read the commit history" },
  { pattern: /\bgit\s+branch\b/i, done: "Checked the current branch" },
  { pattern: /\bgit\s+add\b/i, done: "Staged changes" },
  { pattern: /\bgit\s+commit\b/i, done: "Committed changes" },
  { pattern: /\bgit\s+(push|pull|fetch)\b/i, done: "Synced with the remote" },
  { pattern: /\b(bun\s+test|vitest|jest|pytest|cargo\s+test|go\s+test)\b/i, done: "Ran the test suite" },
  { pattern: /\b(cargo\s+(build|check|clippy)|tsc\b|vite\s+build|bun\s+run\s+build)\b/i, done: "Built and checked the project" },
  { pattern: /\bgit\s+worktree\b/i, done: "Prepared a workspace checkout" },
];

/** File and inspection tools, in the tense the outcome requires. */
const FILE_ACTIONS: Record<string, { done: string; failed: string; needsTarget: boolean }> = {
  edit_file: { done: "Updated", failed: "Couldn’t update", needsTarget: true },
  apply_patch: { done: "Updated", failed: "Couldn’t update", needsTarget: true },
  write_file: { done: "Created", failed: "Couldn’t create", needsTarget: true },
  write_file_chunked: { done: "Created", failed: "Couldn’t create", needsTarget: true },
  read_file: { done: "Read", failed: "Couldn’t read", needsTarget: true },
  read_json: { done: "Read", failed: "Couldn’t read", needsTarget: true },
  read_large_file_range: { done: "Read", failed: "Couldn’t read", needsTarget: true },
  search_large_file: { done: "Searched", failed: "Couldn’t search", needsTarget: false },
  search_files: { done: "Searched", failed: "Couldn’t search", needsTarget: false },
  context_search: { done: "Searched", failed: "Couldn’t search", needsTarget: false },
  list_directory: { done: "Listed", failed: "Couldn’t list", needsTarget: true },
  watch_file: { done: "Watched", failed: "Couldn’t watch", needsTarget: true },
  git_status: { done: "Checked repository status", failed: "Repository check failed", needsTarget: false },
  git_diff: { done: "Checked repository changes", failed: "Repository check failed", needsTarget: false },
  git_log: { done: "Read the commit history", failed: "Repository check failed", needsTarget: false },
  git_branch: { done: "Checked the current branch", failed: "Repository check failed", needsTarget: false },
  runtime_doctor_report: { done: "Checked runtime health", failed: "Couldn’t read runtime health", needsTarget: false },
};

/** A path that reads as a project file rather than a checkout location. */
function presentTarget(target?: string | null): string | null {
  const text = target?.trim();
  if (!text) return null;
  if (isTechnicalPayload(text)) return null;
  return logicalWorkspacePath(text);
}

export interface ActivityActionInput {
  action?: string | null;
  target?: string | null;
  outcome: ActivityOutcome | "cancelled";
}

/**
 * The readable headline for one recorded action.
 *
 * This is the single place that decides what an action is called, so a live
 * tool row and a historical activity row cannot drift apart. An action this
 * layer does not recognise gets an honest generic sentence rather than its
 * protocol name.
 */
export function presentActivityTitle(input: ActivityActionInput, fallback?: string): string {
  const action = input.action?.trim().toLowerCase() ?? "";
  const target = presentTarget(input.target);
  const failed = input.outcome === "failed";

  const repository = REPOSITORY_CHECKS[action];
  if (repository) return failed ? repository.failed : repository.done;

  if (action === "run_command" || action === "flint" || action === "command") {
    const command = input.target?.trim();
    if (command) {
      const reading = COMMAND_READINGS.find((entry) => entry.pattern.test(command));
      if (reading) return reading.done;
    }
    return failed ? "Couldn’t run the command" : "Ran a command";
  }

  const file = FILE_ACTIONS[action];
  if (file) {
    const verb = failed ? file.failed : file.done;
    if (target) return `${verb} ${target}`;
    if (file.needsTarget) return failed ? `${verb} the file` : `${verb} a file`;
    return verb;
  }

  if (action === "delegate_agent") return "Delegated work";
  if (action === "read_agent") return "Checked delegated result";
  if (action === "accept_agent") return "Accepted result";
  if (action === "wait_agent") return "Waited for delegated work";

  // Nothing here knows what this action was. Say that, rather than printing
  // the protocol name and calling it a description.
  return failed ? "A runtime operation failed" : fallback?.trim() || "A runtime operation ran";
}

/**
 * The live row's target.
 *
 * A tool call usually carries a structured `path` or `commandPreview`, but some
 * arrive with only the backend's own summary (`Edit main.rs`). Reading the
 * summary's trailing token keeps that row specific — "Updated main.rs" rather
 * than the vague "Updated a file" a structured-target-only projection gives.
 */
function toolTarget(tool: ToolCall): string | undefined {
  const structured = tool.target.commandPreview ?? tool.target.path ?? tool.target.url ?? tool.target.query;
  if (structured?.trim()) return structured;
  const summary = tool.target.summary?.trim();
  if (!summary) return undefined;
  const lastWord = summary.split(/\s+/).pop();
  // Only a bare target, never a sentence or an argument list.
  return lastWord && !/\s/.test(lastWord) && !/^[([{<]$/.test(lastWord) ? lastWord : undefined;
}

/** The row's headline in this mode. `fallback` is the technical label. */
export function presentToolTitle(tool: ToolCall, fallback: string, context: ToolRenderContext): string {
  if (context.detail === "technical") return fallback;
  if (isAgentTool(tool.toolName)) {
    const args = parseToolSummaryArgs(tool.target.summary);
    return context.detail === "human"
      ? humanAgentTitle(tool, args)
      : operationalAgentTitle(tool, args, context);
  }
  const target = toolTarget(tool);
  const failed = tool.status === "failed";
  const readable = presentActivityTitle(
    { action: tool.toolName, target: target ?? null, outcome: failed ? "failed" : "succeeded" },
    fallback,
  );
  // A tool this layer has no phrase for keeps the backend's own summary; that
  // is better than an invented sentence. `presentActivityTitle` echoes the
  // fallback rather than inventing one, so a match here means "not described".
  return readable === fallback ? presentKnownToolAction(tool.toolName, target, fallback) : readable;
}

/** A group heading. Delegation reads as work with others; the rest keeps the
 *  existing per-kind heading ("Ran 2 commands / Read 3 files"). */
export function presentGroupTitle(tools: ToolCall[], fallback: string, context: ToolRenderContext): string {
  if (context.detail === "technical") return fallback;
  const agentCalls = tools.filter((tool) => isAgentTool(tool.toolName));
  if (agentCalls.length === 0) return fallback;
  const rest = tools.filter((tool) => !isAgentTool(tool.toolName));
  const delegated = context.detail === "human" ? "Worked with delegated tasks" : "Coordinated workers";
  return rest.length > 0 ? `${delegated} / ${groupTitle(rest)}` : delegated;
}

/** The whole block's heading. */
export function presentTaskWorkLabel(toolCount: number, context: ToolRenderContext): string {
  if (context.detail === "human") return `Work · ${toolCount} ${toolCount === 1 ? "step" : "steps"}`;
  if (context.detail === "operational") return `Task work · ${toolCount} ${toolCount === 1 ? "action" : "actions"}`;
  return `Task work · ${toolCount} ${toolCount === 1 ? "tool call" : "tool calls"}`;
}

/** The deepest disclosure keeps every canonical field in every mode. */
export function technicalDetailsLabel(context: ToolRenderContext): string {
  return context.detail === "technical" ? "Raw" : "Technical details";
}

export interface PresentedEntry {
  label: string;
  value: string;
}

/**
 * The always-visible detail lines of an expanded row. Outside Code the
 * physical location a command ran from and a worker checkout's path are
 * provenance, not content: the path reads as the project path, and the rest
 * stays in Technical details.
 */
export function presentPrimaryEntry(entry: PresentedEntry, context: ToolRenderContext): PresentedEntry | null {
  if (context.detail === "technical") return entry;
  if (entry.label === "Runs from") return null;
  if (entry.label === "Path") return { ...entry, value: logicalWorkspacePath(entry.value) };
  return entry;
}

/** Local wall-clock time. The readable layer never prints an ISO timestamp. */
export function presentReadableTime(value?: string | null): string | null {
  const text = value?.trim();
  if (!text) return null;
  const date = new Date(text);
  if (Number.isNaN(date.getTime())) return null;
  return date.toLocaleTimeString([], { hour: "numeric", minute: "2-digit", second: "2-digit" });
}

/** "31s" / "2m 5s" — elapsed time in the units a person would use. */
export function presentReadableDuration(durationMs?: number | null): string | null {
  const value = durationMs;
  if (value == null || !Number.isFinite(value) || value < 0) return null;
  const seconds = Math.round(value / 1000);
  if (seconds < 1) return "under a second";
  if (seconds < 60) return `${seconds} seconds`;
  const minutes = Math.floor(seconds / 60);
  const rest = seconds % 60;
  if (minutes < 60) return rest ? `${minutes}m ${rest}s` : `${minutes} minutes`;
  const hours = Math.floor(minutes / 60);
  return `${hours}h ${minutes % 60}m`;
}

/**
 * What "something needs attention" should say.
 *
 * The runtime records attention as an opaque id, and the id used to be
 * printed as the summary. A reader cannot act on `background-job:cmd-...`.
 * This prefers the attention record's own human title, then resolves the id
 * against the activities that are actually loaded, and only then admits that
 * the log does not say what the problem was.
 */
export function presentAttentionSummary(
  records: unknown[] | undefined,
  resolveFromActivity: (id: string) => string | null,
): string {
  for (const record of records ?? []) {
    if (!record || typeof record !== "object") continue;
    const candidate = record as Record<string, unknown>;
    for (const key of ["title", "bodyPreview", "summary"]) {
      const value = candidate[key];
      if (typeof value === "string" && value.trim() && !isTechnicalPayload(value)) return value.trim();
    }
  }
  for (const record of records ?? []) {
    if (!record || typeof record !== "object") continue;
    const candidate = record as Record<string, unknown>;
    const id = candidate.attentionId;
    if (typeof id !== "string" || !id.trim()) continue;
    const resolved = resolveFromActivity(id.trim());
    if (resolved) return resolved;
  }
  return "An unresolved runtime issue was recorded";
}
