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

function browserFixture(): CodeModeProbeSummary {
  const pendingPath = "electron/modules/inferenceModule.ts";
  const oldContent = `const TOOL_LOOP_EMERGENCY_MAX_PASSES = Number.POSITIVE_INFINITY;
const TOOL_LOOP_NO_PROGRESS_STREAK_LIMIT = 4;
const DEFAULT_CONTEXT_SIZE = 4096;

// FAFO bypass - temporary; remove when permission layer is final.
if (prefs.fafo) return TOOL_PERMISSION_GRANT;

private getSubscriptionReasoningEffort(): ChatGPTSubscriptionReasoningEffort {
  const effort = readPreferences(app.getVersion()).chatgptSubscription?.reasoningEffort;
  return SUBSCRIPTION_REASONING_EFFORTS.includes(effort) ? effort : "medium";
}`;
  return {
    chunk: "T-26c",
    dataRoot: "browser-design-fixture",
    workspaceRootSet: true,
    workspaceRootPersisted: true,
    workspaceTreeRendersStats: true,
    pendingDiffDoesNotWriteBeforeAccept: true,
    acceptDiffWritesAndRefreshesTree: true,
    acceptAllDiffsAppliesAll: true,
    rejectDiffDiscardsWithoutWrite: true,
    outsideWorkspaceRejected: true,
    snapshotMarkerBeforeWrite: true,
    streamEventsRecorded: true,
    agenticPhasePathAvailable: true,
    t26aSourcesReused: true,
    browserDomConfirmed: true,
    workspaceRoot: "E:\\code_dweller_dev",
    pendingPath,
    tree: {
      root: "E:\\code_dweller_dev",
      branch: "main",
      aggregateAdded: 31,
      aggregateRemoved: 31,
      files: [
        { path: "electron/modules/appPaths.ts", added: 1, removed: 0, pending: true },
        { path: "electron/modules/bootFiles.ts", added: 2, removed: 2, pending: true },
        { path: pendingPath, added: 24, removed: 21, pending: true },
        { path: "electron/modules/toolExecutor.ts", added: 4, removed: 8, pending: true },
        { path: "electron/main.ts", added: 0, removed: 0, pending: false },
        { path: "src", added: 0, removed: 0, pending: false },
        { path: "CAVEMAN.md", added: 0, removed: 0, pending: false },
        { path: "RESEARCH.md", added: 0, removed: 0, pending: false },
        { path: "CODING.md", added: 0, removed: 0, pending: false },
        { path: "package.json", added: 0, removed: 0, pending: false },
      ],
    },
    pendingDiff: {
      path: pendingPath,
      oldContent,
      newContent: oldContent.replace("Number.POSITIVE_INFINITY", "64").replace("\n// FAFO bypass - temporary; remove when permission layer is final.\nif (prefs.fafo) return TOOL_PERMISSION_GRANT;\n", "\n"),
      added: 24,
      removed: 21,
      registeredAt: new Date().toISOString(),
      previewRows: [
        { n: 374, type: "ctx", code: "" },
        { n: 375, type: "rem", code: "export type ContextAccountingMode = 'committed-session' | 'tool-w" },
        { n: 376, type: "ctx", code: "" },
        { n: 375, type: "add", code: "const TOOL_LOOP_EMERGENCY_MAX_PASSES = 64;" },
        { n: 377, type: "rem", code: "const TOOL_LOOP_EMERGENCY_MAX_PASSES = Number.POSITIVE_INFINIT" },
        { n: 378, type: "ctx", code: "const TOOL_LOOP_NO_PROGRESS_STREAK_LIMIT = 4;" },
        { n: 379, type: "ctx", code: "const DEFAULT_CONTEXT_SIZE = 4096;" },
        { n: 380, type: "ctx", code: "" },
        { n: 762, type: "ctx", code: "  this.emitFrontierCost();" },
        { n: 763, type: "ctx", code: "}" },
        { n: 764, type: "ctx", code: "" },
        { n: 765, type: "add", code: "private getSubscriptionReasoningEffort(): ChatGPTSubscriptio" },
        { n: 766, type: "add", code: "  const effort = readPreferences(app.getVersion()).chatgptSu" },
        { n: 767, type: "add", code: "  return SUBSCRIPTION_REASONING_EFFORTS.includes(effort) ? e" },
        { n: 768, type: "add", code: "}" },
        { n: 769, type: "ctx", code: "" },
        { n: 770, type: "add", code: "private supportsSubscriptionReasoning(modelId: string): bool" },
        { n: 771, type: "add", code: "  return modelId.startsWith('gpt-5') || modelId.startsWith('" },
        { n: 772, type: "add", code: "}" },
      ],
    },
    timestamp: new Date().toISOString(),
  };
}

async function fetchProbeOrBrowserFixture(): Promise<CodeModeProbeSummary> {
  try {
    return await fetchProbe();
  } catch (error) {
    if (!hasTauriRuntime()) return browserFixture();
    throw error;
  }
}

export async function codeModeSetWorkspaceRoot(path: string): Promise<WorkspaceRootState> {
  return invoke<WorkspaceRootState>(CODE_MODE_COMMANDS.setWorkspaceRoot, { path });
}

export async function codeModeGetWorkspaceRoot(): Promise<WorkspaceRootState> {
  if (hasTauriRuntime()) return invoke<WorkspaceRootState>(CODE_MODE_COMMANDS.getWorkspaceRoot);
  const summary = await fetchProbeOrBrowserFixture();
  return { root: summary.workspaceRoot, persisted: summary.workspaceRootPersisted, dialogAvailable: false };
}

export async function codeModeWorkspaceTree(): Promise<WorkspaceTree> {
  if (hasTauriRuntime()) return invoke<WorkspaceTree>(CODE_MODE_COMMANDS.workspaceTree);
  return (await fetchProbeOrBrowserFixture()).tree;
}

export async function codeModePendingDiffs(): Promise<PendingDiff[]> {
  if (hasTauriRuntime()) return invoke<PendingDiff[]>(CODE_MODE_COMMANDS.pendingDiffs);
  const pending = (await fetchProbeOrBrowserFixture()).pendingDiff;
  return pending ? [pending] : [];
}

export async function codeModeReadWorkspaceFile(path: string): Promise<WorkspaceFileContent> {
  if (hasTauriRuntime()) return invoke<WorkspaceFileContent>(CODE_MODE_COMMANDS.readWorkspaceFile, { path });
  const summary = await fetchProbeOrBrowserFixture();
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
