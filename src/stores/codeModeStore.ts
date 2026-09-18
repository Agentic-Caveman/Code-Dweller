import { create, type StoreApi, type UseBoundStore } from "zustand";
import { invoke } from "../diagnostics/transitionInstrumentation";
import type { DiffScope } from "../lib/workspaceTreeModel";
import {
  codeModeAcceptAllDiffs,
  codeModeAcceptDiff,
  codeModeAppliedDiffs,
  codeModeGetEditPolicy,
  codeModeGetWorkspaceRoot,
  codeModePendingDiffs,
  codeModeReadWorkspaceFile,
  codeModeRegisterPendingDiff,
  codeModeRejectDiff,
  codeModeSetEditPolicy,
  codeModeSetWorkspaceRoot,
  codeModeClearWorkspaceRoot,
  codeModeUndoAllAppliedDiffs,
  codeModeUndoAppliedDiff,
  codeModeWorkspaceGitBranches,
  codeModeWorkspaceGitCheckoutBranch,
  codeModeWorkspaceGitCreateAndCheckoutBranch,
  codeModeWorkspaceGitDiff,
  codeModeWorkspaceGitStatus,
  codeModeWorkspaceTree,
  type AppliedDiff,
  type EditPolicy,
  type GitDiffScopeInput,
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
import { parseSourceReference } from "../lib/sourceReference";
import { findChatHistoryStore } from "./chatHistoryStore";
import { listen } from "@tauri-apps/api/event";

const TREE_CHANGED_EVENT = "codeModeTreeChanged";
const TREE_CHANGED_REFRESH_DEBOUNCE_MS = 200;
let treeChangedSubscribed = false;
const treeChangedRefreshTimers = new Map<string, ReturnType<typeof setTimeout>>();

function gitDiffMatchesRequest(gitDiff: WorkspaceGitDiff | null, request: GitDiffScopeInput): boolean {
  if (!gitDiff) return false;
  if (request.kind === "all") return gitDiff.scopeKind === "all";
  return gitDiff.scopeKind === request.kind && gitDiff.path === request.path;
}

// External writes (agent tools, editors outside the app) fire the backend
// filesystem watcher, which debounces ~300ms and emits one burst of
// `codeModeTreeChanged`. Coalesce that burst here too so a flurry of events
// only triggers a single tree/git-status/Live-Diff refresh.
function ensureTreeChangedSubscription() {
  if (treeChangedSubscribed) return;
  treeChangedSubscribed = true;
  void listen<{ sessionId?: string | null }>(TREE_CHANGED_EVENT, (event) => {
    const eventSessionId = event.payload?.sessionId ?? null;
    // An unstamped event cannot be attributed, and guessing an owner is the bug
    // this migration removes. A stamped event goes to that session or nowhere.
    if (!eventSessionId) return;
    const existing = treeChangedRefreshTimers.get(eventSessionId);
    if (existing) clearTimeout(existing);
    treeChangedRefreshTimers.set(eventSessionId, setTimeout(() => {
      treeChangedRefreshTimers.delete(eventSessionId);
      void findCodeModeStore(eventSessionId)?.getState().refresh().catch(() => undefined);
    }, TREE_CHANGED_REFRESH_DEBOUNCE_MS));
  }).catch(() => {
    treeChangedSubscribed = false;
  });
}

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
  /** The session this instance belongs to. Set by the owning surface. */
  sessionId: string | null;
  workspaceRoot: string | null;
  dialogAvailable: boolean;
  tree: WorkspaceTree | null;
  pendingDiffs: PendingDiff[];
  appliedDiffs: AppliedDiff[];
  editPolicy: EditPolicy;
  activeFilePath: string | null;
  activeFileContent: string;
  activeFilePreview: WorkspaceFileContent | null;
  activeFileObservation: ObservedFileRead | null;
  observedReads: Record<string, ObservedFileRead>;
  diffScope: DiffScope;
  /** Monotonic per instance: only this session's later request supersedes it. */
  gitDiffRequestSequence: number;
  gitDiff: WorkspaceGitDiff | null;
  gitDiffLoading: boolean;
  gitDiffError: string | null;
  gitStatus: WorkspaceGitStatus | null;
  gitBranches: WorkspaceGitBranches | null;
  gitBranchError: string | null;
  gitBranchLoading: boolean;
  loading: boolean;
  lastError: string | null;
  // Bumped to ask the Code Viewport to focus its Live Diff tab (review nav).
  liveDiffFocusNonce: number;
  requestLiveDiffFocus: () => void;
  // Bumped to ask the unified viewport to focus its Code tab (file select nav).
  codeTabFocusNonce: number;
  requestCodeTabFocus: () => void;
  // Optional source-citation line to reveal after the Code tab opens.
  codeFocusLine: number | null;
  requestCodeLineFocus: (line: number | null) => void;
  setDiffScope: (scope: DiffScope) => void;
  loadGitDiff: (scope?: DiffScope) => Promise<void>;
  loadGitDiffPage: (scope: GitDiffScopeInput, cursor?: string | null) => Promise<void>;
  refreshGitStatus: () => Promise<void>;
  refreshGitBranches: () => Promise<void>;
  checkoutBranch: (branchName: string) => Promise<void>;
  createAndCheckoutBranch: (branchName: string) => Promise<void>;
  loadWorkspace: (preferredRoot?: string | null) => Promise<void>;
  pickWorkspaceRoot: () => Promise<string | null>;
  setWorkspaceRoot: (path: string, options?: { persistSession?: boolean }) => Promise<void>;
  setEditPolicy: (policy: EditPolicy, options?: { persistSession?: boolean }) => Promise<void>;
  refresh: () => Promise<void>;
  /** Re-read this session's applied-diff ledger from the backend. */
  refreshAppliedDiffs: () => Promise<void>;
  selectFile: (path: string) => Promise<void>;
  recordObservedRead: (event: ExecutionEvent) => void;
  registerPendingDiff: (path: string, newContent: string) => Promise<PendingDiff>;
  acceptDiff: (path: string) => Promise<void>;
  acceptAllDiffs: () => Promise<void>;
  rejectDiff: (path: string) => Promise<void>;
  rejectAllDiffs: () => Promise<void>;
  undoAppliedDiff: (path: string) => Promise<void>;
  undoAllAppliedDiffs: () => Promise<void>;
  // Restore the workspace to before an assistant turn by undoing every applied
  // (ledger) diff correlated to that turn id, in reverse application order.
  // Composes the Phase 1 per-file undo — it is not a separate snapshot system.
  restoreTurn: (turnId: string) => Promise<void>;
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

export type CodeModeStoreHook = UseBoundStore<StoreApi<CodeModeStore>>;

const codeModeStoresBySession = new Map<string, CodeModeStoreHook>();

/**
 * The Code Mode state owned by this session, or null when no surface owns it.
 *
 * Total, for the same reason the chat lookup is: an event for a session that is
 * not open must be ignored, never applied to whichever surface is visible.
 */
export function findCodeModeStore(sessionId: string | null): CodeModeStoreHook | null {
  const normalized = sessionId?.trim();
  return normalized ? codeModeStoresBySession.get(normalized) ?? null : null;
}

/**
 * The Code Mode store for this session, created once and kept.
 *
 * Owned by the session, not by the surface showing it: two surfaces displaying
 * one session share this store, and a surface re-pointed from A to B renders
 * B's store while A's workspace, tree and diff ledger stay intact.
 */
export function codeModeStoreForSessionId(sessionId: string): CodeModeStoreHook {
  const normalized = sessionId.trim();
  const existing = codeModeStoresBySession.get(normalized);
  if (existing) return existing;
  const store = createCodeModeStore(normalized);
  codeModeStoresBySession.set(normalized, store);
  return store;
}

/**
 * Bind the temporary Code Mode runtime from a blank chat to the session that
 * that same chat just created. This is deliberately not used for navigation:
 * opening an existing session must resolve that session's own Code Mode store
 * instead of copying blank-surface state over it.
 */
export async function adoptBlankCodeModeStore(
  store: CodeModeStoreHook,
  sessionId: string,
): Promise<void> {
  const normalized = sessionId.trim();
  if (!normalized) throw new Error("cannot adopt a blank Code Mode store without a session id");

  const currentOwner = store.getState().sessionId;
  if (currentOwner && currentOwner !== normalized) {
    throw new Error(
      `Code Mode store for session ${currentOwner} cannot be adopted by ${normalized}`,
    );
  }
  const existing = codeModeStoresBySession.get(normalized);
  if (existing && existing !== store) {
    throw new Error(`session ${normalized} already has a different Code Mode store`);
  }
  const owner = findChatHistoryStore(normalized);
  if (!owner) {
    throw new Error(`cannot adopt Code Mode state for unregistered session ${normalized}`);
  }

  const draft = store.getState();
  const workspaceRoot = draft.workspaceRoot;
  const editPolicy = draft.editPolicy;
  store.setState({ sessionId: normalized });
  codeModeStoresBySession.set(normalized, store);

  if (workspaceRoot && owner.getState().workspaceRoot !== workspaceRoot) {
    await store.getState().setWorkspaceRoot(workspaceRoot);
  }
  if (owner.getState().editPolicy !== editPolicy) {
    await store.getState().setEditPolicy(editPolicy);
  }
}

/** Drop a deleted session's Code Mode state and registration. */
export function forgetCodeModeSession(sessionId: string): void {
  const normalized = sessionId.trim();
  if (normalized) codeModeStoresBySession.delete(normalized);
}

/** Session ids with live Code Mode stores. Used only by all-session teardown. */
export function registeredCodeModeSessionIds(): string[] {
  return [...codeModeStoresBySession.keys()];
}

/**
 * One Code Mode runtime per session surface.
 *
 * Every field here — workspace root, tree, pending and applied diffs, git state,
 * observed reads — describes one session's workspace and is read by components
 * rendered inside that session's surface. Nothing needs to ask about a session
 * other than its own, so this is an instance per surface rather than a
 * `bySession` map inside a store that would still have to work out who is
 * asking. That question is what `activeWorkspaceSessionId` used to answer by
 * reading the global chat store, and it no longer gets asked.
 */
export function createCodeModeStore(initialSessionId: string | null = null): CodeModeStoreHook {
  let store!: CodeModeStoreHook;
  store = create<CodeModeStore>((set, get) => ({
  sessionId: initialSessionId,
  gitDiffRequestSequence: 0,
  workspaceRoot: null,
  dialogAvailable: false,
  tree: null,
  pendingDiffs: [],
  appliedDiffs: [],
  editPolicy: "ledger",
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
  liveDiffFocusNonce: 0,
  codeTabFocusNonce: 0,
  codeFocusLine: null,

  requestLiveDiffFocus: () => set((state) => ({ liveDiffFocusNonce: state.liveDiffFocusNonce + 1 })),
  requestCodeTabFocus: () => set((state) => ({ codeTabFocusNonce: state.codeTabFocusNonce + 1 })),
  requestCodeLineFocus: (line) => set({
    codeFocusLine: typeof line === "number" && Number.isFinite(line) && line > 0 ? Math.floor(line) : null,
  }),

  setDiffScope: (scope) => {
    set({ diffScope: scope });
    void get().loadGitDiff(scope);
  },

  loadGitDiff: async (scope = get().diffScope) => {
    await get().loadGitDiffPage(gitDiffScopeForSelection(scope));
  },

  loadGitDiffPage: async (request, cursor = null) => {
    const sessionId = get().sessionId;
    if (!get().workspaceRoot) {
      set((state) => ({
        gitDiffRequestSequence: state.gitDiffRequestSequence + 1,
        gitDiff: null,
        gitDiffLoading: false,
        gitDiffError: null,
      }));
      return;
    }
    const requestSequence = get().gitDiffRequestSequence + 1;
    set({ gitDiffRequestSequence: requestSequence });
    const workspaceRoot = get().workspaceRoot;
    const previous = gitDiffMatchesRequest(get().gitDiff, request) ? get().gitDiff : null;
    set({ gitDiff: previous, gitDiffLoading: true, gitDiffError: null });
    try {
      const gitDiff = await codeModeWorkspaceGitDiff(request, { cursor }, sessionId);
      if (requestSequence !== get().gitDiffRequestSequence || get().workspaceRoot !== workspaceRoot || get().sessionId !== sessionId) return;
      set({ gitDiff, gitDiffLoading: false, gitDiffError: null });
    } catch (error) {
      if (requestSequence !== get().gitDiffRequestSequence || get().workspaceRoot !== workspaceRoot || get().sessionId !== sessionId) return;
      set({ gitDiff: previous, gitDiffLoading: false, gitDiffError: errorText(error) });
    }
  },

  refreshGitStatus: async () => {
    const sessionId = get().sessionId;
    if (!get().workspaceRoot) {
      set({ gitStatus: null, gitBranchError: null });
      return;
    }
    try {
      const gitStatus = await codeModeWorkspaceGitStatus(sessionId);
      if (get().sessionId !== sessionId) {
        return;
      }
      set({ gitStatus, gitBranchError: null });
    } catch (error) {
      set({ gitStatus: null, gitBranchError: errorText(error) });
    }
  },

  refreshGitBranches: async () => {
    const sessionId = get().sessionId;
    if (!get().workspaceRoot) {
      set({ gitBranches: null, gitBranchLoading: false, gitBranchError: null });
      return;
    }
    set({ gitBranchLoading: true, gitBranchError: null });
    try {
      const gitBranches = await codeModeWorkspaceGitBranches(sessionId);
      if (get().sessionId !== sessionId) return;
      set({ gitBranches, gitBranchLoading: false, gitBranchError: null });
    } catch (error) {
      set({ gitBranches: null, gitBranchLoading: false, gitBranchError: errorText(error) });
    }
  },

  checkoutBranch: async (branchName) => {
    const sessionId = get().sessionId;
    set({ gitBranchLoading: true, gitBranchError: null });
    const result = await performBranchAction(
      {
        checkoutBranch: (branch) => codeModeWorkspaceGitCheckoutBranch(branch, sessionId),
        createAndCheckoutBranch: (branch) => codeModeWorkspaceGitCreateAndCheckoutBranch(branch, sessionId),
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
    const sessionId = get().sessionId;
    set({ gitBranchLoading: true, gitBranchError: null });
    const result = await performBranchAction(
      {
        checkoutBranch: (branch) => codeModeWorkspaceGitCheckoutBranch(branch, sessionId),
        createAndCheckoutBranch: (branch) => codeModeWorkspaceGitCreateAndCheckoutBranch(branch, sessionId),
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
    const sessionId = get().sessionId;
    const sessionEditPolicy = findChatHistoryStore(sessionId)?.getState().editPolicy ?? "ledger";
    set({ loading: true, lastError: null });
    try {
      if (preferredRoot === null) {
        // Clear the backend copy too, or the picker reads empty while tools,
        // planning and the coordinator all still answer with the old folder.
        if (hasTauriRuntime()) {
          await codeModeClearWorkspaceRoot(sessionId).catch(() => undefined);
        }
        if (get().sessionId !== sessionId) {
          set({ loading: false });
          return;
        }
        set({
          workspaceRoot: null,
          tree: null,
          pendingDiffs: [],
          appliedDiffs: [],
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
      if (preferredRoot && hasTauriRuntime()) {
        await get().setWorkspaceRoot(preferredRoot, { persistSession: false });
        await get().setEditPolicy(sessionEditPolicy, { persistSession: false });
        set({ loading: false, lastError: null });
        return;
      }
      const rootState = await codeModeGetWorkspaceRoot(sessionId);
      if (get().sessionId !== sessionId) {
        set({ loading: false });
        return;
      }
      const editPolicy = await codeModeSetEditPolicy(sessionEditPolicy, sessionId).catch(() =>
        codeModeGetEditPolicy(sessionId).catch(() => sessionEditPolicy),
      );
      const workspaceRoot = rootState.root ?? null;
      set({
        workspaceRoot,
        editPolicy,
        dialogAvailable: rootState.dialogAvailable });
      // The session record is the owner of a selected project. Never copy a
      // process-global backend root back into a rootless session here.
      if (!workspaceRoot) {
        // No root selected is a normal empty state, not an error: the panel
        // renders its own "select a project root" copy.
        set({
          tree: null,
          pendingDiffs: [],
          appliedDiffs: [],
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
      ensureTreeChangedSubscription();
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
    const sessionId = get().sessionId;
    set({ loading: true, lastError: null });
    try {
      const rootState = await codeModeSetWorkspaceRoot(path, sessionId);
      if (get().sessionId !== sessionId) {
        set({ loading: false });
        return;
      }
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
        observedReads: {},
        appliedDiffs: [] });
      const owner = findChatHistoryStore(sessionId);
      if (options.persistSession !== false && get().sessionId === sessionId && owner) {
        await owner.getState().setWorkspaceRootForSession(workspaceRoot, { persist: true });
      }
      ensureTreeChangedSubscription();
      await get().refresh();
      set({ loading: false, lastError: null });
    } catch (error) {
      set({ loading: false, lastError: errorText(error) });
      throw error;
    }
  },

  setEditPolicy: async (policy, options = {}) => {
    const sessionId = get().sessionId;
    const editPolicy = await codeModeSetEditPolicy(policy, sessionId);
    if (get().sessionId !== sessionId) return;
    set({ editPolicy });
    const owner = findChatHistoryStore(sessionId);
    if (options.persistSession !== false && get().sessionId === sessionId && owner) {
      await owner.getState().setEditPolicyForSession(editPolicy, { persist: true });
    }
  },

  refreshAppliedDiffs: async () => {
    const sessionId = get().sessionId;
    // The applied-diff ledger is session-scoped on the backend and does not
    // depend on a chosen project root: an unset picker still resolves the
    // source root. Only the session identity gates the fetch here.
    if (!sessionId) return;
    try {
      const appliedDiffs = await codeModeAppliedDiffs(sessionId);
      // A late response must not overwrite a surface that has moved on.
      if (get().sessionId !== sessionId) return;
      set({ appliedDiffs });
    } catch {
      // Leave the last known ledger in place; the watcher reconciles later.
    }
  },

  refresh: async () => {
    const sessionId = get().sessionId;
    const tree = await codeModeWorkspaceTree(sessionId);
    const pendingDiffs = await codeModePendingDiffs(sessionId);
    const appliedDiffs = await codeModeAppliedDiffs(sessionId).catch(() => []);
    if (get().sessionId !== sessionId) return;
    const activeFilePath = activeFileOrFirst(tree, pendingDiffs, get().activeFilePath);
    const activeFileStillPresent = activeFilePath === get().activeFilePath;
    set({
      tree,
      pendingDiffs,
      appliedDiffs,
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
    const cleanPath = parseSourceReference(path)?.path ?? path;
    const observed = get().observedReads[cleanPath];
    if (observed) {
      set({
        activeFilePath: observed.path,
        activeFileContent: observed.content,
        activeFilePreview: previewFromObservation(observed),
        activeFileObservation: observed,
        codeFocusLine: null,
        lastError: null,
      });
      return;
    }
    try {
      const file = await codeModeReadWorkspaceFile(cleanPath, get().sessionId);
      set({ activeFilePath: file.path, activeFileContent: file.content, activeFilePreview: file, activeFileObservation: null, codeFocusLine: null, lastError: null });
    } catch (error) {
      const pending = get().pendingDiffs.find((diff) => diff.path === cleanPath);
      set({
        activeFilePath: cleanPath,
        activeFileContent: pending?.oldContent ?? "",
        activeFilePreview: null,
        activeFileObservation: null,
        codeFocusLine: null,
        lastError: pending ? null : errorText(error) });
    }
  },

  recordObservedRead: (event) => {
    const sessionId = get().sessionId;
    if (event.sessionId && event.sessionId !== sessionId) return;
    const observed = recordFromExecutionEvent(event, get().workspaceRoot);
    const gitState = gitStateFromCodeModeEvent(event);
    if (!observed && !gitState) return;
    if (gitState) set(gitState);
    if (!observed) return;
    set((state) => {
      const previous = state.observedReads[observed.path];
      if (
        previous &&
        previous.content === observed.content &&
        previous.startLine === observed.startLine &&
        previous.endLine === observed.endLine &&
        previous.toolCallId === observed.toolCallId
      ) {
        return {};
      }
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
    const sessionId = get().sessionId;
    const diff = await codeModeRegisterPendingDiff(path, newContent, sessionId);
    await get().refresh();
    return diff;
  },

  acceptDiff: async (path) => {
    const sessionId = get().sessionId;
    const result = await codeModeAcceptDiff(path, sessionId);
    const pendingDiffs = await codeModePendingDiffs(sessionId);
    const appliedDiffs = await codeModeAppliedDiffs(sessionId).catch(() => []);
    set({ tree: result.tree, pendingDiffs, appliedDiffs, activeFilePath: path, lastError: null });
    await get().selectFile(path);
    await get().loadGitDiff();
  },

  acceptAllDiffs: async () => {
    const sessionId = get().sessionId;
    const result = await codeModeAcceptAllDiffs(sessionId);
    const pendingDiffs = await codeModePendingDiffs(sessionId);
    const appliedDiffs = await codeModeAppliedDiffs(sessionId).catch(() => []);
    const activeFilePath = firstFile(result.tree, pendingDiffs);
    set({ tree: result.tree, pendingDiffs, appliedDiffs, activeFilePath, activeFilePreview: null, activeFileObservation: null, lastError: null });
    if (activeFilePath) await get().selectFile(activeFilePath);
    await get().loadGitDiff();
  },

  rejectDiff: async (path) => {
    const sessionId = get().sessionId;
    const tree = await codeModeRejectDiff(path, sessionId);
    const pendingDiffs = await codeModePendingDiffs(sessionId);
    const appliedDiffs = await codeModeAppliedDiffs(sessionId).catch(() => []);
    const activeFilePath = firstFile(tree, pendingDiffs);
    set({ tree, pendingDiffs, appliedDiffs, activeFilePath, activeFilePreview: null, activeFileObservation: null, lastError: null });
    if (activeFilePath) await get().selectFile(activeFilePath);
    await get().loadGitDiff();
  },

  rejectAllDiffs: async () => {
    // Compose the per-file reject over every currently pending diff. Snapshot
    // the paths first so mutating the pending set as we go can't skip entries.
    const paths = get().pendingDiffs.map((diff) => diff.path);
    for (const path of paths) {
      await get().rejectDiff(path);
    }
  },

  undoAppliedDiff: async (path) => {
    const sessionId = get().sessionId;
    const tree = await codeModeUndoAppliedDiff(path, sessionId);
    const appliedDiffs = await codeModeAppliedDiffs(sessionId).catch(() => []);
    const pendingDiffs = await codeModePendingDiffs(sessionId);
    set({ tree, pendingDiffs, appliedDiffs, activeFilePath: path, activeFilePreview: null, activeFileObservation: null, lastError: null });
    await get().selectFile(path);
    await get().loadGitDiff();
  },

  undoAllAppliedDiffs: async () => {
    const sessionId = get().sessionId;
    const tree = await codeModeUndoAllAppliedDiffs(sessionId);
    const appliedDiffs = await codeModeAppliedDiffs(sessionId).catch(() => []);
    const pendingDiffs = await codeModePendingDiffs(sessionId);
    const activeFilePath = firstFile(tree, pendingDiffs);
    set({ tree, pendingDiffs, appliedDiffs, activeFilePath, activeFilePreview: null, activeFileObservation: null, lastError: null });
    if (activeFilePath) await get().selectFile(activeFilePath);
    await get().loadGitDiff();
  },

  restoreTurn: async (turnId) => {
    // Undo one applied diff per correlated entry, most-recent first. Each undo
    // targets the last-applied entry for that path (backend rposition), so
    // iterating the turn's entries in reverse composes a correct rollback even
    // when the same file was edited more than once in the turn.
    const turnPaths = get()
      .appliedDiffs.filter((diff) => diff.turnId === turnId)
      .map((diff) => diff.path);
    for (const path of turnPaths.reverse()) {
      await get().undoAppliedDiff(path);
    }
  },
  }));
  if (initialSessionId) codeModeStoresBySession.set(initialSessionId, store);
  return store;
}
