import { create } from "zustand";
import { invoke } from "../diagnostics/transitionInstrumentation";
import type { DiffScope } from "../lib/workspaceTreeModel";
import {
  codeModeAcceptAllDiffs,
  codeModeAcceptDiff,
  codeModeGetWorkspaceRoot,
  codeModePendingDiffs,
  codeModeReadWorkspaceFile,
  codeModeRegisterPendingDiff,
  codeModeRejectDiff,
  codeModeSetWorkspaceRoot,
  codeModeWorkspaceGitBranches,
  codeModeWorkspaceGitCheckoutBranch,
  codeModeWorkspaceGitCreateAndCheckoutBranch,
  codeModeWorkspaceGitDiff,
  codeModeWorkspaceGitStatus,
  codeModeWorkspaceTree,
  type PendingDiff,
  type WorkspaceGitBranches,
  type WorkspaceGitDiff,
  type WorkspaceGitStatus,
  type WorkspaceFileContent,
  type WorkspaceTree,
} from "../ipc/codeMode";
import type { ExecutionEvent } from "../ipc/executionStream";
import { gitDiffScopeForSelection } from "../lib/gitDiffModel";
import { performBranchAction } from "../lib/gitBranchModel";
import { useChatHistoryStore } from "./chatHistoryStore";

export interface ObservedFileRead {
  path: string;
  content: string;
  startLine: number | null;
  endLine: number | null;
  totalLines: number | null;
  toolName: string;
  toolCallId: string | null;
  complete: boolean;
  message: string | null;
  updatedAt: number;
}

interface CodeModeStore {
  workspaceRoot: string | null;
  dialogAvailable: boolean;
  tree: WorkspaceTree | null;
  pendingDiffs: PendingDiff[];
  activeFilePath: string | null;
  activeFileContent: string;
  activeFilePreview: WorkspaceFileContent | null;
  activeFileObservation: ObservedFileRead | null;
  observedReads: Record<string, ObservedFileRead>;
  diffScope: DiffScope;
  gitDiff: WorkspaceGitDiff | null;
  gitDiffLoading: boolean;
  gitDiffError: string | null;
  gitStatus: WorkspaceGitStatus | null;
  gitBranches: WorkspaceGitBranches | null;
  gitBranchError: string | null;
  gitBranchLoading: boolean;
  loading: boolean;
  lastError: string | null;
  setDiffScope: (scope: DiffScope) => void;
  loadGitDiff: (scope?: DiffScope) => Promise<void>;
  refreshGitStatus: () => Promise<void>;
  refreshGitBranches: () => Promise<void>;
  checkoutBranch: (branchName: string) => Promise<void>;
  createAndCheckoutBranch: (branchName: string) => Promise<void>;
  loadWorkspace: (preferredRoot?: string | null) => Promise<void>;
  pickWorkspaceRoot: () => Promise<string | null>;
  setWorkspaceRoot: (path: string, options?: { persistSession?: boolean }) => Promise<void>;
  refresh: () => Promise<void>;
  selectFile: (path: string) => Promise<void>;
  recordObservedRead: (event: ExecutionEvent) => void;
  registerPendingDiff: (path: string, newContent: string) => Promise<PendingDiff>;
  acceptDiff: (path: string) => Promise<void>;
  acceptAllDiffs: () => Promise<void>;
  rejectDiff: (path: string) => Promise<void>;
}

function errorText(error: unknown): string {
  if (error instanceof Error) return error.message;
  if (error && typeof error === "object") {
    // Backend command errors arrive as { code, message }; surface only the
    // human-readable message instead of raw JSON.
    const message = (error as { message?: unknown }).message;
    if (typeof message === "string" && message.trim()) return message;
    try {
      return JSON.stringify(error);
    } catch {
      return "Unknown workspace error";
    }
  }
  return String(error);
}

function firstFile(tree: WorkspaceTree | null, pending: PendingDiff[]): string | null {
  return pending[0]?.path ?? tree?.files.find((file) => file.pending)?.path ?? tree?.files[0]?.path ?? null;
}

function activeFileOrFirst(tree: WorkspaceTree, pending: PendingDiff[], current: string | null): string | null {
  if (current && (pending.some((diff) => diff.path === current) || tree.files.some((file) => file.path === current))) {
    return current;
  }
  return firstFile(tree, pending);
}

function hasTauriRuntime() {
  return Boolean((globalThis as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__);
}

function normalizeSlashes(path: string): string {
  return path.replace(/\\/g, "/").replace(/^\/+/, "");
}

function relativeObservedPath(workspaceRoot: string | null, rawPath: string): string | null {
  const normalizedPath = normalizeSlashes(rawPath.trim());
  if (!normalizedPath) return null;
  if (!workspaceRoot) return normalizedPath;
  const root = normalizeSlashes(workspaceRoot).replace(/\/+$/, "");
  const lowerPath = normalizedPath.toLowerCase();
  const lowerRoot = root.toLowerCase();
  if (lowerPath === lowerRoot) return null;
  if (lowerPath.startsWith(`${lowerRoot}/`)) return normalizedPath.slice(root.length + 1);
  return normalizedPath;
}

function numberOrNull(value: unknown): number | null {
  return typeof value === "number" && Number.isFinite(value) ? value : null;
}

function stringOrNull(value: unknown): string | null {
  return typeof value === "string" && value.trim() ? value : null;
}

function objectOrNull(value: unknown): Record<string, unknown> | null {
  return value && typeof value === "object" && !Array.isArray(value) ? value as Record<string, unknown> : null;
}

function recordFromExecutionEvent(
  event: ExecutionEvent,
  workspaceRoot: string | null,
): ObservedFileRead | null {
  if (event.type !== "toolExecuted" && event.type !== "tool_executed") return null;
  const toolName = stringOrNull(event.toolName) ?? "";
  if (!["read_file", "read_file_range", "read_around_match", "read_large_file_range"].includes(toolName)) return null;
  const output = event.output;
  if (!output || typeof output !== "object" || Array.isArray(output)) return null;
  const raw = output as Record<string, unknown>;
  const rawPath = stringOrNull(raw.path);
  if (!rawPath) return null;
  const path = relativeObservedPath(workspaceRoot, rawPath);
  if (!path) return null;
  const content = typeof raw.content === "string" ? raw.content : "";
  const startLine = numberOrNull(raw.startLine);
  const endLine = numberOrNull(raw.endLine);
  const totalLines = numberOrNull(raw.totalLines);
  const coverage = raw.coverage && typeof raw.coverage === "object" ? raw.coverage as Record<string, unknown> : null;
  const complete = coverage?.complete === false ? false : true;
  const message =
    stringOrNull(raw.message) ??
    stringOrNull(coverage?.reason) ??
    (complete ? null : "Only the lines observed by the agent are available.");
  return {
    path,
    content,
    startLine,
    endLine,
    totalLines,
    toolName,
    toolCallId: stringOrNull(event.toolCallId),
    complete,
    message,
    updatedAt: Date.now(),
  };
}

function gitStateFromCodeModeEvent(event: ExecutionEvent): Partial<CodeModeStore> | null {
  if (event.type !== "codeWritten") return null;
  const codeModeEvent = stringOrNull(event.codeModeEvent);
  const payload = objectOrNull(event.payload);
  if (!codeModeEvent || !payload) return null;
  if (codeModeEvent === "codeModeGitDiff") {
    const gitDiff = objectOrNull(payload.gitDiff);
    return gitDiff ? { gitDiff: gitDiff as unknown as WorkspaceGitDiff, gitDiffLoading: false, gitDiffError: null } : null;
  }
  if (codeModeEvent === "codeModeGitStatus") {
    const gitStatus = objectOrNull(payload.gitStatus);
    return gitStatus ? { gitStatus: gitStatus as unknown as WorkspaceGitStatus, gitBranchError: null } : null;
  }
  if (codeModeEvent === "codeModeGitBranches") {
    const gitBranches = objectOrNull(payload.gitBranches);
    return gitBranches ? { gitBranches: gitBranches as unknown as WorkspaceGitBranches, gitBranchLoading: false, gitBranchError: null } : null;
  }
  return null;
}

function previewFromObservation(read: ObservedFileRead): WorkspaceFileContent {
  return {
    path: read.path,
    content: read.content,
    readOnly: true,
    tooLarge: !read.complete && read.content.trim() === "",
    sizeBytes: 0,
    limitBytes: 0,
    message: read.message,
  };
}

export const useCodeModeStore = create<CodeModeStore>((set, get) => ({
  workspaceRoot: null,
  dialogAvailable: false,
  tree: null,
  pendingDiffs: [],
  activeFilePath: null,
  activeFileContent: "",
  activeFilePreview: null,
  activeFileObservation: null,
  observedReads: {},
  diffScope: null,
  gitDiff: null,
  gitDiffLoading: false,
  gitDiffError: null,
  gitStatus: null,
  gitBranches: null,
  gitBranchError: null,
  gitBranchLoading: false,
  loading: false,
  lastError: null,

  setDiffScope: (scope) => {
    set({ diffScope: scope });
    void get().loadGitDiff(scope);
  },

  loadGitDiff: async (scope = get().diffScope) => {
    if (!get().workspaceRoot) {
      set({ gitDiff: null, gitDiffLoading: false, gitDiffError: null });
      return;
    }
    set({ gitDiffLoading: true, gitDiffError: null });
    try {
      const gitDiff = await codeModeWorkspaceGitDiff(gitDiffScopeForSelection(scope));
      set({ gitDiff, gitDiffLoading: false, gitDiffError: null });
    } catch (error) {
      set({ gitDiff: null, gitDiffLoading: false, gitDiffError: errorText(error) });
    }
  },

  refreshGitStatus: async () => {
    if (!get().workspaceRoot) {
      set({ gitStatus: null, gitBranchError: null });
      return;
    }
    try {
      const gitStatus = await codeModeWorkspaceGitStatus();
      set({ gitStatus, gitBranchError: null });
    } catch (error) {
      set({ gitStatus: null, gitBranchError: errorText(error) });
    }
  },

  refreshGitBranches: async () => {
    if (!get().workspaceRoot) {
      set({ gitBranches: null, gitBranchLoading: false, gitBranchError: null });
      return;
    }
    set({ gitBranchLoading: true, gitBranchError: null });
    try {
      const gitBranches = await codeModeWorkspaceGitBranches();
      set({ gitBranches, gitBranchLoading: false, gitBranchError: null });
    } catch (error) {
      set({ gitBranches: null, gitBranchLoading: false, gitBranchError: errorText(error) });
    }
  },

  checkoutBranch: async (branchName) => {
    set({ gitBranchLoading: true, gitBranchError: null });
    const result = await performBranchAction(
      {
        checkoutBranch: codeModeWorkspaceGitCheckoutBranch,
        createAndCheckoutBranch: codeModeWorkspaceGitCreateAndCheckoutBranch,
      },
      "checkout",
      branchName,
    );
    if (!result.ok) {
      set({ gitBranchLoading: false, gitBranchError: result.error });
      throw new Error(result.error);
    }
    set({ gitStatus: result.status });
    try {
      await get().refresh();
      set({ gitBranchLoading: false, gitBranchError: null });
    } catch (error) {
      set({ gitBranchLoading: false, lastError: errorText(error) });
      throw error;
    }
  },

  createAndCheckoutBranch: async (branchName) => {
    set({ gitBranchLoading: true, gitBranchError: null });
    const result = await performBranchAction(
      {
        checkoutBranch: codeModeWorkspaceGitCheckoutBranch,
        createAndCheckoutBranch: codeModeWorkspaceGitCreateAndCheckoutBranch,
      },
      "create",
      branchName,
    );
    if (!result.ok) {
      set({ gitBranchLoading: false, gitBranchError: result.error });
      throw new Error(result.error);
    }
    set({ gitStatus: result.status });
    try {
      await get().refresh();
      set({ gitBranchLoading: false, gitBranchError: null });
    } catch (error) {
      set({ gitBranchLoading: false, lastError: errorText(error) });
      throw error;
    }
  },

  loadWorkspace: async (preferredRoot) => {
    set({ loading: true, lastError: null });
    try {
      if (preferredRoot && hasTauriRuntime()) {
        await get().setWorkspaceRoot(preferredRoot, { persistSession: false });
        set({ loading: false, lastError: null });
        return;
      }
      const rootState = await codeModeGetWorkspaceRoot();
      const workspaceRoot = rootState.root ?? null;
      set({
        workspaceRoot,
        dialogAvailable: rootState.dialogAvailable });
      if (!workspaceRoot) {
        // No root selected is a normal empty state, not an error: the panel
        // renders its own "select a project root" copy.
        set({
          tree: null,
          pendingDiffs: [],
          activeFilePath: null,
          activeFileContent: "",
          activeFilePreview: null,
          activeFileObservation: null,
          observedReads: {},
          diffScope: null,
          gitDiff: null,
          gitDiffLoading: false,
          gitDiffError: null,
          gitStatus: null,
          gitBranches: null,
          gitBranchError: null,
          gitBranchLoading: false,
          loading: false,
          lastError: null,
        });
        return;
      }
      await get().refresh();
      set({ loading: false, lastError: null });
    } catch (error) {
      set({ loading: false, lastError: errorText(error) });
    }
  },

  pickWorkspaceRoot: async () => {
    if (!hasTauriRuntime()) {
      set({ lastError: "Folder selection needs the desktop app." });
      return null;
    }
    const picked = await invoke<string | string[] | null>("plugin:dialog|open", {
      options: { directory: true, multiple: false, title: "Select project root" } });
    const path = Array.isArray(picked) ? picked[0] ?? null : picked;
    if (!path) return null;
    await get().setWorkspaceRoot(path);
    return get().workspaceRoot;
  },

  setWorkspaceRoot: async (path, options = {}) => {
    set({ loading: true, lastError: null });
    try {
      const rootState = await codeModeSetWorkspaceRoot(path);
      const workspaceRoot = rootState.root ?? null;
      set({
        workspaceRoot,
        dialogAvailable: rootState.dialogAvailable,
        diffScope: null,
        gitDiff: null,
        gitDiffError: null,
        gitStatus: null,
        gitBranches: null,
        gitBranchError: null,
        activeFilePath: null,
        activeFileContent: "",
        activeFilePreview: null,
        activeFileObservation: null,
        observedReads: {} });
      if (options.persistSession !== false) {
        await useChatHistoryStore.getState().setWorkspaceRootForSession(workspaceRoot, { persist: true });
      }
      await get().refresh();
      set({ loading: false, lastError: null });
    } catch (error) {
      set({ loading: false, lastError: errorText(error) });
      throw error;
    }
  },

  refresh: async () => {
    const tree = await codeModeWorkspaceTree();
    const pendingDiffs = await codeModePendingDiffs();
    const activeFilePath = activeFileOrFirst(tree, pendingDiffs, get().activeFilePath);
    const activeFileStillPresent = activeFilePath === get().activeFilePath;
    set({
      tree,
      pendingDiffs,
      activeFilePath: activeFileStillPresent ? activeFilePath : null,
      activeFileContent: activeFileStillPresent ? get().activeFileContent : "",
      activeFilePreview: activeFileStillPresent ? get().activeFilePreview : null,
      activeFileObservation: activeFileStillPresent ? get().activeFileObservation : null,
      lastError: null,
    });
    await Promise.all([
      get().refreshGitStatus(),
      get().refreshGitBranches(),
      get().loadGitDiff(),
    ]);
  },

  selectFile: async (path) => {
    const observed = get().observedReads[path];
    if (observed) {
      set({
        activeFilePath: observed.path,
        activeFileContent: observed.content,
        activeFilePreview: previewFromObservation(observed),
        activeFileObservation: observed,
        lastError: null,
      });
      return;
    }
    try {
      const file = await codeModeReadWorkspaceFile(path);
      set({ activeFilePath: file.path, activeFileContent: file.content, activeFilePreview: file, activeFileObservation: null, lastError: null });
    } catch (error) {
      const pending = get().pendingDiffs.find((diff) => diff.path === path);
      set({
        activeFilePath: path,
        activeFileContent: pending?.oldContent ?? "",
        activeFilePreview: null,
        activeFileObservation: null,
        lastError: pending ? null : errorText(error) });
    }
  },

  recordObservedRead: (event) => {
    const observed = recordFromExecutionEvent(event, get().workspaceRoot);
    const gitState = gitStateFromCodeModeEvent(event);
    if (!observed && !gitState) return;
    if (gitState) set(gitState);
    if (!observed) return;
    set((state) => {
      const observedReads = { ...state.observedReads, [observed.path]: observed };
      return {
        observedReads,
        activeFilePath: observed.path,
        activeFileContent: observed.content,
        activeFilePreview: previewFromObservation(observed),
        activeFileObservation: observed,
        lastError: null,
      };
    });
  },

  registerPendingDiff: async (path, newContent) => {
    const diff = await codeModeRegisterPendingDiff(path, newContent);
    await get().refresh();
    return diff;
  },

  acceptDiff: async (path) => {
    const result = await codeModeAcceptDiff(path);
    const pendingDiffs = await codeModePendingDiffs();
    set({ tree: result.tree, pendingDiffs, activeFilePath: path, lastError: null });
    await get().selectFile(path);
    await get().loadGitDiff();
  },

  acceptAllDiffs: async () => {
    const result = await codeModeAcceptAllDiffs();
    const pendingDiffs = await codeModePendingDiffs();
    const activeFilePath = firstFile(result.tree, pendingDiffs);
    set({ tree: result.tree, pendingDiffs, activeFilePath, activeFilePreview: null, activeFileObservation: null, lastError: null });
    if (activeFilePath) await get().selectFile(activeFilePath);
    await get().loadGitDiff();
  },

  rejectDiff: async (path) => {
    const tree = await codeModeRejectDiff(path);
    const pendingDiffs = await codeModePendingDiffs();
    const activeFilePath = firstFile(tree, pendingDiffs);
    set({ tree, pendingDiffs, activeFilePath, activeFilePreview: null, activeFileObservation: null, lastError: null });
    if (activeFilePath) await get().selectFile(activeFilePath);
    await get().loadGitDiff();
  },
}));
