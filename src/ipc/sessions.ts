import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { invoke } from "../diagnostics/transitionInstrumentation";
import type { ContextComposition, SessionUsagePayload } from "./inference";
import type { EditPolicy } from "./codeMode";
import type { ChatTimelineMessage } from "../stores/chatHistoryStore";
import type { InteractionMode } from "../stores/chatHistoryStore";
import type { SessionGoalTimer } from "../lib/sessionGoalTimer";
import type { AgentRun } from "./agentRuns";
import { migrateSessionRecord, SESSION_SCHEMA_VERSION } from "../lib/sessionMigration";
import { useQuotaResetRetryStore } from "../stores/quotaResetRetryStore";


export { SESSION_SCHEMA_VERSION };

export const SESSION_COMMANDS = {
  create: "create_session",
  load: "load_session",
  save: "save_session",
  list: "list_sessions",
  listProjects: "list_projects",
  addProject: "add_project",
  removeProject: "remove_project",
  reorderProjects: "reorder_projects",
  updateOrganization: "update_session_organization",
  discardEmpty: "discard_empty_session",
  delete: "delete_session",
  deleteAll: "delete_all_sessions",
  listTrash: "list_trashed_sessions",
  restoreTrash: "restore_trashed_session",
  permanentDeleteTrash: "permanently_delete_trashed_session",
  emptyTrash: "empty_session_trash",
  getTrashSettings: "get_session_trash_settings",
  setTrashSettings: "set_session_trash_settings",
  runTrashAutoPurge: "run_session_trash_auto_purge",
  inferTitle: "infer_session_title",
  inferGitCommitMessage: "infer_git_commit_message",
  queueHumanInput: "session_queue_human_input",
  mutatePendingHumanInput: "session_mutate_pending_human_input",
  unreadInput: "session_unread_input",
  claimHumanInput: "session_claim_human_input_for_request",
  claimNonHumanInput: "session_claim_non_human_input_for_request",
  releaseInputLease: "session_release_input_lease_for_request",
  redrivePendingDelivery: "session_redrive_pending_delivery",
  executionStop: "session_execution_stop",
  executionResume: "session_execution_resume",
  autoResumeAllowed: "session_auto_resume_allowed",
  interruptWithInput: "session_interrupt_with_input",
  workspaceStatus: "session_workspace_status",
  setWorkspacePolicy: "set_session_workspace_policy",
  workspaceRecoveryPreview: "workspace_authority_recovery_preview",
  workspaceRecoverMain: "workspace_authority_recover_session",
} as const;

export interface WorkspaceAuthorityRecoveryPreview {
  sessionId: string;
  damagedWorkspaceId: string;
  sourceRoot: string;
  expectedEvidenceSha256: string;
  scope: string | null;
  recoveryKind: "main_direct" | "terminal_private_worker";
}

export interface WorkspaceAuthorityRecoveryReceipt {
  damagedWorkspaceId: string;
  replacementWorkspace: { workspaceId: string; incarnation: string };
  evidenceDirectory: string;
  originalSha256: string;
}

export function workspaceAuthorityRecoveryPreview(sessionId: string): Promise<WorkspaceAuthorityRecoveryPreview | null> {
  return invoke<WorkspaceAuthorityRecoveryPreview | null>(SESSION_COMMANDS.workspaceRecoveryPreview, { sessionId });
}

export function workspaceAuthorityRecoverMain(preview: WorkspaceAuthorityRecoveryPreview): Promise<WorkspaceAuthorityRecoveryReceipt> {
  return invoke<WorkspaceAuthorityRecoveryReceipt>(SESSION_COMMANDS.workspaceRecoverMain, {
    sessionId: preview.sessionId,
    expectedWorkspaceId: preview.damagedWorkspaceId,
    expectedEvidenceSha256: preview.expectedEvidenceSha256,
  });
}

/** Where an unread item came from. Authority follows the kind: `agent` and
 * `workflow` content is identified as non-user and never carries system or
 * developer authority. */
export type InputKind = "human" | "agent" | "workflow";

export interface InboxItemSender {
  sessionId?: string | null;
  runId?: string | null;
  agentName?: string | null;
  soul?: string | null;
}

/** One durable unread item. `queued_to_request` is NOT delivered — it records
 * that a live turn intends to feed the item to the model, and is released back
 * to `pending` if that turn ends without doing so. */
export interface InboxItem {
  itemId: string;
  kind: InputKind;
  sender: InboxItemSender;
  priority: "normal" | "now" | "agent_interrupt";
  content: string;
  /** The transcript message this item corresponds to. Human input is already
   * rendered at the tail, so the UI must not draw a second bubble for it. */
  messageId?: string | null;
  pausedResume?: { correction: boolean } | null;
  reportIds?: string[];
  createdAtMs: number;
  state: {
    state: "pending" | "queued_to_request" | "consumed" | "undeliverable";
    requestId?: string;
    reason?: string;
    alreadyInContext?: boolean;
  };
}

export async function sessionExecutionStop(sessionId: string, target?: string, inferenceOnly = false): Promise<{ sessionId: string; stopped: boolean; cancelledRequests: number; undeliverable: number }> {
  const result = await invoke<{ sessionId: string; stopped: boolean; cancelledRequests: number; undeliverable: number }>(SESSION_COMMANDS.executionStop, { sessionId, target, inferenceOnly });
  useQuotaResetRetryStore.getState().cancel(result.sessionId);
  return result;
}

export function sessionExecutionResume(sessionId: string, target?: string): Promise<{ sessionId: string; resumed: boolean }> {
  return invoke(SESSION_COMMANDS.executionResume, { sessionId, target });
}

/** Preflight for an explicit Human send only. Clears a manual Stop but leaves
 * terminal provider holds for the inference gate to assess on the real request.
 * Slash /resume deliberately does not use this option. */
export function sessionExecutionResumeForUserSend(sessionId: string): Promise<{ sessionId: string; resumed: boolean }> {
  return invoke(SESSION_COMMANDS.executionResume, { sessionId, forUserSend: true });
}

/** The persisted execution hold is the source of truth after a process restart.
 * Failing to read it must never grant permission to restart inference. */
export async function sessionAutoResumeAllowed(sessionId: string): Promise<boolean> {
  return invoke<boolean>(SESSION_COMMANDS.autoResumeAllowed, { sessionId });
}

export interface QueuedInputReceipt {
  itemId: string;
  messageId: string;
  /** The session revision AFTER the park. The backend appends the transcript
   * bubble in the same write, so a caller that keeps its old revision is stale
   * from its own action and its next save would be rejected. */
  revision: number;
  outcome: "enqueued" | "duplicate";
  /** Present only when the caller's `expectedRevision` was behind. Adopting
   * `revision` without these would let a later apparently-current save delete
   * a message the backend created. */
  messages?: ChatTimelineMessage[];
}

/** Park a human message on a busy session. The message is durable from this
 * moment: it survives the current turn ending, erroring, being cancelled, and
 * the app restarting. Both the transcript bubble and the unread item are
 * written together, so a restart can never hold one without the other. */
export async function queueHumanInput(input: {
  sessionId: string;
  content: string;
  messageId?: string | null;
  modelContent?: string | null;
  attachments?: unknown;
  expectedRevision?: number | null;
}): Promise<QueuedInputReceipt> {
  return invoke<QueuedInputReceipt>(SESSION_COMMANDS.queueHumanInput, input);
}

/** Edit/remove a still-pending Human turn atomically with its transcript bubble.
 * A leased or consumed message is rejected rather than silently changed. */
export function mutatePendingHumanInput(input: {
  sessionId: string;
  itemId: string;
  messageId: string;
  expectedContent: string;
  content: string | null;
  modelContent?: string | null;
}): Promise<{ revision: number; messages: ChatTimelineMessage[] }> {
  return invoke(SESSION_COMMANDS.mutatePendingHumanInput, input);
}

export const SESSION_INBOX_CHANGED_EVENT = "session-inbox-changed";

/** The durable unread set for this session changed.
 *
 * Human successors are renderer-owned, while backend workflow/review consumers
 * can also retire non-Human items. Re-read the authoritative inbox whenever
 * either side changes it. */
export function listenSessionInboxChanged(
  handler: (payload: { sessionId: string; transcriptChanged?: boolean; wakeMain?: boolean }) => void,
): Promise<UnlistenFn> {
  return listen<{ sessionId: string; transcriptChanged?: boolean; wakeMain?: boolean }>(SESSION_INBOX_CHANGED_EVENT, (event) => {
    handler(event.payload);
  });
}

export async function fetchUnreadInput(sessionId: string, strict = false): Promise<InboxItem[]> {
  try {
    return await invoke<InboxItem[]>(SESSION_COMMANDS.unreadInput, { sessionId });
  } catch (error) {
    if (strict) throw error;
    return [];
  }
}

export async function claimHumanInputForRequest(
  sessionId: string,
  itemId: string,
  requestId: string,
  expectedContent?: string,
): Promise<boolean> {
  return invoke<boolean>(SESSION_COMMANDS.claimHumanInput, { sessionId, itemId, requestId, expectedContent });
}

export async function claimNonHumanInputForRequest(
  sessionId: string,
  itemId: string,
  requestId: string,
): Promise<boolean> {
  return invoke<boolean>(SESSION_COMMANDS.claimNonHumanInput, { sessionId, itemId, requestId });
}

export async function releaseInputLeaseForRequest(
  sessionId: string,
  requestId: string,
): Promise<number> {
  return invoke<number>(SESSION_COMMANDS.releaseInputLease, { sessionId, requestId });
}

export async function redrivePendingDelivery(sessionId: string): Promise<void> {
  return invoke<void>(SESSION_COMMANDS.redrivePendingDelivery, { sessionId });
}

/** Escalate a still-unread message and stop the turn it is waiting behind.
 * Returns false when the turn already consumed it — which is the outcome the
 * user wanted, so callers treat that as success, not failure. */
export async function interruptWithInput(
  sessionId: string,
  itemId: string,
): Promise<boolean> {
  return invoke<boolean>(SESSION_COMMANDS.interruptWithInput, { sessionId, itemId });
}

export interface SessionData {
  schemaVersion?: number;
  sessionId: string;
  executionHold?: { kind: "terminal_provider" | "user_stopped" } | null;
  mainAgentOrdinal?: number | null;
  mainAgentDisplayName?: string | null;
  createdAt: string;
  updatedAt: string;
  messages: ChatTimelineMessage[];
  tokenCount: number;
  contextSize: number;
  compactBoundaryMessageCount: number;
  /** The System / Tools / Messages breakdown of the last prepared request,
   *  and the session's cumulative usage. Persisted because they are measured
   *  in memory during a turn: without them a reopened session showed a
   *  correct occupancy headline with nothing underneath explaining it. */
  contextComposition?: ContextComposition | null;
  sessionUsage?: SessionUsagePayload | null;
  title: string;
  /** Set by the first successful model title or an explicit user rename. */
  titleLocked?: boolean;
  interactionMode: InteractionMode;
  permissionMode: "ask" | "autonomous" | "fafo";
  workspaceRoot?: string | null;
  workspaceSelection?: WorkspaceSelection | null;
  /** Stable association independent of the selected filesystem root. */
  projectId?: string | null;
  editPolicy?: EditPolicy | null;
  sessionGoal?: string | null;
  sessionGoalTimer?: SessionGoalTimer | null;
  pinned?: boolean;
  archived?: boolean;
  /** `/plan` armed but not yet consumed. */
  planFirstArmed?: boolean;
  /** Monotonic write counter. Legacy session files load as 0. */
  revision: number;
  /** §3.6/§6.1 — the model this session's `tokenCount`/`contextSize` were
   * produced under. Absent when the session has no accounting yet, which is
   * what keeps the model-change gate from firing on a fresh session. */
  modelId?: string | null;
  modelRoute?: string | null;
  /** The context window `contextSize` is measured against. */
  modelContextMax?: number | null;
  /** Custody marker: the run whose taken-over workspace this chat operates in. */
  activeTakeoverRunId?: string | null;
  /** Backend-owned four-mode workspace policy envelope (read-only projection).
   *  Interpret it through `sessionWorkspaceStatus`, never directly: a record
   *  from a newer schema is carried verbatim and must not be trusted here. */
  workspacePolicy?: unknown;
  /** Backend-owned workspace assignment envelope (read-only projection). */
  workspaceAssignment?: unknown;
  /** Durable per-session reasoning selections for the two model roles.
   *  Frontier values use the ReasoningEffort vocabulary; local models store
   *  their own capability's choices ("on"/"off" or native effort values),
   *  validated against the active model at display and request time. */
  cavemanReasoningEffort?: string | null;
  subagentReasoningEffort?: string | null;
  /** Versioned per-session panel snapshot retained for restart migration. */
  panelState?: unknown;
}

export interface SessionSaveInput {
  sessionId: string;
  messages: ChatTimelineMessage[];
  /** Explicit edit/regeneration discards the prior branch and its queued Human input. */
  rewindFromMessageId?: string;
  tokenCount: number;
  contextSize: number;
  compactBoundaryMessageCount: number;
  /** The System / Tools / Messages breakdown of the last prepared request,
   *  and the session's cumulative usage. Persisted because they are measured
   *  in memory during a turn: without them a reopened session showed a
   *  correct occupancy headline with nothing underneath explaining it. */
  contextComposition?: ContextComposition | null;
  sessionUsage?: SessionUsagePayload | null;
  title: string;
  interactionMode: InteractionMode;
  workspaceRoot?: string | null;
  workspaceSelection?: WorkspaceSelection | null;
  projectId?: string | null;
  editPolicy?: EditPolicy | null;
  sessionGoal?: string | null;
  sessionGoalTimer?: SessionGoalTimer | null;
  pinned?: boolean;
  archived?: boolean;
  /** `/plan` armed but not yet consumed. */
  planFirstArmed?: boolean;
  /** The revision the caller last read. Omit (or `null`) for an unguarded
   * legacy write; pass a number to have the backend reject the save with
   * `SESSION_REVISION_CONFLICT` if another writer committed in between. */
  expectedRevision?: number | null;
  /** §6.1 — the model that produced the accounting in this save. The backend
   * only stamps it when the save actually carries accounting, and inherits the
   * existing stamp otherwise, so a metadata-only write cannot erase it. */
  modelId?: string | null;
  modelRoute?: string | null;
  modelContextMax?: number | null;
  panelState?: unknown;
}

export type WorkspaceSelection = "unselected" | "just_chatting" | "project";

export interface SessionMetadata {
  sessionId: string;
  mainAgentOrdinal?: number | null;
  mainAgentDisplayName?: string | null;
  createdAt: string;
  updatedAt: string;
  messageCount: number;
  preview: string;
  title: string;
  tokenCount: number;
  contextSize: number;
  interactionMode: InteractionMode;
  workspaceRoot?: string | null;
  projectId?: string | null;
  editPolicy?: EditPolicy | null;
  pinned: boolean;
  archived: boolean;
  /** Durable selections, distinct from runtime slots and historical model stamps. */
  mainModelBinding?: { kind: string; providerId: string; modelId: string; contextMax: number } | null;
  subagentModelBinding?: { kind: string; providerId: string; modelId: string; contextMax: number } | null;
  /** Delegated runs are sessions too; list_sessions exposes their authoritative parent/run identity. */
  run?: AgentRun | null;
  /** Custody marker: the run whose taken-over workspace this chat operates in. */
  activeTakeoverRunId?: string | null;
}

function migrateResponse<T extends object>(value: T): T {
  return migrateSessionRecord(value as Record<string, unknown>).value as T;
}

export interface ProjectRecord {
  workspaceRoot: string;
  createdAt: string;
}

export interface DeleteSessionResult {
  sessionId: string;
  deleted: boolean;
  trashPath?: string | null;
}

export interface DeleteAllSessionsResult {
  deletedCount: number;
  trashPaths: string[];
}

export interface TrashSessionMetadata {
  trashId: string;
  fileName: string;
  sessionId: string;
  createdAt: string;
  updatedAt: string;
  deletedAt: string;
  messageCount: number;
  preview: string;
  title: string;
  tokenCount: number;
  contextSize: number;
  interactionMode: InteractionMode;
  workspaceRoot?: string | null;
  projectId?: string | null;
  editPolicy?: EditPolicy | null;
  sizeBytes: number;
  approximateSize: string;
  trashPath: string;
}

export interface SessionTrashSettings {
  autoPurgeEnabled: boolean;
  autoPurgeDays: 7 | 30 | 90;
}

export interface RestoreTrashSessionResult {
  trashId: string;
  sessionId: string;
  restored: boolean;
  sessionPath: string;
}

export interface PermanentDeleteSessionResult {
  trashId: string;
  deleted: boolean;
}

export interface EmptySessionTrashResult {
  deletedCount: number;
  trashIds: string[];
}

export interface AutoPurgeSessionTrashResult {
  settings: SessionTrashSettings;
  purgedCount: number;
  trashIds: string[];
}





function hasTauriRuntime() {
  return Boolean((globalThis as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__);
}

async function fetchDevSessionJson<T>(path: string, init?: RequestInit): Promise<T> {
  const response = await fetch(path, {
    cache: "no-store",
    ...init,
    headers: {
      ...(init?.body ? { "content-type": "application/json" } : {}),
      ...init?.headers,
    },
  });
  if (!response.ok) throw new Error(`Session fallback unavailable: ${path}`);
  return response.json() as Promise<T>;
}

export interface SessionTitleInference {
  title: string;
}

/** TITLE-GEN-001: model-generated session title from the first exchange. Runs
 * as a background generation on the backend (no context-meter side effects).
 * Rejects when the model produces nothing usable — callers keep the derived
 * first-message title. */
export async function inferSessionTitle(
  userText: string,
  assistantText: string,
  sessionId: string,
): Promise<SessionTitleInference> {
  return invoke<SessionTitleInference>(SESSION_COMMANDS.inferTitle, { userText, assistantText, sessionId });
}

export interface GitCommitMessageInference {
  message: string;
}

export async function inferGitCommitMessage(
  sessionId: string,
  changeSummary: string,
): Promise<GitCommitMessageInference> {
  return invoke<GitCommitMessageInference>(SESSION_COMMANDS.inferGitCommitMessage, { sessionId, changeSummary });
}

export interface GitCommitPrepSuggestion {
  message: string;
  paths: string[];
  rationale: string;
}
export function inferGitCommitPrep(sessionId: string, changeSummary: string): Promise<GitCommitPrepSuggestion> {
  return invoke<GitCommitPrepSuggestion>("infer_git_commit_prep", { sessionId, changeSummary });
}

export async function createSession(interactionMode?: InteractionMode): Promise<SessionData> {
  return migrateResponse(await invoke<SessionData>(SESSION_COMMANDS.create, { interactionMode }));
}

export async function loadSession(sessionId: string): Promise<SessionData> {
  try {
    return migrateResponse(await invoke<SessionData>(SESSION_COMMANDS.load, { sessionId }));
  } catch (error) {
    if (hasTauriRuntime()) throw error;
    return migrateResponse(await fetchDevSessionJson<SessionData>(`/__codedweller/session/${encodeURIComponent(sessionId)}`));
  }
}

export async function saveSession(session: SessionSaveInput): Promise<SessionData> {
  return migrateResponse(await invoke<SessionData>(SESSION_COMMANDS.save, { session }));
}

// ---- Bounded session transcript delta ----

export const SESSION_TRANSCRIPT_DELTA_COMMAND = "load_session_transcript_delta";

/** One entry of the caller's per-message fingerprint manifest. Fingerprints
 * are computed by the BACKEND and echoed back here — the renderer never
 * re-derives one, so there is exactly one fingerprint implementation. */
export interface SessionMessageFingerprint {
  id: string;
  /** Hex-encoded FNV-1a 64 of the serialized message (a string: 64-bit
   * values do not survive a JSON round-trip through JS). */
  fingerprint: string;
}

export interface SessionTranscriptDeltaMeta {
  updatedAt: string;
  workspaceRoot: string | null;
  workspaceSelection: WorkspaceSelection | null;
  activeTakeoverRunId: string | null;
}

/** One bounded page of the transcript delta: only messages that are new or
 * changed relative to the caller's manifest, in durable order. */
export interface SessionTranscriptDelta {
  sessionId: string;
  revision: number;
  messages: ChatTimelineMessage[];
  /** Parallel to `messages`: each record's position in the FULL durable
   * transcript, so a delta subset can be woven by stable position instead of
   * appended at the tail. */
  indexes: number[];
  fingerprints: SessionMessageFingerprint[];
  nextCursor: string | null;
  /** The cursor named a revision that no longer matches the file: the walk
   * restarted from index 0. Merging is idempotent by stable id. */
  full: boolean;
  meta: SessionTranscriptDeltaMeta;
}

/**
 * Fetch one bounded page of the transcript delta for a session the renderer
 * already holds most of. `knownRevision` equal to the file's current revision
 * short-circuits to an empty page; `cursor` continues a previous page.
 */
export async function loadSessionTranscriptDelta(input: {
  sessionId: string;
  knownRevision: number | null;
  known: SessionMessageFingerprint[];
  cursor: string | null;
  maxBytes: number;
}): Promise<SessionTranscriptDelta> {
  return invoke<SessionTranscriptDelta>(SESSION_TRANSCRIPT_DELTA_COMMAND, input);
}

let listSessionsInFlight: Promise<SessionMetadata[]> | null = null;

export function listSessions(): Promise<SessionMetadata[]> {
  if (listSessionsInFlight) return listSessionsInFlight;
  listSessionsInFlight = (async () => {
    try {
      return await invoke<SessionMetadata[]>(SESSION_COMMANDS.list);
    } catch (error) {
      if (hasTauriRuntime()) throw error;
      return fetchDevSessionJson<SessionMetadata[]>("/__codedweller/session-list");
    }
  })().finally(() => {
    listSessionsInFlight = null;
  });
  return listSessionsInFlight;
}

export async function listProjects(): Promise<ProjectRecord[]> {
  try {
    return await invoke<ProjectRecord[]>(SESSION_COMMANDS.listProjects);
  } catch (error) {
    if (hasTauriRuntime()) throw error;
    return [];
  }
}

export function addProject(workspaceRoot: string): Promise<ProjectRecord> {
  return invoke<ProjectRecord>(SESSION_COMMANDS.addProject, { workspaceRoot });
}

export interface RemoveProjectOutcome {
  workspaceRoot: string;
  unregistered: boolean;
  sessionsDetached: number;
  sessionsTrashed: number;
}

/// `deleteSessions: false` detaches the project's sessions — they keep every
/// message and stay in the Recent list. `true` sends them to the trash, where the
/// existing restore surface can still reach them.
export function removeProject(
  workspaceRoot: string,
  deleteSessions: boolean,
): Promise<RemoveProjectOutcome> {
  return invoke<RemoveProjectOutcome>(SESSION_COMMANDS.removeProject, {
    workspaceRoot,
    deleteSessions,
  });
}

export function reorderProjects(workspaceRoots: string[]): Promise<ProjectRecord[]> {
  return invoke<ProjectRecord[]>(SESSION_COMMANDS.reorderProjects, { workspaceRoots });
}

export async function pickProjectRootFolder(
  title = "Add project folder",
): Promise<string | null> {
  if (!hasTauriRuntime()) return null;
  const picked = await invoke<string | string[] | null>("plugin:dialog|open", {
    options: { directory: true, multiple: false, title },
  });
  return Array.isArray(picked) ? picked[0] ?? null : picked;
}

export interface SessionOrganizationUpdate {
  sessionId: string;
  title?: string;
  /** Guarded first model title, distinct from an explicit user rename. */
  generatedTitle?: boolean;
  expectedTitle?: string;
  workspaceRoot?: string | null;
  setWorkspaceRoot?: boolean;
  pinned?: boolean;
  archived?: boolean;
}

export function updateSessionOrganization(
  update: SessionOrganizationUpdate,
): Promise<SessionMetadata> {
  return invoke<SessionMetadata>(SESSION_COMMANDS.updateOrganization, { update });
}

export function discardEmptySession(sessionId: string): Promise<boolean> {
  return invoke<boolean>(SESSION_COMMANDS.discardEmpty, { sessionId });
}

/** Four-mode effective workspace (plan §11, F1) — backend-owned projections. */
export type WorkspacePolicyProvenance =
  | "new_session_compatibility"
  | "migrated_compatibility"
  | "user_configured";
export type WorkspaceStorageOwnership =
  | "external_user_checkout"
  | "managed_main_checkout"
  | "managed_subagent_checkout";
export type WorkspacePlacement = "main_direct" | "main_isolated" | "shared_parent" | "private_child";
export type WorkspacePlacementReason =
  | "session_policy"
  | "delegation_request"
  | "shared_default"
  | "legacy_preserved";
export type WorkspaceIsolationRequest = "omitted" | "required";

export interface WorkspaceReference {
  workspaceId: string;
  incarnation: string;
}

export interface SessionWorkspacePolicyProjection {
  isolateMainAgent: boolean;
  isolateMutatingSubagents: boolean;
  revision: number;
  bound: boolean;
  boundWorkspaceId: string | null;
  provenance: WorkspacePolicyProvenance;
}

export interface ResolvedWorkspaceAssignment {
  ownerSessionId: string;
  /** Real project association — never derived from the root below. */
  projectId: string | null;
  workspace: WorkspaceReference;
  baseWorkspaceRoot: string;
  baseRoot: string;
  effectiveWorkspace: WorkspaceReference;
  effectiveRoot: string;
  storageOwnership: WorkspaceStorageOwnership;
  sourceAccess: "read_only" | "read_write";
  placement: WorkspacePlacement;
  placementReason: WorkspacePlacementReason;
  isolationRequest: WorkspaceIsolationRequest;
  assignmentRevision: number;
  capturedPolicy: { isolateMainAgent: boolean; isolateMutatingSubagents: boolean; revision: number } | null;
  custodyRunSessionId: string | null;
}

export interface SessionWorkspaceStatus {
  sessionId: string;
  ownerKind: "main_session" | "delegated_run" | "not_applicable";
  /** `present` | `missing` | `not_applicable` | a refusal code such as `future_schema`. */
  policyState: string;
  policy: SessionWorkspacePolicyProjection | null;
  resolution: "assigned" | "unassigned" | "rootless" | "blocked" | "not_applicable";
  /** The unassigned reason (e.g. `pre_bind`) or blocked refusal code. */
  reason: string | null;
  /** User-owned project root, independent of the effective R/M/W checkout. */
  projectRoot: string | null;
  canRestoreJustChatting?: boolean;
  assignment: ResolvedWorkspaceAssignment | null;
  mainWorkspace?: {
    workspace: WorkspaceReference;
    root: string;
    finalizationState: "ready" | "in_progress" | "conflict" | "completed";
    finalizationAction?: "integrate" | "discard" | null;
    resultRevision?: number | null;
    conflictPaths: string[];
    blockers: MainFinalizationBlocker[];
    canIntegrate: boolean;
    canDiscard: boolean;
  } | null;
}

export interface MainFinalizationBlocker {
  kind: string;
  ownerSessionId?: string | null;
  resultRevision?: number | null;
  detail: string;
}

export interface MainFinalizationOutcome {
  status: "blocked" | "conflict" | "completed";
  action: "integrate" | "discard";
  workspace: WorkspaceReference;
  resultRevision?: number | null;
  blockers: MainFinalizationBlocker[];
  conflictPaths: string[];
}

/** Stable reason codes carried by `WorkspaceAssignmentRefused` errors. */
export const WORKSPACE_REFUSAL_CODES = {
  policyAlreadyBound: "policy_already_bound",
  workspaceAlreadyBound: "workspace_already_bound",
  stalePolicyRevision: "stale_policy_revision",
} as const;

/** The authoritative workspace policy and assignment of one session. */
export function sessionWorkspaceStatus(sessionId: string): Promise<SessionWorkspaceStatus> {
  return invoke<SessionWorkspaceStatus>(SESSION_COMMANDS.workspaceStatus, { sessionId });
}

/** Change the two isolation flags of an UNBOUND session. The backend refuses
 * with `policy_already_bound` once the session is bound and with
 * `stale_policy_revision` when `expectedRevision` is not current; renderer
 * state must be re-read rather than retried blindly. */
export function setSessionWorkspacePolicy(input: {
  sessionId: string;
  expectedRevision: number;
  isolateMainAgent: boolean;
  isolateMutatingSubagents: boolean;
}): Promise<SessionWorkspaceStatus> {
  return invoke<SessionWorkspaceStatus>(SESSION_COMMANDS.setWorkspacePolicy, input);
}

/** Finalize an isolated Main workspace into its exact external project parent (M → R). */
export function integrateMainChanges(sessionId: string): Promise<MainFinalizationOutcome> {
  return invoke<MainFinalizationOutcome>("integrate_main_changes", { sessionId });
}

/** Close an isolated Main epoch without applying M source changes to R. */
export function discardMainWorktree(sessionId: string): Promise<MainFinalizationOutcome> {
  return invoke<MainFinalizationOutcome>("discard_main_worktree", { sessionId });
}

export async function deleteSession(sessionId: string): Promise<DeleteSessionResult> {
  return invoke<DeleteSessionResult>(SESSION_COMMANDS.delete, { sessionId });
}

export async function deleteAllSessions(): Promise<DeleteAllSessionsResult> {
  return invoke<DeleteAllSessionsResult>(SESSION_COMMANDS.deleteAll);
}

export async function listTrashedSessions(): Promise<TrashSessionMetadata[]> {
  try {
    return await invoke<TrashSessionMetadata[]>(SESSION_COMMANDS.listTrash);
  } catch (error) {
    if (hasTauriRuntime()) throw error;
    return fetchDevSessionJson<TrashSessionMetadata[]>("/__codedweller/session-trash");
  }
}

export async function restoreTrashedSession(trashId: string): Promise<RestoreTrashSessionResult> {
  try {
    return await invoke<RestoreTrashSessionResult>(SESSION_COMMANDS.restoreTrash, { trashId });
  } catch (error) {
    if (hasTauriRuntime()) throw error;
    return fetchDevSessionJson<RestoreTrashSessionResult>("/__codedweller/session-trash/restore", {
      method: "POST",
      body: JSON.stringify({ trashId }),
    });
  }
}

export async function permanentlyDeleteTrashedSession(trashId: string): Promise<PermanentDeleteSessionResult> {
  try {
    return await invoke<PermanentDeleteSessionResult>(SESSION_COMMANDS.permanentDeleteTrash, { trashId });
  } catch (error) {
    if (hasTauriRuntime()) throw error;
    return fetchDevSessionJson<PermanentDeleteSessionResult>("/__codedweller/session-trash/permanent-delete", {
      method: "POST",
      body: JSON.stringify({ trashId }),
    });
  }
}

export async function emptySessionTrash(confirm: boolean): Promise<EmptySessionTrashResult> {
  try {
    return await invoke<EmptySessionTrashResult>(SESSION_COMMANDS.emptyTrash, { confirm });
  } catch (error) {
    if (hasTauriRuntime()) throw error;
    return fetchDevSessionJson<EmptySessionTrashResult>("/__codedweller/session-trash/empty", {
      method: "POST",
      body: JSON.stringify({ confirm }),
    });
  }
}

export async function getSessionTrashSettings(): Promise<SessionTrashSettings> {
  try {
    return await invoke<SessionTrashSettings>(SESSION_COMMANDS.getTrashSettings);
  } catch (error) {
    if (hasTauriRuntime()) throw error;
    return fetchDevSessionJson<SessionTrashSettings>("/__codedweller/session-trash/settings");
  }
}

export async function setSessionTrashSettings(
  autoPurgeEnabled: boolean,
  autoPurgeDays: 7 | 30 | 90,
): Promise<SessionTrashSettings> {
  try {
    return await invoke<SessionTrashSettings>(SESSION_COMMANDS.setTrashSettings, {
      autoPurgeEnabled,
      autoPurgeDays,
    });
  } catch (error) {
    if (hasTauriRuntime()) throw error;
    return fetchDevSessionJson<SessionTrashSettings>("/__codedweller/session-trash/settings", {
      method: "POST",
      body: JSON.stringify({ autoPurgeEnabled, autoPurgeDays }),
    });
  }
}

export async function runSessionTrashAutoPurge(): Promise<AutoPurgeSessionTrashResult> {
  try {
    return await invoke<AutoPurgeSessionTrashResult>(SESSION_COMMANDS.runTrashAutoPurge);
  } catch (error) {
    if (hasTauriRuntime()) throw error;
    return fetchDevSessionJson<AutoPurgeSessionTrashResult>("/__codedweller/session-trash/auto-purge", {
      method: "POST",
    });
  }
}
