import { invoke } from "../diagnostics/transitionInstrumentation";

export const CODE_MODE_COMMANDS = {
  setWorkspaceRoot: "set_workspace_root",
  clearWorkspaceRoot: "clear_workspace_root",
  selectJustChatting: "select_just_chatting",
  getWorkspaceRoot: "get_workspace_root",
  workspaceTree: "workspace_tree",
  acquireWorkspaceWatch: "acquire_workspace_watch",
  releaseWorkspaceWatch: "release_workspace_watch",
  workspaceDirectory: "workspace_directory",
  workspaceFileSearch: "workspace_file_search",
  getEditPolicy: "get_edit_policy",
  setEditPolicy: "set_edit_policy",
  pendingDiffs: "pending_diffs",
  appliedDiffs: "applied_diffs",
  acknowledgeAppliedDiff: "acknowledge_applied_diff",
  readWorkspaceFile: "read_workspace_file",
  readAdditionalCitationFile: "read_additional_citation_file",
  readOutputArtifact: "read_output_artifact",
  registerPendingDiff: "register_pending_diff",
  acceptDiff: "accept_diff",
  acceptAllDiffs: "accept_all_diffs",
  rejectDiff: "reject_diff",
  appliedDiffPreview: "applied_diff_preview",
  undoAppliedDiff: "undo_applied_diff",
  undoAllAppliedDiffs: "undo_all_applied_diffs",
  undoAssistantTurn: "undo_assistant_turn",
  turnEditDiffPage: "turn_edit_diff_page",
  workspaceGitDiff: "workspace_git_diff",
  workspaceGitRecentCommits: "workspace_git_recent_commits",
  workspaceGitStatus: "workspace_git_status",
  workspaceGitActionState: "workspace_git_action_state",
  workspaceGitReviewFile: "workspace_git_review_file",
  workspaceGitCommit: "workspace_git_commit",
  workspaceGitPush: "workspace_git_push",
  workspaceGitCreatePr: "workspace_git_create_pr",
  workspaceGitBranches: "workspace_git_branches",
  workspaceGitCheckoutBranch: "workspace_git_checkout_branch",
  workspaceGitCreateAndCheckoutBranch: "workspace_git_create_and_checkout_branch",
  workspaceAbsolutePath: "workspace_absolute_path",
  revealWorkspacePath: "reveal_workspace_path",
  openWorkspaceFileDefault: "open_workspace_file_default",
} as const;

export async function codeModeReleaseWorkspaceWatch(sessionId: string, consumerId?: string): Promise<void> {
  return invoke<void>(CODE_MODE_COMMANDS.releaseWorkspaceWatch, {
    sessionId,
    consumerId: consumerId ?? null,
  });
}

export type EditPolicy = "ledger" | "staging";

export interface WorkspaceRootState {
  root?: string | null;
  persisted: boolean;
  dialogAvailable: boolean;
}

export interface WorkspaceFileEntry {
  path: string;
  added: number;
  removed: number;
  pending: boolean;
  untracked: boolean;
  modified: boolean;
}

export interface WorkspaceDirectoryStat {
  path: string;
  added: number;
  removed: number;
  pending: boolean;
}

export interface WorkspaceTree {
  root: string;
  branch: string;
  files: WorkspaceFileEntry[];
  aggregateAdded: number;
  aggregateRemoved: number;
  directoryStats: WorkspaceDirectoryStat[];
}

export interface WorkspaceDirectoryEntry {
  name: string;
  path: string;
  isDirectory: boolean;
}

export interface WorkspaceDirectoryListing {
  path: string;
  entries: WorkspaceDirectoryEntry[];
}

export interface WorkspaceFileSearchResult {
  query: string;
  files: WorkspaceFileEntry[];
  directoryStats: WorkspaceDirectoryStat[];
}

export interface PendingDiff {
  path: string;
  oldContent: string;
  newContent: string;
  added: number;
  removed: number;
  registeredAt: string;
  previewRows?: PendingDiffPreviewRow[];
  // Assistant/host message id of the turn that created this staged edit, kept so
  // acceptance preserves turn correlation for workspace restore.
  turnId?: string | null;
}

export interface AppliedDiffPreview {
  path: string;
  diff: string;
  truncated: boolean;
  /** The file is gone from disk — not a failed preview. */
  missing: boolean;
}

export interface PendingDiffPreviewRow {
  n: number;
  type: "ctx" | "rem" | "add";
  code: string;
}

export interface WorkspaceFileContent {
  path: string;
  content: string;
  readOnly: boolean;
  tooLarge: boolean;
  sizeBytes: number;
  limitBytes: number;
  message?: string | null;
}

export interface AppliedDiff {
  path: string;
  snapshotPath: string;
  added: number;
  removed: number;
  turnId?: string | null;
  evidenceId?: string | null;
  requestId?: string | null;
  sessionId?: string | null;
  appliedAt: string;
  existed: boolean;
  beforeHash?: string;
  afterHash?: string;
}

export interface ApplyDiffResult {
  path: string;
  applied: boolean;
  snapshotPath?: string | null;
  tree: WorkspaceTree;
}

export interface AcceptAllDiffsResult {
  applied: ApplyDiffResult[];
  tree: WorkspaceTree;
}

export type TurnUndoStatus =
  | "undone"
  | "alreadyUndone"
  | "conflict"
  | "partialUndo"
  | "unsupported"
  | "notFound";

export interface TurnUndoConflict {
  path: string;
  expectedSha256: string;
  actualSha256: string;
  expectedExisted: boolean;
  actualExisted: boolean;
  reason: string;
}

export interface TurnUndoResult {
  evidenceId: string;
  status: TurnUndoStatus;
  restoredPaths?: string[];
  unrestoredPaths?: string[];
  conflicts?: TurnUndoConflict[];
  recoveryId?: string | null;
  detail?: string | null;
}

export interface TurnEditDiffPage {
  evidenceId: string;
  path: string;
  diff: string;
  returnedBytes: number;
  totalBytes: number;
  complete: boolean;
  nextCursor?: string | null;
  coverage: "tracked" | "untracked_mutation" | "unsupported";
}

/** Typed diff scope sent to the backend; never raw command text. */
export type GitDiffScopeInput =
  | { kind: "file"; path: string }
  | { kind: "folder"; path: string }
  | { kind: "all" };

export interface WorkspaceGitDiffFile {
  path: string;
  oldPath?: string | null;
  newPath?: string | null;
  status: string;
  addedLines: number;
  removedLines: number;
  sizeBytes?: number | null;
  diffBytes?: number | null;
  identity?: {
    sha256: string;
    byteLength: number;
    modifiedAt?: string | null;
  } | null;
  summary: string;
  bodyOmitted: boolean;
  contentAvailable: boolean;
  contentComplete: boolean;
}

export interface WorkspaceGitDiff {
  scopeKind: "file" | "folder" | "all";
  view?: "uncommitted" | "unstaged" | "staged" | "committed" | "branch";
  commitOid?: string | null;
  /** Pinned patch baseline; "(initial)" for an unborn repository. */
  headOid?: string;
  path?: string | null;
  diff: string;
  fileIndex?: WorkspaceGitDiffFile[];
  totalBytes?: number | null;
  returnedBytes?: number;
  nextCursor?: string | null;
  complete?: boolean;
}

export interface WorkspaceGitStatus {
  currentBranch: string;
  detached: boolean;
  hasChanges: boolean;
  stagedCount: number;
  unstagedCount: number;
  untrackedCount: number;
  ahead?: number | null;
  behind?: number | null;
  /** Whole-workspace totals from the same index as the detailed Git diff. */
  addedLines?: number;
  removedLines?: number;
}

export interface WorkspaceGitActionFile {
  path: string;
  staged: boolean;
  unstaged: boolean;
  addedLines: number;
  removedLines: number;
  stagedAddedLines: number;
  stagedRemovedLines: number;
}

export interface GitReviewedFile {
  path: string;
  revision: string;
  contentHash: string;
  reviewReceipt: string;
}

export interface GitFileReview extends GitReviewedFile {
  diff: string;
  includeUnstaged: boolean;
}

export interface WorkspaceGitActionState {
  status: WorkspaceGitStatus;
  files: WorkspaceGitActionFile[];
  /** Accepted session-family edits whose entire current file requires review. */
  reviewRequiredFiles: WorkspaceGitActionFile[];
  excludedCount: number;
  excludedFiles: WorkspaceGitActionFile[];
  canCommit: boolean;
  canPush: boolean;
  canPushAfterCommit: boolean;
  pushTargets: WorkspaceGitPushTarget[];
  pushRemote: string | null;
  pushTarget: string | null;
  trackingBranch: string | null;
  githubCliAvailable: boolean;
  githubRepository: string | null;
  prBaseBranch: string | null;
  prBlockedReason: string | null;
  blockedReason: string | null;
  commitBlockedReason: string | null;
  pushBlockedReason: string | null;
  revision: string;
}

export interface WorkspaceGitPushTarget {
  remote: string;
  branch: string;
  url: string;
  trackingBranch: string | null;
  githubRepository: string | null;
  defaultBranch: string | null;
  canPush: boolean;
  canPushAfterCommit: boolean;
}

export interface WorkspaceGitPrResult {
  url: string;
  repository: string;
  baseBranch: string;
  headBranch: string;
}

export interface WorkspaceGitBranches {
  current?: string | null;
  local: string[];
  remote: string[];
}



function sessionScope(sessionId?: string | null): { sessionId: string | null } {
  return { sessionId: sessionId ?? null };
}

export async function codeModeSetWorkspaceRoot(
  path: string,
  sessionId?: string | null,
): Promise<WorkspaceRootState> {
  return invoke<WorkspaceRootState>(CODE_MODE_COMMANDS.setWorkspaceRoot, {
    path,
    sessionId: sessionId ?? null,
  });
}
/** Return the picker to "select project". The backend copy has to be cleared too:
 *  clearing only the frontend store left every backend consumer answering with
 *  the previous folder while the picker read empty. */
export function codeModeClearWorkspaceRoot(sessionId?: string | null): Promise<WorkspaceRootState> {
  return invoke<WorkspaceRootState>(CODE_MODE_COMMANDS.clearWorkspaceRoot, sessionScope(sessionId));
}

export function codeModeSelectJustChatting(sessionId: string): Promise<WorkspaceRootState> {
  return invoke<WorkspaceRootState>(CODE_MODE_COMMANDS.selectJustChatting, { sessionId });
}


export async function codeModeGetWorkspaceRoot(sessionId?: string | null): Promise<WorkspaceRootState> {
  return invoke<WorkspaceRootState>(CODE_MODE_COMMANDS.getWorkspaceRoot, sessionScope(sessionId));
}

export async function codeModeWorkspaceTree(sessionId?: string | null): Promise<WorkspaceTree> {
  return invoke<WorkspaceTree>(CODE_MODE_COMMANDS.workspaceTree, sessionScope(sessionId));
}

export async function codeModeAcquireWorkspaceWatch(sessionId: string, consumerId: string): Promise<void> {
  return invoke<void>(CODE_MODE_COMMANDS.acquireWorkspaceWatch, { sessionId, consumerId });
}

export async function codeModeWorkspaceDirectory(
  path: string,
  sessionId?: string | null,
): Promise<WorkspaceDirectoryListing> {
  return invoke<WorkspaceDirectoryListing>(CODE_MODE_COMMANDS.workspaceDirectory, {
    path: path || null,
    ...sessionScope(sessionId),
  });
}

export async function codeModeWorkspaceFileSearch(
  query: string,
  sessionId?: string | null,
): Promise<WorkspaceFileSearchResult> {
  return invoke<WorkspaceFileSearchResult>(CODE_MODE_COMMANDS.workspaceFileSearch, {
    query,
    ...sessionScope(sessionId),
  });
}

export async function codeModeGetEditPolicy(sessionId?: string | null): Promise<EditPolicy> {
  return invoke<EditPolicy>(CODE_MODE_COMMANDS.getEditPolicy, sessionScope(sessionId));
}

export async function codeModeSetEditPolicy(
  policy: EditPolicy,
  sessionId?: string | null,
): Promise<EditPolicy> {
  return invoke<EditPolicy>(CODE_MODE_COMMANDS.setEditPolicy, { policy, ...sessionScope(sessionId) });
}

export async function codeModePendingDiffs(sessionId?: string | null): Promise<PendingDiff[]> {
  return invoke<PendingDiff[]>(CODE_MODE_COMMANDS.pendingDiffs, sessionScope(sessionId));
}

export async function codeModeAppliedDiffs(sessionId?: string | null): Promise<AppliedDiff[]> {
  return invoke<AppliedDiff[]>(CODE_MODE_COMMANDS.appliedDiffs, sessionScope(sessionId));
}

export async function codeModeAcknowledgeAppliedDiff(path: string, sessionId?: string | null): Promise<AppliedDiff[]> {
  return invoke<AppliedDiff[]>(CODE_MODE_COMMANDS.acknowledgeAppliedDiff, { path, ...sessionScope(sessionId) });
}

export async function codeModeReadWorkspaceFile(path: string, sessionId?: string | null): Promise<WorkspaceFileContent> {
  return invoke<WorkspaceFileContent>(CODE_MODE_COMMANDS.readWorkspaceFile, { path, ...sessionScope(sessionId) });
}

export async function codeModeReadAdditionalCitationFile(path: string, sessionId: string): Promise<WorkspaceFileContent> {
  return invoke<WorkspaceFileContent>(CODE_MODE_COMMANDS.readAdditionalCitationFile, { path, sessionId });
}

/**
 * Reads a produced deliverable by absolute path for the Artifacts-card preview.
 * The backend resolves the owner session's persisted project root and app output
 * roots, so an external project report remains previewable after recovery.
 */
export async function codeModeReadOutputArtifact(path: string, sessionId: string): Promise<WorkspaceFileContent> {
  return invoke<WorkspaceFileContent>(CODE_MODE_COMMANDS.readOutputArtifact, { path, sessionId });
}

export async function codeModeRegisterPendingDiff(
  path: string,
  newContent: string,
  sessionId?: string | null,
): Promise<PendingDiff> {
  return invoke<PendingDiff>(CODE_MODE_COMMANDS.registerPendingDiff, {
    input: { path, newContent },
    ...sessionScope(sessionId),
  });
}

export async function codeModeAcceptDiff(path: string, sessionId?: string | null): Promise<ApplyDiffResult> {
  return invoke<ApplyDiffResult>(CODE_MODE_COMMANDS.acceptDiff, { path, ...sessionScope(sessionId) });
}

export async function codeModeAcceptAllDiffs(sessionId?: string | null): Promise<AcceptAllDiffsResult> {
  return invoke<AcceptAllDiffsResult>(CODE_MODE_COMMANDS.acceptAllDiffs, sessionScope(sessionId));
}

export async function codeModeRejectDiff(path: string, sessionId?: string | null): Promise<WorkspaceTree> {
  return invoke<WorkspaceTree>(CODE_MODE_COMMANDS.rejectDiff, { path, ...sessionScope(sessionId) });
}

export async function codeModeAppliedDiffPreview(path: string, sessionId?: string | null): Promise<AppliedDiffPreview> {
  return invoke<AppliedDiffPreview>(CODE_MODE_COMMANDS.appliedDiffPreview, { path, ...sessionScope(sessionId) });
}

export async function codeModeUndoAppliedDiff(path: string, sessionId?: string | null): Promise<WorkspaceTree> {
  return invoke<WorkspaceTree>(CODE_MODE_COMMANDS.undoAppliedDiff, { path, ...sessionScope(sessionId) });
}

export async function codeModeUndoAllAppliedDiffs(sessionId?: string | null): Promise<WorkspaceTree> {
  return invoke<WorkspaceTree>(CODE_MODE_COMMANDS.undoAllAppliedDiffs, sessionScope(sessionId));
}

export async function codeModeUndoAssistantTurn(
  evidenceId: string,
  sessionId: string,
): Promise<TurnUndoResult> {
  return invoke<TurnUndoResult>(CODE_MODE_COMMANDS.undoAssistantTurn, { evidenceId, sessionId });
}

export async function codeModeTurnEditDiffPage(
  evidenceId: string,
  path: string,
  sessionId: string,
  options: { cursor?: string | null; maxBytes?: number } = {},
): Promise<TurnEditDiffPage> {
  return invoke<TurnEditDiffPage>(CODE_MODE_COMMANDS.turnEditDiffPage, {
    evidenceId,
    path,
    sessionId,
    ...(options.cursor ? { cursor: options.cursor } : {}),
    ...(options.maxBytes === undefined ? {} : { maxBytes: options.maxBytes }),
  });
}

export async function codeModeWorkspaceGitDiff(
  scope: GitDiffScopeInput,
  options: { maxBytes?: number; cursor?: string | null; view?: "uncommitted" | "unstaged" | "staged" | "committed" | "branch"; commitOid?: string | null } = {},
  sessionId?: string | null,
): Promise<WorkspaceGitDiff> {
  return invoke<WorkspaceGitDiff>(CODE_MODE_COMMANDS.workspaceGitDiff, {
    scope,
    ...(options.maxBytes === undefined ? {} : { maxBytes: options.maxBytes }),
    ...(options.cursor ? { cursor: options.cursor } : {}),
    ...(options.view ? { view: options.view } : {}),
    ...(options.commitOid ? { commitOid: options.commitOid } : {}),
    ...sessionScope(sessionId),
  });
}

export interface GitRecentCommit {
  oid: string;
  subject: string;
}

export async function codeModeWorkspaceGitRecentCommits(sessionId?: string | null): Promise<GitRecentCommit[]> {
  return invoke<GitRecentCommit[]>(CODE_MODE_COMMANDS.workspaceGitRecentCommits, sessionScope(sessionId));
}

export async function codeModeWorkspaceAbsolutePath(path: string, sessionId?: string | null): Promise<string> {
  return invoke<string>(CODE_MODE_COMMANDS.workspaceAbsolutePath, { path, ...sessionScope(sessionId) });
}

export async function codeModeRevealWorkspacePath(path: string, sessionId?: string | null): Promise<void> {
  return invoke<void>(CODE_MODE_COMMANDS.revealWorkspacePath, { path, ...sessionScope(sessionId) });
}

export async function codeModeActOnAdditionalCitationFile(path: string, sessionId: string, action: "reveal" | "open-default"): Promise<void> {
  return invoke<void>("act_on_additional_citation_file", { path, sessionId, action });
}

/** Human-only local file preview. Session identity resolves relative paths;
 * OS permissions govern access. This does not grant an agent any authority. */
export async function codeModeReadUserCitationFile(path: string, sourceSessionId: string): Promise<WorkspaceFileContent> {
  return invoke<WorkspaceFileContent>("read_user_citation_file", { path, sourceSessionId });
}

/** An explicit click opens a directory in Explorer, or returns a read-only file preview. */
export async function codeModeOpenUserCitation(path: string, sourceSessionId: string): Promise<WorkspaceFileContent | null> {
  return invoke<WorkspaceFileContent | null>("open_user_citation", { path, sourceSessionId });
}

export async function codeModeResolveUserCitationPath(path: string, sourceSessionId: string): Promise<string> {
  return invoke<string>("resolve_user_citation_path", { path, sourceSessionId });
}

export async function codeModeActOnUserCitationFile(path: string, sourceSessionId: string, action: "reveal" | "open-default"): Promise<void> {
  return invoke<void>("act_on_user_citation_file", { path, sourceSessionId, action });
}

export async function codeModeOpenWorkspaceFileDefault(path: string, sessionId?: string | null): Promise<void> {
  return invoke<void>(CODE_MODE_COMMANDS.openWorkspaceFileDefault, { path, ...sessionScope(sessionId) });
}

export async function codeModeWorkspaceGitStatus(sessionId?: string | null): Promise<WorkspaceGitStatus | null> {
  return invoke<WorkspaceGitStatus | null>(CODE_MODE_COMMANDS.workspaceGitStatus, sessionScope(sessionId));
}

export function codeModeWorkspaceGitActionState(sessionId: string): Promise<WorkspaceGitActionState> {
  return invoke<WorkspaceGitActionState>(CODE_MODE_COMMANDS.workspaceGitActionState, { sessionId });
}

export function codeModeWorkspaceGitReviewFile(
  sessionId: string,
  path: string,
  includeUnstaged: boolean,
  expectedRevision: string,
): Promise<GitFileReview> {
  return invoke<GitFileReview>(CODE_MODE_COMMANDS.workspaceGitReviewFile, {
    sessionId, path, includeUnstaged, expectedRevision,
  });
}

export function codeModeWorkspaceGitCommit(
  sessionId: string,
  message: string,
  includeUnstaged: boolean,
  expectedRevision: string,
  reviewedPaths: string[] = [],
  reviewedFiles: GitReviewedFile[] = [],
  selectedAutomatic?: string[],
): Promise<WorkspaceGitStatus> {
  return invoke<WorkspaceGitStatus>(CODE_MODE_COMMANDS.workspaceGitCommit, { sessionId, message, includeUnstaged, expectedRevision, reviewedPaths, reviewedFiles, selectedAutomatic: selectedAutomatic ?? null });
}

export function codeModeWorkspaceGitPush(
  sessionId: string,
  expectedRevision: string,
  remote?: string | null,
): Promise<WorkspaceGitStatus> {
  return invoke<WorkspaceGitStatus>(CODE_MODE_COMMANDS.workspaceGitPush, {
    sessionId,
    expectedRevision,
    remote: remote ?? null,
  });
}

export function codeModeWorkspaceGitCreatePr(
  sessionId: string,
  remote: string,
  baseBranch: string,
  title: string,
  expectedRevision: string,
  body = "",
): Promise<WorkspaceGitPrResult> {
  return invoke<WorkspaceGitPrResult>(CODE_MODE_COMMANDS.workspaceGitCreatePr, {
    sessionId,
    remote,
    baseBranch,
    title,
    expectedRevision,
    body,
  });
}

export async function codeModeWorkspaceGitBranches(sessionId?: string | null): Promise<WorkspaceGitBranches | null> {
  return invoke<WorkspaceGitBranches | null>(CODE_MODE_COMMANDS.workspaceGitBranches, sessionScope(sessionId));
}

export async function codeModeWorkspaceGitCheckoutBranch(branchName: string, sessionId?: string | null): Promise<WorkspaceGitStatus> {
  return invoke<WorkspaceGitStatus>(CODE_MODE_COMMANDS.workspaceGitCheckoutBranch, { branchName, ...sessionScope(sessionId) });
}

export async function codeModeWorkspaceGitCreateAndCheckoutBranch(branchName: string, sessionId?: string | null): Promise<WorkspaceGitStatus> {
  return invoke<WorkspaceGitStatus>(CODE_MODE_COMMANDS.workspaceGitCreateAndCheckoutBranch, { branchName, ...sessionScope(sessionId) });
}
