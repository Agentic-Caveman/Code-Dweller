import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { invoke } from "../diagnostics/transitionInstrumentation";
import type { SessionMetadata } from "./sessions";
import type { SmartPasteAttachment } from "../stores/chatHistoryStore";

export const AGENT_RUNS_CHANGED_EVENT = "agent-runs-changed";

export interface AgentRunsChangedPayload {
  parentSessionId: string;
}

export function listenAgentRunsChanged(
  handler: (payload: AgentRunsChangedPayload) => void,
): Promise<UnlistenFn> {
  return listen<AgentRunsChangedPayload>(AGENT_RUNS_CHANGED_EVENT, (event) => {
    handler(event.payload);
  });
}

export const AGENT_RUN_COMMANDS = {
  list: "list_agent_runs",
  detail: "agent_run_detail",
  message: "agent_run_message",
  accept: "agent_run_accept",
  discard: "agent_run_discard",
  discardStopped: "agent_run_discard_stopped",
  takeoverBlockers: "agent_run_takeover_blockers",
  settleTakeoverFailedChild: "agent_run_settle_takeover_failed_child",
  stop: "agent_run_stop",
  takeover: "agent_run_takeover",
  retryCleanup: "agent_run_retry_cleanup",
  resolveFallout: "agent_run_disposition_fallout",
  materializeRetained: "agent_run_materialize_retained",
  runValidation: "agent_run_validate",
  prepareEnvironment: "worker_environment_prepare",
} as const;

/**
 * A run's lifecycle. Deliberately small: no attempt, no retry state, no
 * deliverable contract. A correction is the next turn in the same session.
 */
export type RunStatus =
  | "waiting_capacity"
  | "working"
  | "waiting_for_parent"
  | "ready_for_review"
  | "correcting"
  | "completed"
  | "failed"
  | "stopped"
  | "taken_over";

export interface AgentRun {
  parentSessionId: string;
  soulId: string;
  /** Monotonic within the owning Main Agent and soul. */
  ordinal: number;
  /** Backend-owned soul + ordinal identity, e.g. RESEARCH 3. */
  displayName: string;
  objective: string;
  status: RunStatus;
  correctionRound: number;
  activeRequestId?: string | null;
  activeAssistantMessageId?: string | null;
  lastActivityAt: string;
  finishedAt?: string | null;
  /** Isolated worker workspace lifecycle state (backend-owned; absent for legacy runs). */
  integrationState?:
    | "active"
    | "ready_for_review"
    | "correcting"
    | "taken_over"
    | "stopped"
    | "integrating"
    | "integrated"
    | "conflict"
    | "released"
    | null;
  /** Exact conflicting paths recorded by a failed integration attempt. */
  conflictPaths?: string[] | null;
  /**
   * Environment provisioning state (backend-owned). "unknown" = legacy record,
   * never rendered as ready; "unprepared" = this build provisions nothing yet.
   */
  environmentState?: "unknown" | "unprepared" | string | null;
  /**
   * Execution containment capability (backend-owned). "unknown" until the
   * containment assessment (P3) records a real result; never rendered as
   * contained by default.
   */
  executionCapability?: "unknown" | string | null;
  /** Durable worker metadata exists but could not be read/projected. */
  workerTruthUnavailable?: {
    category: "workspace_metadata";
  } | null;
  /**
   * Truthful cleanup disposition (backend-owned; P1). Absent on legacy
   * projections reads as "not requested" — never as removed.
   */
  cleanup?: {
    status: "not_requested" | "pending" | "failed" | "removed";
    failure?: {
      category:
        | "git_metadata"
        | "filesystem"
        | "locked"
        | "ambiguous_ownership"
        | "verification";
      detail: string;
      attemptedAt: string;
      retryable: boolean;
    } | null;
    attempts: number;
    lastAttemptAt?: string | null;
    disposalReason?:
      | "accepted_result"
      | "explicit_discard"
      | "abandoned_preparation"
      | null;
    resultRevision?: number | null;
  } | null;
  /**
   * Display-only fallout truth bound to the exact Worker Result revision it
   * was read from (P9.1). Absent when no current revision exists or its
   * disposition cannot be loaded — never fabricated as resolved.
   */
  fallout?: {
    resultRevision: number;
    disposition: "none" | "resolved" | "unresolved";
  } | null;
  /**
   * P9.3 bounded run-detail projection (backend-owned). React renders these
   * facets and invokes real backend actions; it never infers capability,
   * workspace, result, cleanup, or validation state. Absent only for old
   * build rosters.
   */
  detail?: RunDetailProjection | null;
}

// ---- P9.3 run-detail facets (mirrors the backend projection) ----

export type RunCapabilityState =
  | "ready"
  | "blocked"
  | "transition_pending"
  | "unavailable";

export interface RunCapabilityTransition {
  state: string;
  fromRevision: number;
  toRevision: number;
  requestedProfile: string;
  failure?: string | null;
}

export interface RunCapabilityFacet {
  state: RunCapabilityState;
  transition?: RunCapabilityTransition | null;
}

export type RunWorkspaceKind =
  | "shared_project"
  | "shared_project_read_only"
  | "shared_project_read_write"
  | "shared_main_workspace_read_only"
  | "shared_main_workspace_read_write"
  | "shared_takeover_workspace_read_only"
  | "shared_takeover_workspace_read_write"
  | "private_worker"
  | "private_worker_taken_over"
  | "initialization_discarded"
  | "workspace_unavailable";

export interface RunWorkspaceFacet {
  kind: RunWorkspaceKind;
  selectedScope?: string | null;
  projectId?: string | null;
  placement?: "main_direct" | "main_isolated" | "shared_parent" | "private_child" | null;
  placementReason?: "session_policy" | "delegation_request" | "shared_default" | "legacy_preserved" | null;
  isolationRequest?: "omitted" | "required" | null;
  sourceAccess?: "read_only" | "read_write" | null;
}

export type WorkerResultSourceDisposition =
  | "already_in_effective_workspace"
  | "pending_private_integration"
  | "no_source_changes";

export type RunResultState =
  | "no_result_yet"
  | "collecting"
  | "ready_for_review"
  | "partially_accepted"
  | "accepted"
  | "discarded"
  | "retained_for_recovery"
  | "unavailable";

/**
 * Bounded retained non-Git artifact summary: counts, byte totals, and logical
 * (worker-owned `the_cave`) destinations only. Never physical storage paths.
 */
export interface RunRetainedArtifactsSummary {
  count: number;
  totalBytes: number;
  destinations: string[];
  hiddenDestinations: number;
  managedArtifacts: number;
  mediatedWrites: number;
  observedFilesystem: number;
}

export interface RunResultDisposition {
  review: string;
  git: string;
  retained: string;
  dispositionRevision: number;
}

export interface RunResultFacet {
  state: RunResultState;
  latestRevision?: number | null;
  publishedAt?: string | null;
  /** False does NOT mean "no result": retained-only results exist. */
  gitDeltaPresent?: boolean | null;
  sourceDisposition?: WorkerResultSourceDisposition | null;
  retained?: RunRetainedArtifactsSummary | null;
  disposition?: RunResultDisposition | null;
  /** Managed artifacts staged but not yet frozen into a published revision. */
  pendingArtifacts: number;
}

export type RunExecutionState =
  | "source_only"
  | "unprepared"
  | "preparing"
  | "queued"
  | "executing"
  | "prepared"
  | "blocked"
  | "failed"
  | "cancelled";

export interface RunExecutionFacet {
  state: RunExecutionState;
  policy?: string | null;
  estimatedBytes?: number | null;
  generation?: string | null;
  captureQuality?: string | null;
  failureKind?: string | null;
  blockers?: string[] | null;
}

export interface RunValidationCommandSummary {
  id: string;
  label: string;
  outcome: string;
  failureCause?: string | null;
  exitCode?: number | null;
  /** A cache hit must stay visibly reused, never look like a fresh run. */
  cacheHit: boolean;
  reusedFromAttempt?: string | null;
  originalStartedAt?: string | null;
  originalFinishedAt?: string | null;
  durationMs: number;
  /** Pre/post repository tree fingerprints of the observed state. */
  repositoryFingerprint?: string | null;
  postRepositoryFingerprint?: string | null;
  preparationRevision?: number | null;
  explanation?: string | null;
}

export type RunValidationState =
  | "not_run"
  | "passed"
  | "failed"
  | "blocked"
  | "unsettled"
  | "unavailable"
  | "stale";

/**
 * Candidate/result-bound validation evidence (P9.2 truth, transported). The
 * `current` flag is the backend's answer to "does this evidence still describe
 * the run's present identity" — the UI can never compute it.
 */
export interface RunValidationFacet {
  state: RunValidationState;
  reason?: string | null;
  current?: boolean | null;
  workerResultRevision?: number | null;
  candidateBaseline?: string | null;
  candidateHead?: string | null;
  environmentPolicy?: string | null;
  environmentGeneration?: string | null;
  backendProfile?: string | null;
  validatedRepositoryFingerprint?: string | null;
  commands: RunValidationCommandSummary[];
  updatedAt?: string | null;
}

/**
 * Which real recovery actions the backend would accept right now. Buttons are
 * rendered ONLY for `true` entries; each mutates durable backend state.
 */
export interface RunActionAvailability {
  retryCleanup: boolean;
  resolveFallout: boolean;
  materializeRetained: boolean;
  prepareEnvironment: boolean;
  runValidation: boolean;
}

export interface RunDetailProjection {
  capability: RunCapabilityFacet;
  workspace?: RunWorkspaceFacet | null;
  result: RunResultFacet;
  execution?: RunExecutionFacet | null;
  validation?: RunValidationFacet | null;
  actions: RunActionAvailability;
}

/** A run is a session, so the roster row is that session's metadata. */
export type AgentRunSession = SessionMetadata & { run: AgentRun };

export interface AgentRunSource {
  sourceId: string;
  toolCallId: string;
  toolName: string;
  sourceKind: string;
  label: string;
  sourcePath?: string | null;
  sourceUrl?: string | null;
  viewKind: string;
  coverage?: unknown;
  lineStart?: number | null;
  lineEnd?: number | null;
  reference?: unknown;
  recordedAt?: string | null;
  requestId?: string | null;
}

export interface AgentRunInput {
  inputId: string;
  kind: "document" | "image" | "painting" | "browser-element" | string;
  content: string;
  filename?: string | null;
  mimeType?: string | null;
  createdAt?: number | null;
}

export interface AgentRunContext {
  sources: AgentRunSource[];
  inputs: AgentRunInput[];
}

const TERMINAL: ReadonlySet<RunStatus> = new Set<RunStatus>([
  "completed",
  "failed",
  "taken_over",
]);

export function isTerminalRun(status: RunStatus): boolean {
  return TERMINAL.has(status);
}

export function isPausedRun(status: RunStatus): boolean {
  return status === "stopped";
}

/** States in which the delegated worker is autonomously doing or awaiting work. */
export function isActivelyRunningRun(status: RunStatus): boolean {
  return status === "waiting_capacity" || status === "working" || status === "correcting";
}

/** Mirrors the backend Stop transition boundary. */
export function canStopRun(status: RunStatus): boolean {
  return isActivelyRunningRun(status) || status === "waiting_for_parent";
}

/** Mirrors takeover_run(): every unresolved/non-final worker can transfer custody. */
export function canTakeoverRun(status: RunStatus): boolean {
  return status !== "completed" && status !== "taken_over";
}

/** Whether the parent still has something to do about this run. */
export function needsParent(status: RunStatus): boolean {
  return status === "ready_for_review" || status === "failed" || status === "waiting_for_parent";
}

export function runStatusLabel(run: AgentRun): string {
  if (run.status === "stopped") return "paused";
  if (run.integrationState === "conflict") {
    return "integration conflict";
  }
  if (run.status === "correcting" && run.correctionRound > 0) {
    return `correcting · ${run.correctionRound}`;
  }
  return run.status.replace(/_/g, " ");
}

export async function listAgentRuns(parentSessionId: string): Promise<AgentRunSession[]> {
  const runs = await invoke<AgentRunSession[]>(AGENT_RUN_COMMANDS.list, { parentSessionId });
  return runs.filter((session): session is AgentRunSession => Boolean(session.run));
}

/** Load the depth-gated detail for one visible run (includes validation evidence). */
export async function loadAgentRunDetail(
  runId: string,
  parentSessionId: string,
): Promise<RunDetailProjection> {
  return invoke<RunDetailProjection>(AGENT_RUN_COMMANDS.detail, { runId, parentSessionId });
}

export async function loadAgentRunContext(
  runId: string,
  parentSessionId: string,
): Promise<AgentRunContext> {
  return invoke<AgentRunContext>("agent_run_context", { runId, parentSessionId });
}

export async function loadSessionWorkspaceContext(sessionId: string): Promise<AgentRunContext> {
  return invoke<AgentRunContext>("session_workspace_context", { sessionId });
}

/**
 * Message one run. The boolean reports whether the run already had a live
 * request. Human messages remain future-turn input even when this is true;
 * Agent/Workflow input may be consumed by that live request at a pass boundary.
 */
export async function messageAgentRun(
  runId: string,
  parentSessionId: string,
  message: string,
  correction = false,
  options: {
    messageId?: string;
    attachments?: SmartPasteAttachment[];
    modelContent?: string;
  } = {},
): Promise<boolean> {
  return invoke<boolean>(AGENT_RUN_COMMANDS.message, {
    runId,
    parentSessionId,
    message,
    correction,
    ...options,
  });
}

export async function acceptAgentRun(runId: string, parentSessionId: string): Promise<AgentRun> {
  return invoke<AgentRun>(AGENT_RUN_COMMANDS.accept, { runId, parentSessionId });
}

export async function discardAgentRun(runId: string, parentSessionId: string): Promise<AgentRun> {
  return invoke<AgentRun>(AGENT_RUN_COMMANDS.discard, { runId, parentSessionId });
}

export async function discardStoppedAgentRun(
  runId: string,
  parentSessionId: string,
): Promise<AgentRun> {
  return invoke<AgentRun>(AGENT_RUN_COMMANDS.discardStopped, { runId, parentSessionId });
}

export interface TakeoverDependencyBlocker {
  kind: string;
  ownerSessionId?: string;
  resultRevision?: number;
  detail: string;
}

export function takeoverDependencyBlockers(
  runId: string,
  parentSessionId: string,
): Promise<TakeoverDependencyBlocker[]> {
  return invoke<TakeoverDependencyBlocker[]>(AGENT_RUN_COMMANDS.takeoverBlockers, { runId, parentSessionId });
}

export function settleTakeoverFailedChild(
  runId: string,
  parentSessionId: string,
  takeoverRunId: string,
): Promise<AgentRun> {
  return invoke<AgentRun>(AGENT_RUN_COMMANDS.settleTakeoverFailedChild, {
    runId, parentSessionId, takeoverRunId,
  });
}

export async function stopAgentRun(runId: string, parentSessionId: string): Promise<void> {
  await invoke(AGENT_RUN_COMMANDS.stop, { runId, parentSessionId });
}

export async function takeoverAgentRun(runId: string, parentSessionId: string): Promise<void> {
  await invoke(AGENT_RUN_COMMANDS.takeover, { runId, parentSessionId });
}

/**
 * Faithful shape of `agent_run_complete_takeover`'s backend payload (P9.1).
 * `cleanupWarning` is durable cleanup truth: non-null means the integrated
 * result is complete but the private workspace was NOT cleanly removed (or
 * cleanup was blocked) — it must never be rendered as plain success.
 */
export interface CompleteTakeoverResult {
  completed: string;
  resultRevision?: number | null;
  integratedCommit?: string | null;
  branch?: string | null;
  files?: { path: string; change: string }[];
  cleanupWarning?: string | null;
}

/**
 * Explicit finalize of taken-over work: integrates the transferred workspace's
 * final delta into the ORIGINAL parent lineage and restores the parent's own
 * workspace routing. Rejects with the exact conflict paths on failure.
 */
export async function completeTakeoverAgentRun(
  runId: string,
  parentSessionId: string,
): Promise<CompleteTakeoverResult> {
  return invoke<CompleteTakeoverResult>("agent_run_complete_takeover", { runId, parentSessionId });
}

/** Abandon taken-over work without integrating; custody returns to the parent workspace. */
export async function discardTakeoverAgentRun(
  runId: string,
  parentSessionId: string,
): Promise<void> {
  await invoke("agent_run_discard_takeover", { runId, parentSessionId });
}

// ---- P9.3 recovery actions (each mutates real backend state) ----

/** Retry a FAILED cleanup episode through the backend cleanup owner. */
export async function retryRunCleanup(
  runId: string,
  parentSessionId: string,
): Promise<{ removed: boolean; failure?: { detail: string } | null }> {
  return invoke(AGENT_RUN_COMMANDS.retryCleanup, { runId, parentSessionId });
}

/**
 * Durably resolve the current Worker Result's unresolved fallout via the real
 * disposition path. An explicit user assertion — never a UI-only toggle.
 */
export async function resolveRunFallout(
  runId: string,
  parentSessionId: string,
): Promise<unknown> {
  return invoke(AGENT_RUN_COMMANDS.resolveFallout, { runId, parentSessionId });
}

/** Materialize (accept) pending retained output through the Worker Result path. */
export async function materializeRunRetained(
  runId: string,
  parentSessionId: string,
): Promise<{ materialized: string[] }> {
  return invoke(AGENT_RUN_COMMANDS.materializeRetained, { runId, parentSessionId });
}

/** Run the real validation pass for a reviewable run (full P9.2 machinery). */
export async function validateRunNow(
  runId: string,
  parentSessionId: string,
): Promise<unknown> {
  return invoke(AGENT_RUN_COMMANDS.runValidation, { runId, parentSessionId });
}

/** Prepare a blocked/failed worker environment through the trusted broker. */
export async function prepareRunEnvironment(
  runId: string,
): Promise<unknown> {
  return invoke(AGENT_RUN_COMMANDS.prepareEnvironment, { runId });
}
