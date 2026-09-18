import { invoke } from "../diagnostics/transitionInstrumentation";

export const CODE_MODE_COMMANDS = {
  setWorkspaceRoot: "set_workspace_root",
  clearWorkspaceRoot: "clear_workspace_root",
  getWorkspaceRoot: "get_workspace_root",
  workspaceTree: "workspace_tree",
  getEditPolicy: "get_edit_policy",
  setEditPolicy: "set_edit_policy",
  pendingDiffs: "pending_diffs",
  appliedDiffs: "applied_diffs",
  readWorkspaceFile: "read_workspace_file",
  readOutputArtifact: "read_output_artifact",
  registerPendingDiff: "register_pending_diff",
  acceptDiff: "accept_diff",
  acceptAllDiffs: "accept_all_diffs",
  rejectDiff: "reject_diff",
  appliedDiffPreview: "applied_diff_preview",
  undoAppliedDiff: "undo_applied_diff",
  undoAllAppliedDiffs: "undo_all_applied_diffs",
  workspaceGitDiff: "workspace_git_diff",
  workspaceGitStatus: "workspace_git_status",
  workspaceGitBranches: "workspace_git_branches",
  workspaceGitCheckoutBranch: "workspace_git_checkout_branch",
  workspaceGitCreateAndCheckoutBranch: "workspace_git_create_and_checkout_branch",
  workspaceAbsolutePath: "workspace_absolute_path",
  revealWorkspacePath: "reveal_workspace_path",
} as const;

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
  truncated: boolean;
  limit: number;
  totalFiles: number;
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
/** Return the picker to "select root". The backend copy has to be cleared too:
 *  clearing only the frontend store left every backend consumer answering with
 *  the previous folder while the picker read empty. */
export function codeModeClearWorkspaceRoot(sessionId?: string | null): Promise<WorkspaceRootState> {
  return invoke<WorkspaceRootState>(CODE_MODE_COMMANDS.clearWorkspaceRoot, sessionScope(sessionId));
}


export async function codeModeGetWorkspaceRoot(sessionId?: string | null): Promise<WorkspaceRootState> {
  return invoke<WorkspaceRootState>(CODE_MODE_COMMANDS.getWorkspaceRoot, sessionScope(sessionId));
}

export async function codeModeWorkspaceTree(sessionId?: string | null): Promise<WorkspaceTree> {
  return invoke<WorkspaceTree>(CODE_MODE_COMMANDS.workspaceTree, sessionScope(sessionId));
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

export async function codeModeReadWorkspaceFile(path: string, sessionId?: string | null): Promise<WorkspaceFileContent> {
  return invoke<WorkspaceFileContent>(CODE_MODE_COMMANDS.readWorkspaceFile, { path, ...sessionScope(sessionId) });
}

/**
 * Reads a produced deliverable by absolute path for the Artifacts-card preview.
 * Bound to the run's output roots (the_cave / source root) rather than the
 * selected workspace root, so previews work even when the deliverable was
 * written outside a user-chosen code-mode root.
 */
export async function codeModeReadOutputArtifact(path: string): Promise<WorkspaceFileContent> {
  return invoke<WorkspaceFileContent>(CODE_MODE_COMMANDS.readOutputArtifact, { path });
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

export async function codeModeWorkspaceGitDiff(
  scope: GitDiffScopeInput,
  options: { maxBytes?: number; cursor?: string | null } = {},
  sessionId?: string | null,
): Promise<WorkspaceGitDiff> {
  return invoke<WorkspaceGitDiff>(CODE_MODE_COMMANDS.workspaceGitDiff, {
    scope,
    ...(options.maxBytes === undefined ? {} : { maxBytes: options.maxBytes }),
    ...(options.cursor ? { cursor: options.cursor } : {}),
    ...sessionScope(sessionId),
  });
}

export async function codeModeWorkspaceAbsolutePath(path: string, sessionId?: string | null): Promise<string> {
  return invoke<string>(CODE_MODE_COMMANDS.workspaceAbsolutePath, { path, ...sessionScope(sessionId) });
}

export async function codeModeRevealWorkspacePath(path: string, sessionId?: string | null): Promise<void> {
  return invoke<void>(CODE_MODE_COMMANDS.revealWorkspacePath, { path, ...sessionScope(sessionId) });
}

export async function codeModeWorkspaceGitStatus(sessionId?: string | null): Promise<WorkspaceGitStatus> {
  return invoke<WorkspaceGitStatus>(CODE_MODE_COMMANDS.workspaceGitStatus, sessionScope(sessionId));
}

export async function codeModeWorkspaceGitBranches(sessionId?: string | null): Promise<WorkspaceGitBranches> {
  return invoke<WorkspaceGitBranches>(CODE_MODE_COMMANDS.workspaceGitBranches, sessionScope(sessionId));
}

export async function codeModeWorkspaceGitCheckoutBranch(branchName: string, sessionId?: string | null): Promise<WorkspaceGitStatus> {
  return invoke<WorkspaceGitStatus>(CODE_MODE_COMMANDS.workspaceGitCheckoutBranch, { branchName, ...sessionScope(sessionId) });
}

export async function codeModeWorkspaceGitCreateAndCheckoutBranch(branchName: string, sessionId?: string | null): Promise<WorkspaceGitStatus> {
  return invoke<WorkspaceGitStatus>(CODE_MODE_COMMANDS.workspaceGitCreateAndCheckoutBranch, { branchName, ...sessionScope(sessionId) });
}
