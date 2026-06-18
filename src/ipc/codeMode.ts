import { invoke } from "../diagnostics/transitionInstrumentation";

export const CODE_MODE_COMMANDS = {
  setWorkspaceRoot: "set_workspace_root",
  getWorkspaceRoot: "get_workspace_root",
  workspaceTree: "workspace_tree",
  pendingDiffs: "pending_diffs",
  readWorkspaceFile: "read_workspace_file",
  registerPendingDiff: "register_pending_diff",
  acceptDiff: "accept_diff",
  acceptAllDiffs: "accept_all_diffs",
  rejectDiff: "reject_diff",
  workspaceGitDiff: "workspace_git_diff",
  workspaceGitStatus: "workspace_git_status",
  workspaceGitBranches: "workspace_git_branches",
  workspaceGitCheckoutBranch: "workspace_git_checkout_branch",
  workspaceGitCreateAndCheckoutBranch: "workspace_git_create_and_checkout_branch",
} as const;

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
}

export interface WorkspaceTree {
  root: string;
  branch: string;
  files: WorkspaceFileEntry[];
  aggregateAdded: number;
  aggregateRemoved: number;
}

export interface PendingDiff {
  path: string;
  oldContent: string;
  newContent: string;
  added: number;
  removed: number;
  registeredAt: string;
  previewRows?: PendingDiffPreviewRow[];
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

export async function codeModePendingDiffs(): Promise<PendingDiff[]> {
  return invoke<PendingDiff[]>(CODE_MODE_COMMANDS.pendingDiffs);
}

export async function codeModeReadWorkspaceFile(path: string): Promise<WorkspaceFileContent> {
  return invoke<WorkspaceFileContent>(CODE_MODE_COMMANDS.readWorkspaceFile, { path });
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

export async function codeModeWorkspaceGitDiff(scope: GitDiffScopeInput): Promise<WorkspaceGitDiff> {
  return invoke<WorkspaceGitDiff>(CODE_MODE_COMMANDS.workspaceGitDiff, { scope });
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
