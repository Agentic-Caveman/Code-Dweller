import { invoke } from "@tauri-apps/api/core";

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
  runProbe: "code_mode_run_probe",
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
}

export interface WorkspaceFileContent {
  path: string;
  content: string;
  readOnly: boolean;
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

export interface CodeModeProbeSummary {
  chunk: "T-26c";
  dataRoot: string;
  workspaceRootSet: boolean;
  workspaceRootPersisted: boolean;
  workspaceTreeRendersStats: boolean;
  pendingDiffDoesNotWriteBeforeAccept: boolean;
  acceptDiffWritesAndRefreshesTree: boolean;
  acceptAllDiffsAppliesAll: boolean;
  rejectDiffDiscardsWithoutWrite: boolean;
  outsideWorkspaceRejected: boolean;
  snapshotMarkerBeforeWrite: boolean;
  streamEventsRecorded: boolean;
  agenticPhasePathAvailable: boolean;
  t26aSourcesReused: boolean;
  browserDomConfirmed: boolean;
  workspaceRoot: string;
  pendingPath: string;
  tree: WorkspaceTree;
  pendingDiff?: PendingDiff | null;
  timestamp: string;
}

function hasTauriRuntime() {
  return Boolean((globalThis as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__);
}

async function fetchJson<T>(path: string): Promise<T> {
  const response = await fetch(path, { cache: "no-store" });
  if (!response.ok) throw new Error(`${path} returned HTTP ${response.status}`);
  return response.json() as Promise<T>;
}

async function fetchProbe(): Promise<CodeModeProbeSummary> {
  return fetchJson<CodeModeProbeSummary>("/__codedweller/code-mode-verification-state");
}

export async function codeModeSetWorkspaceRoot(path: string): Promise<WorkspaceRootState> {
  return invoke<WorkspaceRootState>(CODE_MODE_COMMANDS.setWorkspaceRoot, { path });
}

export async function codeModeGetWorkspaceRoot(): Promise<WorkspaceRootState> {
  if (hasTauriRuntime()) return invoke<WorkspaceRootState>(CODE_MODE_COMMANDS.getWorkspaceRoot);
  const summary = await fetchProbe();
  return { root: summary.workspaceRoot, persisted: summary.workspaceRootPersisted, dialogAvailable: false };
}

export async function codeModeWorkspaceTree(): Promise<WorkspaceTree> {
  if (hasTauriRuntime()) return invoke<WorkspaceTree>(CODE_MODE_COMMANDS.workspaceTree);
  return (await fetchProbe()).tree;
}

export async function codeModePendingDiffs(): Promise<PendingDiff[]> {
  if (hasTauriRuntime()) return invoke<PendingDiff[]>(CODE_MODE_COMMANDS.pendingDiffs);
  const pending = (await fetchProbe()).pendingDiff;
  return pending ? [pending] : [];
}

export async function codeModeReadWorkspaceFile(path: string): Promise<WorkspaceFileContent> {
  if (hasTauriRuntime()) return invoke<WorkspaceFileContent>(CODE_MODE_COMMANDS.readWorkspaceFile, { path });
  const summary = await fetchProbe();
  const pending = summary.pendingDiff;
  if (pending?.path === path) return { path, content: pending.oldContent, readOnly: true };
  return { path, content: "", readOnly: true };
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

export async function codeModeRunProbe(): Promise<CodeModeProbeSummary> {
  if (hasTauriRuntime()) return invoke<CodeModeProbeSummary>(CODE_MODE_COMMANDS.runProbe);
  return fetchProbe();
}

export async function fetchCodeModeProbeState(): Promise<CodeModeProbeSummary | null> {
  try {
    return await fetchProbe();
  } catch {
    return null;
  }
}
