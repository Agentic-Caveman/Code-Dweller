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
  codeModeWorkspaceTree,
  type PendingDiff,
  type WorkspaceTree,
} from "../ipc/codeMode";
import { useChatHistoryStore } from "./chatHistoryStore";

interface CodeModeStore {
  workspaceRoot: string | null;
  dialogAvailable: boolean;
  tree: WorkspaceTree | null;
  pendingDiffs: PendingDiff[];
  activeFilePath: string | null;
  activeFileContent: string;
  diffScope: DiffScope;
  loading: boolean;
  lastError: string | null;
  setDiffScope: (scope: DiffScope) => void;
  loadWorkspace: (preferredRoot?: string | null) => Promise<void>;
  pickWorkspaceRoot: () => Promise<string | null>;
  setWorkspaceRoot: (path: string, options?: { persistSession?: boolean }) => Promise<void>;
  refresh: () => Promise<void>;
  selectFile: (path: string) => Promise<void>;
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

function hasTauriRuntime() {
  return Boolean((globalThis as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__);
}

export const useCodeModeStore = create<CodeModeStore>((set, get) => ({
  workspaceRoot: null,
  dialogAvailable: false,
  tree: null,
  pendingDiffs: [],
  activeFilePath: null,
  activeFileContent: "",
  diffScope: null,
  loading: false,
  lastError: null,

  setDiffScope: (scope) => set({ diffScope: scope }),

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
        set({ tree: null, pendingDiffs: [], activeFilePath: null, activeFileContent: "", diffScope: null, loading: false, lastError: null });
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
        activeFilePath: null,
        activeFileContent: "" });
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
    const activeFilePath = get().activeFilePath ?? firstFile(tree, pendingDiffs);
    set({ tree, pendingDiffs, activeFilePath, lastError: null });
    if (activeFilePath) await get().selectFile(activeFilePath);
  },

  selectFile: async (path) => {
    try {
      const file = await codeModeReadWorkspaceFile(path);
      set({ activeFilePath: file.path, activeFileContent: file.content, lastError: null });
    } catch (error) {
      const pending = get().pendingDiffs.find((diff) => diff.path === path);
      set({
        activeFilePath: path,
        activeFileContent: pending?.oldContent ?? "",
        lastError: pending ? null : errorText(error) });
    }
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
  },

  acceptAllDiffs: async () => {
    const result = await codeModeAcceptAllDiffs();
    const pendingDiffs = await codeModePendingDiffs();
    const activeFilePath = firstFile(result.tree, pendingDiffs);
    set({ tree: result.tree, pendingDiffs, activeFilePath, lastError: null });
    if (activeFilePath) await get().selectFile(activeFilePath);
  },

  rejectDiff: async (path) => {
    const tree = await codeModeRejectDiff(path);
    const pendingDiffs = await codeModePendingDiffs();
    const activeFilePath = firstFile(tree, pendingDiffs);
    set({ tree, pendingDiffs, activeFilePath, lastError: null });
    if (activeFilePath) await get().selectFile(activeFilePath);
  },
}));
