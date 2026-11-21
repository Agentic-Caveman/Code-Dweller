import type { InteractionMode } from "../stores/chatHistoryStore";
import type { AgentRunSession, RunResultState, RunStatus, WorkerResultSourceDisposition } from "../ipc/agentRuns";
import type { PlanTask } from "../ipc/planGate";
import type { ModeExperiencePolicy } from "./interactionModePolicy";
import { parseSourceReference } from "./sourceReference";

/**
 * The Workspace panel as a projection of what this session is doing now.
 *
 * The panel used to be a fixed inventory — Environment, Changes, Background
 * Processes, Subagents, Sources, Inputs, Files, Artifacts, Workstation — so an
 * idle session showed nine rows of "0" and "none". Here a section exists only
 * when its content means something: an active or actionable worker, a real
 * change, a real source, a real output, a real plan task list.
 *
 * Three rules keep it honest:
 * - a simplified mode never simplifies away a decision boundary: "ready to
 *   review", "applied to workspace", "ready to apply to project" and "project
 *   files changed" are different states and keep different words;
 * - unresolved decisions, failures with work still to review, conflicts,
 *   fallout and blockers show in every mode; failures without pending work
 *   decay to history;
 * - a failed read is "unavailable", a retained old read is "stale", and
 *   neither is ever rendered as zero.
 *
 * Pure: the pane gathers authoritative state (source map in the plan, §4.4),
 * this decides what is worth showing and how it reads. It never authorizes or
 * mutates anything.
 */

export type LoadState = "loading" | "ready" | "unavailable" | "stale";

export interface Loadable<T> {
  state: LoadState;
  /** The last good value; kept only when `state` is ready or stale. */
  value: T | null;
}

export type WorkspaceSectionId =
  | "progress"
  | "subagents"
  | "changes"
  | "git"
  | "inputs"
  | "sources"
  | "outputs";

export type WorkspaceAttention = "normal" | "action_required" | "error";

export type WorkspaceRowTone = "live" | "attention" | "error" | "done" | "muted";

export type WorkspaceRowAction =
  | { kind: "open_run"; runId: string }
  | { kind: "open_diff" }
  | { kind: "open_branch" }
  | { kind: "open_git" }
  | { kind: "open_source"; sourceId: string }
  | { kind: "expand_sources" }
  | { kind: "open_output"; key: string };

export interface WorkspacePanelRow {
  id: string;
  label: string;
  detail?: string;
  tone?: WorkspaceRowTone;
  attention: WorkspaceAttention;
  action?: WorkspaceRowAction;
  stats?: { added: number; removed: number };
}

export interface WorkspacePanelSection {
  id: WorkspaceSectionId;
  title: string;
  summary?: string;
  attention: WorkspaceAttention;
  /** Mode default, already raised by attention. The user's own open/closed
   *  choice for this session wins over it in the renderer. */
  defaultOpen: boolean;
  rows: WorkspacePanelRow[];
  /** Completed, fully resolved history, kept discoverable but out of the live
   *  area. Absent in Caveman, where history lives in the turn record. */
  history?: WorkspacePanelRow[];
  /** Sections with more than three compact rows can reveal their full rows. */
  expandable?: { expanded: boolean; hiddenCount: number };
}

export interface WorkspaceEscalation {
  activeRuns: number;
  label: string;
  actionLabel: string;
}

export interface WorkspacePanelModel {
  sections: WorkspacePanelSection[];
  /** Caveman's invitation to the automation view; never an automatic switch. */
  escalation: WorkspaceEscalation | null;
}

// ---------------------------------------------------------------------------
// Input
// ---------------------------------------------------------------------------

export type MainPlacement = "direct" | "isolated" | "takeover" | "unassigned";

export interface MainFinalizationInput {
  state: "ready" | "in_progress" | "conflict" | "completed";
  canIntegrate: boolean;
  conflictPaths: string[];
  blockers: string[];
}

export interface WorkspaceTruthInput {
  placement: MainPlacement;
  takeoverRunName?: string | null;
  finalization: MainFinalizationInput | null;
}

export interface WorkspaceRunInput {
  id: string;
  /** Backend-owned identity, e.g. "CODING 1". */
  displayName: string;
  status: RunStatus;
  integrationState?: string | null;
  sourceDisposition?: WorkerResultSourceDisposition | null;
  resultState?: RunResultState | null;
  conflictPaths?: string[] | null;
  falloutUnresolved?: boolean;
  cleanupFailed?: boolean;
  truthUnavailable?: boolean;
  /** Worker writes into its own private checkout. */
  privateWorkspace?: boolean;
}

export type WorkspaceSourceKind = "citation" | "document" | "image" | "painting" | "browser-element" | "folder" | "other";

export interface WorkspaceSourceInput {
  id: string;
  label: string;
  kind: WorkspaceSourceKind;
  detail?: string;
  overviewLabel?: string;
  /** A citation can be opened in place; attachments are listed only. */
  openable: boolean;
}

export interface WorkspaceInputInput {
  id: string;
  label: string;
  kind: Exclude<WorkspaceSourceKind, "citation">;
}

export interface WorkspaceOutputInput {
  /** The Artifacts panel's key for this output, e.g. `file:E:\…\report.md`. */
  key: string;
  label: string;
}

export interface WorkspaceProjectionInput {
  project: { label: string | null; branch: string | null };
  workspace: Loadable<WorkspaceTruthInput>;
  runs: Loadable<WorkspaceRunInput[]>;
  /** This session's edit ledger, as distinct files. */
  edits: { pendingFiles: number; appliedFiles: number; added: number; removed: number };
  /** Files git reports changed in the effective working tree. */
  /** null when the selected project is not a Git repository. */
  git: Loadable<{ changedFiles: number }> | null;
  /** The live diff's current line totals, independent of the session edit ledger. */
  liveDiff?: Loadable<{ added: number; removed: number }>;
  inputs: WorkspaceInputInput[];
  sources: Loadable<WorkspaceSourceInput[]>;
  outputs: WorkspaceOutputInput[];
  /** The session's structured plan tasks, when a real task list exists. */
  plan: { tasks: PlanTask[]; currentTaskId: string | null } | null;
  /** Session-scoped choice: show the whole task list rather than the window. */
  progressExpanded: boolean;
  /** Per-section expansion state for rows beyond each compact overview. */
  expandedSections?: Partial<Record<WorkspaceSectionId, boolean>>;
  /** Only used for the Code-only pre-bind working tree reading. */
  mode: InteractionMode;
}

// ---------------------------------------------------------------------------
// Small helpers
// ---------------------------------------------------------------------------

function plural(count: number, singular: string, pluralForm = `${singular}s`): string {
  return `${count} ${count === 1 ? singular : pluralForm}`;
}

const ATTENTION_RANK: Record<WorkspaceAttention, number> = { normal: 0, action_required: 1, error: 2 };

function strongest(rows: WorkspacePanelRow[]): WorkspaceAttention {
  return rows.reduce<WorkspaceAttention>(
    (worst, row) => (ATTENTION_RANK[row.attention] > ATTENTION_RANK[worst] ? row.attention : worst),
    "normal",
  );
}

function toneFor(attention: WorkspaceAttention): WorkspaceRowTone | undefined {
  return attention === "error" ? "error" : attention === "action_required" ? "attention" : undefined;
}

function unavailableRow(id: string, label: string): WorkspacePanelRow {
  return { id, label, tone: "error", attention: "error" };
}

function staleRow(id: string, label: string): WorkspacePanelRow {
  return { id, label, tone: "muted", attention: "normal" };
}

// ---------------------------------------------------------------------------
// Subagent lifecycle
// ---------------------------------------------------------------------------

export type RunLifecycle = "active" | "actionable" | "historical";

export interface RunClassification {
  lifecycle: RunLifecycle;
  attention: WorkspaceAttention;
  /** Plain status, for Caveman. */
  human: string;
  /** Operational status, for the automation and code views. */
  operational: string;
}

const RESOLVED_RESULTS: ReadonlySet<string> = new Set(["accepted", "discarded"]);

/**
 * Whether a run belongs in the live Workspace, from backend truth only.
 * Active work and anything waiting on a decision or broken surfaces itself;
 * completed, fully resolved work is history.
 */
export function classifyRun(run: WorkspaceRunInput): RunClassification {
  if (run.truthUnavailable) {
    return { lifecycle: "actionable", attention: "error", human: "status unavailable", operational: "status unavailable" };
  }
  if (run.integrationState === "conflict") {
    return { lifecycle: "actionable", attention: "error", human: "needs conflict resolution", operational: "integration conflict" };
  }
  if (run.falloutUnresolved) {
    return { lifecycle: "actionable", attention: "error", human: "needs attention", operational: "unresolved fallout" };
  }
  if (run.cleanupFailed) {
    return { lifecycle: "actionable", attention: "error", human: "needs attention", operational: "cleanup failed" };
  }
  if (run.integrationState === "integrating") {
    return { lifecycle: "active", attention: "normal", human: "applying changes", operational: "integrating" };
  }
  switch (run.status) {
    case "working":
      return { lifecycle: "active", attention: "normal", human: "working", operational: "working" };
    case "waiting_capacity":
      return { lifecycle: "active", attention: "normal", human: "queued", operational: "queued" };
    case "correcting":
      return { lifecycle: "active", attention: "normal", human: "revising", operational: "correcting" };
    case "ready_for_review":
      return { lifecycle: "actionable", attention: "action_required", human: "complete", operational: "ready for review" };
    case "waiting_for_parent":
      return { lifecycle: "actionable", attention: "action_required", human: "has a question", operational: "waiting for Main" };
    case "failed": {
      const resolved = RESOLVED_RESULTS.has(run.resultState ?? "") || run.integrationState === "released";
      if (resolved || run.sourceDisposition !== "pending_private_integration") {
        return { lifecycle: "historical", attention: "normal", human: "failed", operational: "failed" };
      }
      return { lifecycle: "actionable", attention: "error", human: "failed", operational: "failed" };
    }
    case "stopped": {
      const unreviewed = run.sourceDisposition === "pending_private_integration"
        && !RESOLVED_RESULTS.has(run.resultState ?? "")
        && run.integrationState !== "released";
      return unreviewed
        ? { lifecycle: "actionable", attention: "action_required", human: "stopped with changes to review", operational: "stopped · changes unreviewed" }
        : { lifecycle: "historical", attention: "normal", human: "stopped", operational: "stopped" };
    }
    case "taken_over":
      return { lifecycle: "historical", attention: "normal", human: "taken over", operational: "taken over" };
    case "completed":
      return { lifecycle: "historical", attention: "normal", human: "completed", operational: "completed" };
  }
}

/** The backend's run projection, reduced to what lifecycle and change truth need. */
export function toWorkspaceRunInput(session: AgentRunSession): WorkspaceRunInput {
  const run = session.run;
  const workspaceKind = run.detail?.workspace?.kind ?? null;
  return {
    id: session.sessionId,
    displayName: run.displayName,
    status: run.status,
    integrationState: run.integrationState ?? null,
    sourceDisposition: run.detail?.result.sourceDisposition ?? null,
    resultState: run.detail?.result.state ?? null,
    conflictPaths: run.conflictPaths ?? null,
    falloutUnresolved: run.fallout?.disposition === "unresolved",
    cleanupFailed: run.cleanup?.status === "failed",
    truthUnavailable: Boolean(run.workerTruthUnavailable) || workspaceKind === "workspace_unavailable",
    privateWorkspace: workspaceKind === "private_worker" || workspaceKind === "private_worker_taken_over",
  };
}

/**
 * The Workspace toggle's dot is an attention indicator, not a content
 * indicator. Finished runs and plans remain discoverable without lighting it.
 */
export function workspaceToggleAttention(input: {
  runs: WorkspaceRunInput[];
  tasks: PlanTask[];
  pendingFiles: number;
}): WorkspaceAttention {
  let worst: WorkspaceAttention = "normal";
  for (const run of input.runs) {
    const status = classifyRun(run);
    if (status.lifecycle !== "historical" && ATTENTION_RANK[status.attention] > ATTENTION_RANK[worst]) {
      worst = status.attention;
    }
  }
  for (const task of input.tasks) {
    const attention: WorkspaceAttention =
      task.status === "error" ? "error" : task.status === "blocked" ? "action_required" : "normal";
    if (ATTENTION_RANK[attention] > ATTENTION_RANK[worst]) worst = attention;
  }
  if (input.pendingFiles > 0 && ATTENTION_RANK[worst] < ATTENTION_RANK.action_required) {
    worst = "action_required";
  }
  return worst;
}

/**
 * Where a run's changes stand, for its evidence card: awaiting review, landed,
 * or conflicting. Null when the projection does not say — the card then makes
 * no claim about landing.
 */
export function evidenceDisposition(run: WorkspaceRunInput | null | undefined): "pending_review" | "applied" | "conflict" | null {
  if (!run) return null;
  if (run.integrationState === "conflict") return "conflict";
  if (run.sourceDisposition === "pending_private_integration" && !RESOLVED_RESULTS.has(run.resultState ?? "")) {
    return run.integrationState === "integrated" ? "applied" : "pending_review";
  }
  if (
    run.sourceDisposition === "already_in_effective_workspace" ||
    run.integrationState === "integrated" ||
    run.resultState === "accepted"
  ) {
    return "applied";
  }
  return null;
}

/**
 * "CODING 1" → "Coding task". The worker's soul is how Caveman tells two
 * delegated jobs apart; ordinals and soul enums are automation vocabulary.
 */
export function humanRunLabel(displayName: string): string {
  const soul = displayName.trim().match(/^([A-Za-z]+)(?:\s+\d+)?$/)?.[1];
  if (!soul) return "Delegated task";
  const word = soul.toLowerCase();
  if (word === "generalist" || word === "default") return "General task";
  if (word === "research") return "Research task";
  if (word === "writer") return "Writing task";
  if (word === "browser") return "Browser task";
  return `${word.charAt(0).toUpperCase()}${word.slice(1)} task`;
}

// ---------------------------------------------------------------------------
// Truthful change facts (§4.1)
// ---------------------------------------------------------------------------

type ChangeFact = WorkspacePanelRow & { mainWorkspace?: boolean };

function workerChangeFacts(runs: WorkspaceRunInput[], chat: boolean): ChangeFact[] {
  const facts: ChangeFact[] = [];
  for (const run of runs) {
    const who = chat ? "" : `${run.displayName} `;
    if (run.integrationState === "conflict") {
      const paths = run.conflictPaths?.length ?? 0;
      facts.push({
        id: `run:${run.id}:conflict`,
        label: chat ? "Changes need conflict resolution" : `${who}changes need conflict resolution`,
        detail: !chat && paths > 0 ? plural(paths, "file") : undefined,
        tone: "error",
        attention: "error",
        action: { kind: "open_run", runId: run.id },
      });
      continue;
    }
    if (classifyRun(run).lifecycle === "historical") continue;
    if (run.integrationState === "integrating") {
      facts.push({
        id: `run:${run.id}:integrating`,
        label: chat ? "Applying delegated changes" : `${who}changes integrating`,
        attention: "normal",
        tone: "live",
      });
      continue;
    }
    if (run.sourceDisposition === "pending_private_integration" && !RESOLVED_RESULTS.has(run.resultState ?? "")) {
      facts.push({
        id: `run:${run.id}:review`,
        label: chat ? "Changes ready to review" : `${who}changes ready to review`,
        tone: "attention",
        attention: "action_required",
        action: { kind: "open_run", runId: run.id },
      });
      continue;
    }
    // Once delegated edits are in the effective workspace, Live Diff is the
    // useful surface. Do not duplicate it with bookkeeping prose such as
    // "changes applied to workspace".
  }
  return facts;
}

function mainChangeFacts(input: WorkspaceProjectionInput, policy: ModeExperiencePolicy): ChangeFact[] {
  const office = policy.workspaceInterface === "office";
  const coding = policy.workspaceInterface === "coding";
  const facts: ChangeFact[] = [];
  const { edits, workspace, git } = input;

  if (edits.pendingFiles > 0) {
    facts.push({
      id: "main:proposals",
      label: office ? "Changes ready to review" : `${plural(edits.pendingFiles, "proposal")} ready to review`,
      tone: "attention",
      attention: "action_required",
      action: { kind: "open_diff" },
    });
  }

  if (workspace.state === "unavailable") {
    facts.push(unavailableRow("main:workspace-unavailable", "Workspace status unavailable"));
    return facts;
  }
  if (workspace.state === "stale") {
    facts.push(staleRow("main:workspace-stale", "Workspace status may be out of date"));
  }
  const truth = workspace.value;
  if (!truth) return facts;

  const inProject = truth.placement === "direct" || (truth.placement === "unassigned" && coding);
  const gitRead = git?.state === "ready" || git?.state === "stale";
  const gitChanged = gitRead ? git?.value?.changedFiles ?? 0 : 0;
  const gitMatters = git !== null && Boolean(input.project.label) && (truth.placement !== "unassigned" || inProject);
  if (gitMatters && git) {
    if (git.state === "unavailable") facts.push(unavailableRow("main:git-unavailable", "Git status unavailable"));
    if (git.state === "stale") facts.push(staleRow("main:git-stale", "Git status may be out of date"));
  }
  if (policy.promoteLiveDiff && !policy.promoteGit && gitMatters && gitChanged > 0) {
    facts.push({
      id: "main:changes",
      label: "Changes",
      attention: "normal",
      action: { kind: "open_diff" },
    });
  }

  const final = truth.placement === "isolated" ? truth.finalization : null;
  const hasMainChanges = gitChanged > 0 || edits.appliedFiles > 0;
  if (final) {
    if (final.state === "conflict") {
      facts.push({
        id: "main:finalize-conflict",
        label: "Changes need conflict resolution",
        detail: !office && final.conflictPaths.length > 0 ? plural(final.conflictPaths.length, "file") : undefined,
        tone: "error",
        attention: "error",
        mainWorkspace: true,
      });
    } else if (final.state === "in_progress") {
      facts.push({ id: "main:finalizing", label: "Applying to project", tone: "live", attention: "normal", mainWorkspace: true });
    } else if (final.state === "ready" && hasMainChanges && (final.canIntegrate || final.blockers.length > 0)) {
      facts.push({
        id: "main:finalize",
        label: "Ready to apply to project",
        tone: "attention",
        attention: "action_required",
        mainWorkspace: true,
      });
    }
    if (final.state === "ready" && hasMainChanges) final.blockers.forEach((blocker, index) => {
      facts.push({
        id: `main:blocker:${index}`,
        label: office ? "Delegated work must finish before applying" : blocker,
        tone: "attention",
        attention: "action_required",
        mainWorkspace: true,
      });
    });
  }
  return facts;
}

// ---------------------------------------------------------------------------
// Plan progress (§4.7)
// ---------------------------------------------------------------------------

export interface PlanProgressWindow {
  visible: PlanTask[];
  total: number;
  completed: number;
  complete: boolean;
  hiddenCount: number;
}

export const PROGRESS_WINDOW = 4;

/**
 * The compact task list is a rolling window of at most four tasks in plan
 * order: it starts at the current task, so a finished task falls off the top
 * as the next one begins, and it never refills with finished work. A finished
 * plan shows its last four tasks. Expanded, it is the whole list.
 */
export function planProgressWindow(tasks: PlanTask[], currentTaskId: string | null, expanded: boolean): PlanProgressWindow {
  const completed = tasks.filter((task) => task.status === "done").length;
  const complete = tasks.length > 0 && completed === tasks.length;
  let visible: PlanTask[];
  if (expanded) {
    visible = tasks;
  } else if (complete) {
    visible = tasks.slice(Math.max(0, tasks.length - PROGRESS_WINDOW));
  } else {
    const indexOf = (predicate: (task: PlanTask) => boolean) => tasks.findIndex(predicate);
    const candidates = [
      currentTaskId ? indexOf((task) => task.id === currentTaskId) : -1,
      indexOf((task) => task.status === "in_progress"),
      indexOf((task) => task.status !== "done"),
    ];
    // The current task always leads. Near the end the window shrinks rather
    // than backfilling finished tasks above it; those live in the completed
    // count.
    const start = candidates.find((index) => index >= 0) ?? 0;
    visible = tasks.slice(start, start + PROGRESS_WINDOW);
  }
  return { visible, total: tasks.length, completed, complete, hiddenCount: tasks.length - visible.length };
}

function taskRow(task: PlanTask, currentTaskId: string | null): WorkspacePanelRow {
  const status = task.status;
  const attention: WorkspaceAttention = status === "error" ? "error" : status === "blocked" ? "action_required" : "normal";
  const tone: WorkspaceRowTone =
    status === "done" ? "done"
      : status === "error" ? "error"
        : status === "blocked" ? "attention"
          : status === "in_progress" || task.id === currentTaskId ? "live"
            : "muted";
  return { id: `task:${task.id}`, label: task.label, tone, attention };
}

// ---------------------------------------------------------------------------
// The projection
// ---------------------------------------------------------------------------

const ESCALATION_THRESHOLD = 2;

const ROW_WINDOW = 3;

function boundedRows<T>(rows: T[], expanded: boolean): { rows: T[]; expandable?: { expanded: boolean; hiddenCount: number } } {
  const hiddenCount = Math.max(0, rows.length - ROW_WINDOW);
  return {
    rows: expanded ? rows : rows.slice(0, ROW_WINDOW),
    expandable: rows.length > ROW_WINDOW
      ? { expanded, hiddenCount: expanded ? 0 : hiddenCount }
      : undefined,
  };
}

function compactSourceLabel(label: string): string {
  const normalized = label.replace(/\\/g, "/");
  const filename = normalized.split("/").filter(Boolean).pop();
  if (/^[A-Za-z]:\//.test(normalized) || normalized.startsWith("/")) return filename ?? label;
  try {
    const hostname = new URL(label).hostname;
    if (hostname) return hostname.replace(/^www\./i, "");
  } catch {}
  return filename ?? label;
}

function section(
  id: WorkspaceSectionId,
  title: string,
  rows: WorkspacePanelRow[],
  modeDefaultOpen: boolean,
  extra: Partial<WorkspacePanelSection> = {},
): WorkspacePanelSection {
  const attention = extra.attention ?? strongest(rows);
  return {
    id,
    title,
    attention,
    // Unresolved attention opens a section; the mode default does the rest.
    defaultOpen: attention !== "normal" || modeDefaultOpen,
    rows,
    ...extra,
  };
}

export function projectWorkspacePanel(
  input: WorkspaceProjectionInput,
  policy: ModeExperiencePolicy,
): WorkspacePanelModel {
  const office = policy.workspaceInterface === "office";
  const coding = policy.workspaceInterface === "coding";
  const expanded = (id: WorkspaceSectionId) => input.expandedSections?.[id] ?? false;
  const sections = new Map<WorkspaceSectionId, WorkspacePanelSection>();

  if (input.plan && input.plan.tasks.length > 0) {
    const progressExpanded = input.progressExpanded;
    const window = planProgressWindow(input.plan.tasks, input.plan.currentTaskId, progressExpanded);
    const visibleCompleted = window.visible.filter((task) => task.status === "done").length;
    const hiddenCompleted = Math.max(0, window.completed - visibleCompleted);
    const completedRow: WorkspacePanelRow[] = !progressExpanded && hiddenCompleted > 0
      ? [{ id: "progress:completed", label: `${hiddenCompleted} completed`, tone: "done", attention: "normal" }]
      : [];
    sections.set("progress", section(
      "progress",
      "Progress",
      [...completedRow, ...window.visible.map((task) => taskRow(task, input.plan!.currentTaskId))],
      true,
      {
        summary: `${window.completed}/${window.total}`,
        expandable: window.hiddenCount > 0 || progressExpanded
          ? { expanded: progressExpanded, hiddenCount: window.hiddenCount }
          : undefined,
      },
    ));
  }

  const runs = input.runs.value ?? [];
  const classified = runs.map((run) => ({ run, status: classifyRun(run) }));
  const live = classified.filter((entry) => entry.status.lifecycle !== "historical");
  const history = classified.filter((entry) => entry.status.lifecycle === "historical");
  const runRows: WorkspacePanelRow[] = live.map(({ run, status }) => ({
    id: run.id,
    label: office ? humanRunLabel(run.displayName) : run.displayName,
    detail: office ? status.human : status.operational,
    tone: toneFor(status.attention) ?? (status.lifecycle === "active" ? "live" : undefined),
    attention: status.attention,
    action: { kind: "open_run", runId: run.id },
  }));
  const runStatusRows: WorkspacePanelRow[] = [];
  if (input.runs.state === "unavailable") {
    runStatusRows.push(unavailableRow(
      "runs:unavailable",
      office ? "Agent status unavailable" : "Subagent status unavailable",
    ));
  }
  if (input.runs.state === "stale") {
    runStatusRows.push(staleRow("runs:stale", "Subagent status may be out of date"));
  }
  const runWindow = boundedRows(runRows, expanded("subagents"));
  const visibleRunRows = [...runWindow.rows, ...runStatusRows];
  const historyRows: WorkspacePanelRow[] = office ? [] : history.map(({ run, status }) => ({
    id: run.id,
    label: run.displayName,
    detail: status.operational,
    tone: "muted",
    attention: "normal",
    action: { kind: "open_run", runId: run.id },
  }));
  if (visibleRunRows.length > 0 || historyRows.length > 0) {
    const active = live.filter((entry) => entry.status.lifecycle === "active").length;
    const actionable = live.length - active;
    const summary = office
      ? active > 0
        ? `${plural(active, "task")} running`
        : actionable > 0
          ? plural(actionable, "task")
          : undefined
      : undefined;
    sections.set("subagents", section("subagents", "Agents", visibleRunRows, true, {
      attention: strongest([...runRows, ...runStatusRows]),
      summary,
      history: historyRows.length > 0 ? historyRows : undefined,
      ...(runWindow.expandable ? { expandable: runWindow.expandable } : {}),
    }));
  }

  const facts = [...mainChangeFacts(input, policy), ...workerChangeFacts(runs, office)];
  const visibleFacts = office
    ? facts.filter((fact) => fact.attention !== "normal")
    : facts;
  const strip = (fact: ChangeFact): WorkspacePanelRow => {
    const { mainWorkspace: _mainWorkspace, ...row } = fact;
    return row;
  };
  const changeRows = visibleFacts.map(strip);
  if (changeRows.length > 0) {
    const changeWindow = boundedRows(changeRows, expanded("changes"));
    sections.set("changes", section(
      "changes",
      "Changes",
      changeWindow.rows,
      true,
      {
        attention: strongest(changeRows),
        ...(changeWindow.expandable ? { expandable: changeWindow.expandable } : {}),
      },
    ));
  }

  if (policy.promoteGit && input.project.label && input.git) {
    const diff = input.liveDiff ?? { state: "loading" as const, value: null };
    const changesRow: WorkspacePanelRow = diff.state === "loading"
      ? { id: "git:changes", label: "Loading changes…", attention: "normal", action: { kind: "open_diff" } }
      : diff.value && (diff.state === "ready" || diff.state === "stale")
        ? {
            id: "git:changes",
            label: "Changes",
            ...(diff.state === "stale" ? { detail: "May be out of date", tone: "muted" as const } : {}),
            attention: "normal",
            action: { kind: "open_diff" },
            stats: diff.value,
          }
        : diff.state === "stale"
          ? { id: "git:changes", label: "Changes may be out of date", tone: "muted", attention: "normal", action: { kind: "open_diff" } }
          : { ...unavailableRow("git:changes", "Changes unavailable"), action: { kind: "open_diff" } };
    const gitRows: WorkspacePanelRow[] = [changesRow];
    gitRows.push({ id: "git:branch", label: input.project.branch ?? "(detached HEAD)", attention: "normal", action: { kind: "open_branch" } });
    gitRows.push({ id: "git:action", label: "Commit / Push / PR", attention: "normal", action: { kind: "open_git" } });
    sections.set("git", section("git", "Git tools", gitRows, true));
  }

  if (input.inputs.length > 0) {
    const inputRows: WorkspacePanelRow[] = input.inputs.map((item) => ({
      id: item.id,
      label: item.label,
      attention: "normal",
    }));
    const inputWindow = boundedRows(inputRows, expanded("inputs"));
    sections.set("inputs", section("inputs", "Inputs", inputWindow.rows, true, {
      ...(inputWindow.expandable ? { expandable: inputWindow.expandable } : {}),
    }));
  }

  const sourceExpanded = expanded("sources");
  const sourceRecords = input.sources.value ?? [];
  const sourceRows: WorkspacePanelRow[] = sourceRecords.map((source) => ({
    id: source.id,
    label: source.label,
    ...(sourceExpanded && source.detail ? { detail: source.detail } : {}),
    attention: "normal",
    action: source.openable ? { kind: "open_source", sourceId: source.id } : undefined,
  }));
  const compactSourceRows: WorkspacePanelRow[] = [];
  const providerRows = new Map<string, number>();
  for (let index = 0; index < sourceRecords.length; index += 1) {
    const source = sourceRecords[index]!;
    const row = sourceRows[index]!;
    if (source.overviewLabel) {
      const providerIndex = providerRows.get(source.overviewLabel);
      if (providerIndex !== undefined) {
        compactSourceRows[providerIndex] = { ...compactSourceRows[providerIndex]!, action: { kind: "expand_sources" } };
      } else {
        providerRows.set(source.overviewLabel, compactSourceRows.length);
        compactSourceRows.push({
          ...row,
          id: `sources:provider:${source.overviewLabel}`,
          label: source.overviewLabel,
        });
      }
    } else {
      compactSourceRows.push({ ...row, label: compactSourceLabel(source.label) });
    }
  }
  const compactOverviewRows = compactSourceRows.slice(0, ROW_WINDOW);
  const visibleSourceRows = sourceExpanded ? sourceRows : compactOverviewRows;
  const sourceHiddenCount = sourceRows.length - compactOverviewRows.length;
  const sourceExpandable = sourceExpanded || sourceHiddenCount > 0
    ? { expanded: sourceExpanded, hiddenCount: sourceExpanded ? 0 : sourceHiddenCount }
    : undefined;
  const sourceStatusRows: WorkspacePanelRow[] = [];
  if (input.sources.state === "unavailable") {
    sourceStatusRows.push(unavailableRow("sources:unavailable", "Sources could not be refreshed"));
  }
  if (input.sources.state === "stale") {
    sourceStatusRows.push(staleRow("sources:stale", "Sources may be out of date"));
  }
  const sourceCount = sourceRows.length;
  sections.set("sources", section(
    "sources",
    "Sources",
    [...visibleSourceRows, ...sourceStatusRows],
    sourceCount > 0 || sourceStatusRows.length > 0,
    {
      attention: strongest([...sourceRows, ...sourceStatusRows]),
      summary: undefined,
      ...(sourceExpandable ? { expandable: sourceExpandable } : {}),
    },
  ));

  if (input.outputs.length > 0) {
    const outputRows = input.outputs.map((output) => ({
      id: output.key,
      label: output.label,
      attention: "normal" as const,
      action: { kind: "open_output" as const, key: output.key },
    }));
    const outputWindow = boundedRows(outputRows, expanded("outputs"));
    sections.set("outputs", section(
      "outputs",
      "Outputs",
      outputWindow.rows,
      true,
      {
        summary: undefined,
        ...(outputWindow.expandable ? { expandable: outputWindow.expandable } : {}),
      },
    ));
  }

  const order: WorkspaceSectionId[] = coding
    ? policy.promoteGit
      ? ["git", "changes", "progress", "subagents", "inputs", "outputs", "sources"]
      : ["changes", "progress", "subagents", "inputs", "outputs", "sources"]
    : ["progress", "subagents", "changes", "inputs", "outputs", "sources"];

  const activeRuns = live.filter((entry) => entry.status.lifecycle === "active").length;
  return {
    sections: order.flatMap((id) => sections.get(id) ?? []),
    escalation: office && activeRuns >= ESCALATION_THRESHOLD
      ? {
          activeRuns,
          label: `${activeRuns} delegated tasks are working on this project`,
          actionLabel: "View automation",
        }
      : null,
  };
}

// ---------------------------------------------------------------------------
// Sources and the header menu
// ---------------------------------------------------------------------------

const UNNAMED_SOURCE_LABEL: Partial<Record<WorkspaceSourceKind, string>> = {
  image: "Pasted image",
  painting: "Cave painting",
  "browser-element": "Page element",
};

/** Projects cited evidence into the Sources section.
 *
 * Citation identity is the underlying file/URL, not the exact line-range link:
 * ten citations into knowledge.rs are one source with ten cited ranges.
 * Composer attachments are deliberately projected separately as Inputs.
 */
export function projectSources(
  citations: Array<{
    sourceId: string;
    label: string;
    toolName?: string | null;
    sourcePath?: string | null;
    sourceUrl?: string | null;
    lineStart?: number | null;
    lineEnd?: number | null;
  }>,
): WorkspaceSourceInput[] {
  const out: WorkspaceSourceInput[] = [];
  const grouped = new Map<string, {
    id: string;
    label: string;
    overviewLabel?: string;
    ranges: Set<string>;
  }>();
  for (const citation of citations) {
    const toolName = citation.toolName?.toLowerCase() ?? "";
    const overviewLabel = toolName.includes("serena")
      ? "Serena"
      : /web_search|search_query|web__|web[.]run/.test(toolName)
        ? "Web search"
        : undefined;
    const reference = parseSourceReference(citation.sourcePath ?? citation.label);
    const sourceUrl = citation.sourceUrl ?? reference?.url ?? null;
    const sourcePath = reference?.path ?? citation.sourcePath ?? null;
    const canonical = sourceUrl
      ? `url:${sourceUrl}`
      : sourcePath
        ? `file:${sourcePath.replace(/\\/g, "/").toLowerCase()}`
        : `citation:${citation.sourceId}`;
    const label = sourcePath ?? sourceUrl ?? citation.label;
    const lineStart = citation.lineStart ?? reference?.lineStart ?? null;
    const lineEnd = citation.lineEnd ?? reference?.lineEnd ?? lineStart;
    let source = grouped.get(canonical);
    if (!source) {
      source = { id: citation.sourceId, label, ...(overviewLabel ? { overviewLabel } : {}), ranges: new Set<string>() };
      grouped.set(canonical, source);
    } else if (!source.overviewLabel && overviewLabel) {
      source.overviewLabel = overviewLabel;
    }
    if (lineStart !== null) {
      source.ranges.add(lineEnd !== null && lineEnd !== lineStart ? `${lineStart}-${lineEnd}` : String(lineStart));
    }
  }
  for (const source of grouped.values()) {
    const ranges = [...source.ranges];
    const detail = ranges.length > 1
      ? `${ranges.length} cited ranges`
      : ranges.length === 1
        ? `lines ${ranges[0]}`
        : undefined;
    out.push({
      id: source.id,
      label: source.label,
      ...(source.overviewLabel ? { overviewLabel: source.overviewLabel } : {}),
      ...(detail ? { detail } : {}),
      kind: "citation",
      openable: true,
    });
  }
  return out;
}

export function projectInputs(
  inputs: Array<{ inputId: string; kind: string; content: string; filename?: string | null }>,
): WorkspaceInputInput[] {
  const seen = new Set<string>();
  const out: WorkspaceInputInput[] = [];
  for (const input of inputs) {
    if (seen.has(input.inputId)) continue;
    const kind: Exclude<WorkspaceSourceKind, "citation"> =
      input.kind === "document" || input.kind === "image" || input.kind === "painting" || input.kind === "browser-element"
        ? input.kind
        : "other";
    // A visual capture is a recognizable input even without a file name; an
    // unnamed text chunk is internal pasted-text splitting, not a useful row.
    const label = input.filename?.trim() || UNNAMED_SOURCE_LABEL[kind];
    if (!label) continue;
    seen.add(input.inputId);
    out.push({ id: input.inputId, label, kind: label.endsWith("/") ? "folder" : kind });
  }
  return out;
}

export type WorkspaceMenuActionId = "files" | "projectRoot" | "diff" | "console" | "browser" | "artifacts" | "resetLayout";

export interface WorkspaceMenuAction {
  id: WorkspaceMenuActionId;
  label: string;
}

const MENU_LABELS: Record<WorkspaceMenuActionId, string> = {
  files: "Code",
  projectRoot: "Project Folder",
  diff: "Live Diff",
  console: "Terminal",
  browser: "Browser",
  artifacts: "Artifacts",
  resetLayout: "Reset layout",
};

const MENU_ORDER: Record<ModeExperiencePolicy["workspaceInterface"], WorkspaceMenuActionId[]> = {
  office: ["artifacts", "browser", "projectRoot", "files", "diff", "console"],
  coding: ["files", "diff", "projectRoot", "console", "browser", "artifacts"],
};

/**
 * The header's "…" menu. Not promoted is not forbidden: every surface is
 * offered in every mode, and the mode only decides the order. Layout
 * management lives here instead of as a permanent Workstation section.
 */
export function workspaceMenuActions(policy: ModeExperiencePolicy, hasProject: boolean): WorkspaceMenuAction[] {
  return [...MENU_ORDER[policy.workspaceInterface], "resetLayout" as const]
    // Project Root needs a project; everything else works without one.
    .filter((id) => hasProject || id !== "projectRoot")
    .map((id) => ({ id, label: MENU_LABELS[id] }));
}
