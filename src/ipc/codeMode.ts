import { invoke } from "../diagnostics/transitionInstrumentation";

export const CODE_MODE_COMMANDS = {
  setWorkspaceRoot: "set_workspace_root",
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

export interface WorkspaceGitDiff {
  scopeKind: "file" | "folder" | "all";
  path?: string | null;
  diff: string;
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



export async function codeModeSetWorkspaceRoot(path: string): Promise<WorkspaceRootState> {
  return invoke<WorkspaceRootState>(CODE_MODE_COMMANDS.setWorkspaceRoot, { path });
}

export async function codeModeGetWorkspaceRoot(): Promise<WorkspaceRootState> {
  return invoke<WorkspaceRootState>(CODE_MODE_COMMANDS.getWorkspaceRoot);
}

export async function codeModeWorkspaceTree(): Promise<WorkspaceTree> {
  return invoke<WorkspaceTree>(CODE_MODE_COMMANDS.workspaceTree);
}

export async function codeModeGetEditPolicy(): Promise<EditPolicy> {
  return invoke<EditPolicy>(CODE_MODE_COMMANDS.getEditPolicy);
}

export async function codeModeSetEditPolicy(policy: EditPolicy): Promise<EditPolicy> {
  return invoke<EditPolicy>(CODE_MODE_COMMANDS.setEditPolicy, { policy });
}

export async function codeModePendingDiffs(): Promise<PendingDiff[]> {
  return invoke<PendingDiff[]>(CODE_MODE_COMMANDS.pendingDiffs);
}

export async function codeModeAppliedDiffs(): Promise<AppliedDiff[]> {
  return invoke<AppliedDiff[]>(CODE_MODE_COMMANDS.appliedDiffs);
}

export async function codeModeReadWorkspaceFile(path: string): Promise<WorkspaceFileContent> {
  return invoke<WorkspaceFileContent>(CODE_MODE_COMMANDS.readWorkspaceFile, { path });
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

export async function codeModeRegisterPendingDiff(path: string, newContent: string): Promise<PendingDiff> {
  return invoke<PendingDiff>(CODE_MODE_COMMANDS.registerPendingDiff, { input: { path, newContent } });
}

export async function codeModeAcceptDiff(path: string): Promise<ApplyDiffResult> {
  return invoke<ApplyDiffResult>(CODE_MODE_COMMANDS.acceptDiff, { path });
}

export async function codeModeAcceptAllDiffs(): Promise<AcceptAllDiffsResult> {
  return invoke<AcceptAllDiffsResult>(CODE_MODE_COMMANDS.acceptAllDiffs);
}

export async function codeModeRejectDiff(path: string): Promise<WorkspaceTree> {
  return invoke<WorkspaceTree>(CODE_MODE_COMMANDS.rejectDiff, { path });
}

export async function codeModeAppliedDiffPreview(path: string): Promise<AppliedDiffPreview> {
  return invoke<AppliedDiffPreview>(CODE_MODE_COMMANDS.appliedDiffPreview, { path });
}

export async function codeModeUndoAppliedDiff(path: string): Promise<WorkspaceTree> {
  return invoke<WorkspaceTree>(CODE_MODE_COMMANDS.undoAppliedDiff, { path });
}

export async function codeModeUndoAllAppliedDiffs(): Promise<WorkspaceTree> {
  return invoke<WorkspaceTree>(CODE_MODE_COMMANDS.undoAllAppliedDiffs);
}

export async function codeModeWorkspaceGitDiff(scope: GitDiffScopeInput): Promise<WorkspaceGitDiff> {
  return invoke<WorkspaceGitDiff>(CODE_MODE_COMMANDS.workspaceGitDiff, { scope });
}

export async function codeModeWorkspaceAbsolutePath(path: string): Promise<string> {
  return invoke<string>(CODE_MODE_COMMANDS.workspaceAbsolutePath, { path });
}

export async function codeModeRevealWorkspacePath(path: string): Promise<void> {
  return invoke<void>(CODE_MODE_COMMANDS.revealWorkspacePath, { path });
}

export async function codeModeWorkspaceGitStatus(): Promise<WorkspaceGitStatus> {
  return invoke<WorkspaceGitStatus>(CODE_MODE_COMMANDS.workspaceGitStatus);
}

export async function codeModeWorkspaceGitBranches(): Promise<WorkspaceGitBranches> {
  return invoke<WorkspaceGitBranches>(CODE_MODE_COMMANDS.workspaceGitBranches);
}

export async function codeModeWorkspaceGitCheckoutBranch(branchName: string): Promise<WorkspaceGitStatus> {
  return invoke<WorkspaceGitStatus>(CODE_MODE_COMMANDS.workspaceGitCheckoutBranch, { branchName });
}

export async function codeModeWorkspaceGitCreateAndCheckoutBranch(branchName: string): Promise<WorkspaceGitStatus> {
  return invoke<WorkspaceGitStatus>(CODE_MODE_COMMANDS.workspaceGitCreateAndCheckoutBranch, { branchName });
}
