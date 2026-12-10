import { create, type StoreApi, type UseBoundStore } from "zustand";
import { invoke } from "../diagnostics/transitionInstrumentation";
import type { DiffScope } from "../lib/workspaceTreeModel";
import {
  codeModeAcceptAllDiffs,
  codeModeAcceptDiff,
  codeModeAcknowledgeAppliedDiff,
  codeModeAppliedDiffs,
  codeModeGetEditPolicy,
  codeModeGetWorkspaceRoot,
  codeModePendingDiffs,
  codeModeReadWorkspaceFile,
  codeModeReadOutputArtifact,
  codeModeRegisterPendingDiff,
  codeModeRejectDiff,
  codeModeSetEditPolicy,
  codeModeSetWorkspaceRoot,
  codeModeClearWorkspaceRoot,
  codeModeSelectJustChatting,
  codeModeUndoAllAppliedDiffs,
  codeModeUndoAppliedDiff,
  codeModeWorkspaceGitBranches,
  codeModeWorkspaceGitCheckoutBranch,
  codeModeWorkspaceGitCreateAndCheckoutBranch,
  codeModeWorkspaceGitDiff,
  codeModeWorkspaceGitRecentCommits,
  codeModeWorkspaceGitStatus,
  codeModeWorkspaceTree,
  type AppliedDiff,
  type EditPolicy,
  type GitDiffScopeInput,
  type GitRecentCommit,
  type PendingDiff,
  type WorkspaceGitBranches,
  type WorkspaceGitDiff,
  type WorkspaceGitDiffFile,
  type WorkspaceGitStatus,
  type WorkspaceFileContent,
  type WorkspaceTree,
} from "../ipc/codeMode";
import type { ExecutionEvent } from "../ipc/executionStream";
import { gitDiffScopeForSelection, parseGitDiffFiles } from "../lib/gitDiffModel";
import { isSessionDiffView, type DiffView } from "../lib/diffView";
import type { DiffReviewTarget } from "../lib/diffReview";
import { performBranchAction } from "../lib/gitBranchModel";
import { createRefreshQueue } from "../lib/refreshQueue";
import { parseSourceReference } from "../lib/sourceReference";
import { sameWorkspacePath } from "../lib/workspacePathIdentity";
import { findChatHistoryStore, type ChatHistoryStoreHook } from "./chatHistoryStore";
import { planProjectionForSession, usePlanArtifactStore } from "./planArtifactStore";
import { absoluteArtifactPath, isDocumentDeliverable, pathIdentity } from "../lib/deliverableArtifacts";
import { listen } from "@tauri-apps/api/event";

const TREE_CHANGED_EVENT = "codeModeTreeChanged";
const TREE_CHANGED_REFRESH_DEBOUNCE_MS = 200;
let treeChangedSubscribed = false;
const treeChangedRefreshTimers = new Map<string, ReturnType<typeof setTimeout>>();

/**
 * One file's body as it is pulled in page by page.
 *
 * `pages` keeps each backend page as it arrived rather than concatenating the
 * text: every page is its own self-contained patch fragment (it repeats the
 * file preamble and opens its own hunk), so gluing the strings together would
 * produce repeated file headers. Readers join them at the hunk level.
 */
/**
 * A review note the user attached to one line of a diff.
 *
 * Local to the session and deliberately not sent anywhere on its own: the
 * point is to collect remarks while reading and then hand the whole set to the
 * agent as one request, rather than fire a message per line.
 */
export interface DiffLineComment {
  id: string;
  path: string;
  side: "old" | "new";
  line: number;
  body: string;
  createdAt: number;
}

export interface GitFileBodyState {
  pages: string[];
  loading: boolean;
  error: string | null;
  nextCursor: string | null;
  complete: boolean;
  sourceIdentity: string | null;
  stale: boolean;
}

function gitFileSourceIdentity(file: WorkspaceGitDiffFile | undefined, headOid: string | undefined): string | null {
  if (!file || !headOid || (!file.identity && file.status !== "deleted")) return null;
  // Transport coverage and cursors can change without changing the source.
  // ponytail: HEAD changes revalidate all bodies; use per-file base blob IDs if commit-time reloads become costly.
  return JSON.stringify([
    headOid, file.identity?.sha256 ?? null, file.identity?.byteLength ?? null,
    file.status, file.path, file.oldPath ?? null, file.newPath ?? null,
    file.addedLines, file.removedLines,
  ]);
}

function gitDiffMatchesRequest(gitDiff: WorkspaceGitDiff | null, request: GitDiffScopeInput, view: DiffView, commitOid: string | null): boolean {
  if (!gitDiff) return false;
  if ((gitDiff.view ?? "uncommitted") !== view) return false;
  if (view === "committed" && (gitDiff.commitOid ?? null) !== commitOid) return false;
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
  /** 0-based original-file line offset for a bounded, authorized citation read. */
  activeCitationLineOffset: number;
  activeCitationPath: string | null;
  observedReads: Record<string, ObservedFileRead>;
  diffScope: DiffScope;
  diffView: DiffView;
  reviewTarget: DiffReviewTarget | null;
  reviewChanges: (target: DiffReviewTarget) => void;
  setDiffView: (view: DiffView) => void;
  gitCommitOid: string | null;
  gitCommits: GitRecentCommit[];
  gitCommitError: string | null;
  setGitCommitOid: (oid: string) => void;
  loadGitCommits: () => Promise<void>;
  /** Monotonic per instance: only this session's later request supersedes it. */
  gitDiffRequestSequence: number;
  gitDiff: WorkspaceGitDiff | null;
  gitDiffLoading: boolean;
  gitDiffError: string | null;
  /**
   * Bodies fetched for individual files, keyed by path.
   *
   * Separate from `gitDiff` on purpose. Loading one large file's body used to
   * issue a file-scoped request and overwrite the whole response, which threw
   * the reader out of the all/folder view they were reading and left them
   * needing a "show all" to get back. Review scope and body-loading state are
   * different things: the scope response owns the file index, and this owns
   * whichever bodies have been pulled in underneath it.
   */
  gitFileBodies: Record<string, GitFileBodyState>;
  /** Review notes the user attached to diff lines, oldest first. */
  diffComments: DiffLineComment[];
  gitStatus: WorkspaceGitStatus | null;
  /** Why the last status read failed. A null status with no error is
   *  "not read yet", never "clean". */
  gitStatusError: string | null;
  gitBranches: WorkspaceGitBranches | null;
  gitBranchError: string | null;
  gitBranchLoading: boolean;
  loading: boolean;
  lastError: string | null;
  // Bumped to ask the workspace to focus Live Diff (review nav).
  liveDiffFocusNonce: number;
  requestLiveDiffFocus: () => void;
  // Bumped to ask the workspace to focus Code (file select nav).
  codeTabFocusNonce: number;
  requestCodeTabFocus: () => void;
  // Optional source-citation line to reveal after the Code tab opens.
  codeFocusLine: number | null;
  requestCodeLineFocus: (line: number | null) => void;
  setDiffScope: (scope: DiffScope) => void;
  loadGitDiff: (scope?: DiffScope) => Promise<void>;
  loadGitDiffPage: (scope: GitDiffScopeInput, cursor?: string | null) => Promise<void>;
  /** Pulls one file's body in underneath the current scope, in place. */
  loadGitFileBody: (path: string, cursor?: string | null) => Promise<void>;
  addDiffComment: (comment: Omit<DiffLineComment, "id" | "createdAt">) => void;
  removeDiffComment: (id: string) => void;
  clearDiffComments: () => void;
  refreshGitStatus: (rerun?: boolean) => Promise<void>;
  refreshGitBranches: (rerun?: boolean) => Promise<void>;
  checkoutBranch: (branchName: string) => Promise<void>;
  createAndCheckoutBranch: (branchName: string) => Promise<void>;
  loadWorkspace: (preferredRoot?: string | null) => Promise<void>;
  pickWorkspaceRoot: () => Promise<string | null>;
  setWorkspaceRoot: (path: string, options?: { persistSession?: boolean }) => Promise<void>;
  selectJustChatting: () => Promise<void>;
  setEditPolicy: (policy: EditPolicy, options?: { persistSession?: boolean }) => Promise<void>;
  refresh: () => Promise<void>;
  /** Re-read this session's applied-diff ledger from the backend. */
  refreshAppliedDiffs: () => Promise<void>;
  selectFile: (path: string) => Promise<void>;
  selectCitationPreview: (preview: WorkspaceFileContent, lineOffset: number) => void;
  showCitationError: (path: string, message: string) => void;
  recordObservedRead: (event: ExecutionEvent) => void;
  registerPendingDiff: (path: string, newContent: string) => Promise<PendingDiff>;
  acceptDiff: (path: string) => Promise<void>;
  acceptAllDiffs: () => Promise<void>;
  rejectDiff: (path: string) => Promise<void>;
  rejectAllDiffs: () => Promise<void>;
  acknowledgeAppliedDiff: (path: string) => Promise<void>;
  undoAppliedDiff: (path: string) => Promise<void>;
  undoAllAppliedDiffs: () => Promise<void>;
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
  // The Project Root browser is lazy now, so unchanged files are intentionally
  // absent from the compact Code Mode status snapshot. Keep the user's current
  // file selected across refreshes instead of treating "not in status files"
  // as "not in the workspace".
  if (current) return current;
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
    return gitStatus ? { gitStatus: gitStatus as unknown as WorkspaceGitStatus, gitStatusError: null, gitBranchError: null } : null;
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

  if (workspaceRoot && owner.getState().workspaceSelection === "just_chatting") {
    await store.getState().loadWorkspace(null);
  } else if (workspaceRoot && owner.getState().workspaceRoot !== workspaceRoot) {
    await store.getState().setWorkspaceRoot(workspaceRoot);
  }
  if (owner.getState().editPolicy !== editPolicy) {
    await store.getState().setEditPolicy(editPolicy);
  }
}

/** Resolve the durable owner before any explicit workspace selection. */
export async function ensureWorkspaceSelectionOwner(
  chat: ChatHistoryStoreHook,
  surface: CodeModeStoreHook,
): Promise<{ sessionId: string; store: CodeModeStoreHook }> {
  const current = chat.getState().sessionId;
  const codeOwner = surface.getState().sessionId;
  if (codeOwner && codeOwner !== current) {
    throw new Error("The active session changed before workspace selection.");
  }
  const sessionId = current ?? await chat.getState().ensureSession();
  if (chat.getState().sessionId !== sessionId || findChatHistoryStore(sessionId) !== chat) {
    throw new Error("The active session changed before workspace selection.");
  }
  // A session can be minted by another composer action before React's
  // adoption effect runs. Bind independently of whether chat already has an ID.
  const registered = findCodeModeStore(sessionId);
  const store = registered ?? surface;
  if (store.getState().sessionId !== sessionId || !registered) {
    await adoptBlankCodeModeStore(store, sessionId);
  }
  return { sessionId, store };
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
  const queueRefresh = createRefreshQueue();
  const bodyRequests = new Map<string, { sourceIdentity: string | null }>();
  const applyGitDiff = (gitDiff: WorkspaceGitDiff) => {
    const state = store.getState();
    const sameScope = state.gitDiff?.scopeKind === gitDiff.scopeKind &&
      (gitDiff.scopeKind === "all" || (state.gitDiff.path ?? null) === (gitDiff.path ?? null));
    if (!sameScope) bodyRequests.clear();
    const cachedBodies = sameScope ? state.gitFileBodies : {};
    const gitFileBodies: Record<string, GitFileBodyState> = {};
    const inlineFiles = new Map(parseGitDiffFiles(gitDiff.diff ?? "").map((file) => [file.path, file]));
    for (const file of gitDiff.fileIndex ?? []) {
      const cached = cachedBodies[file.path];
      const sourceIdentity = gitFileSourceIdentity(file, gitDiff.headOid);
      if (cached && sourceIdentity !== null && cached.sourceIdentity === sourceIdentity && !cached.stale) {
        gitFileBodies[file.path] = cached;
        continue;
      }
      const inline = inlineFiles.get(file.path);
      if (inline && file.contentAvailable) {
        bodyRequests.delete(file.path);
        gitFileBodies[file.path] = {
          pages: [[...inline.metadata, ...inline.hunks].map((line) => line.text).join("\n")],
          sourceIdentity, stale: false, loading: false, error: null,
          nextCursor: gitDiff.scopeKind === "file" ? gitDiff.nextCursor ?? null : null,
          complete: file.contentComplete,
        };
      } else if (cached) {
        const inFlight = bodyRequests.get(file.path);
        if (inFlight && sourceIdentity !== null && inFlight.sourceIdentity === sourceIdentity) {
          gitFileBodies[file.path] = cached;
        } else {
          bodyRequests.delete(file.path);
          gitFileBodies[file.path] = { ...cached, stale: true, loading: false, error: null, nextCursor: null, complete: false };
        }
      }
    }
    for (const path of bodyRequests.keys()) {
      if (!gitFileBodies[path]) bodyRequests.delete(path);
    }
    store.setState({ gitDiff, gitDiffLoading: false, gitDiffError: null, gitFileBodies });
    for (const [path, body] of Object.entries(gitFileBodies)) {
      if (body.stale && !body.loading) void store.getState().loadGitFileBody(path);
    }
  };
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
  activeCitationLineOffset: 0,
  activeCitationPath: null,
  observedReads: {},
  diffScope: null,
  diffView: "uncommitted",
  reviewTarget: null,
  gitCommitOid: null,
  gitCommits: [],
  gitCommitError: null,
  gitDiff: null,
  gitFileBodies: {},
  diffComments: [],
  gitDiffLoading: false,
  gitDiffError: null,
  gitStatus: null, gitStatusError: null,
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
  reviewChanges: (target) => {
    bodyRequests.clear();
    set((state) => ({
      reviewTarget: target, diffView: "review", diffScope: null,
      gitDiffRequestSequence: state.gitDiffRequestSequence + 1,
      gitDiff: null, gitFileBodies: {}, gitDiffError: null, gitDiffLoading: false,
    }));
  },
  setDiffView: (view) => {
    if (view === "review" && !get().reviewTarget) return;
    if (get().diffView === view) return;
    bodyRequests.clear();
    set((state) => ({
      diffView: view,
      ...(view === "review" ? {} : { reviewTarget: null }),
      gitDiffRequestSequence: state.gitDiffRequestSequence + 1,
      gitDiff: null,
      gitFileBodies: {},
      gitDiffError: null,
      gitDiffLoading: false,
    }));
    if (!isSessionDiffView(view)) void get().loadGitDiff();
    if (view === "committed") void get().loadGitCommits();
  },
  setGitCommitOid: (oid) => {
    if (oid && !get().gitCommits.some((item) => item.oid === oid)) return;
    const resolved = oid || null;
    if (get().gitCommitOid === resolved) return;
    bodyRequests.clear();
    set((state) => ({ gitCommitOid: resolved, gitDiff: null, gitFileBodies: {}, gitDiffRequestSequence: state.gitDiffRequestSequence + 1 }));
    if (get().diffView === "committed") void get().loadGitDiff();
  },
  loadGitCommits: async () => {
    const sessionId = get().sessionId;
    if (!sessionId || !get().workspaceRoot || get().tree?.branch === "") return;
    try {
      const gitCommits = await codeModeWorkspaceGitRecentCommits(sessionId);
      if (get().sessionId !== sessionId) return;
      set({ gitCommits, gitCommitError: null });
    } catch (error) {
      if (get().sessionId === sessionId) set({ gitCommitError: errorText(error) });
    }
  },

  loadGitDiff: async (scope = get().diffScope) => {
    await get().loadGitDiffPage(gitDiffScopeForSelection(scope));
  },

  loadGitDiffPage: async (request, cursor = null) => {
    const sessionId = get().sessionId;
    const view = get().diffView;
    if (isSessionDiffView(view)) return;
    const commitOid = view === "committed" ? get().gitCommitOid : null;
    // A project need not be a Git repository. Its files and edit ledger still
    // work; no passive Git-diff request (or error) is appropriate until init/clone.
    if (!get().workspaceRoot || get().tree?.branch === "") {
      bodyRequests.clear();
      set((state) => ({
        gitDiffRequestSequence: state.gitDiffRequestSequence + 1,
        gitDiff: null,
        gitFileBodies: {},
        // No root means no diff for these notes to be anchored to.
        diffComments: [],
        gitDiffLoading: false,
        gitDiffError: null,
      }));
      return;
    }
    const requestSequence = get().gitDiffRequestSequence + 1;
    set({ gitDiffRequestSequence: requestSequence });
    const workspaceRoot = get().workspaceRoot;
    const previous = gitDiffMatchesRequest(get().gitDiff, request, view, commitOid) ? get().gitDiff : null;
    if (!previous) bodyRequests.clear();
    set({ gitDiff: previous, gitDiffLoading: true, gitDiffError: null, ...(!previous ? { gitFileBodies: {} } : {}) });
    try {
      const gitDiff = await codeModeWorkspaceGitDiff(request, { cursor, view, commitOid }, sessionId);
      if (requestSequence !== get().gitDiffRequestSequence || get().workspaceRoot !== workspaceRoot || get().sessionId !== sessionId || get().diffView !== view || (view === "committed" && get().gitCommitOid !== commitOid)) return;
      if ((gitDiff.view ?? "uncommitted") !== view || (view === "committed" && (gitDiff.commitOid ?? null) !== commitOid)) {
        throw new Error("Git diff response did not match the selected view. Reload the workspace.");
      }
      applyGitDiff(gitDiff);
    } catch (error) {
      if (requestSequence !== get().gitDiffRequestSequence || get().workspaceRoot !== workspaceRoot || get().sessionId !== sessionId || get().diffView !== view || (view === "committed" && get().gitCommitOid !== commitOid)) return;
      set({ gitDiff: previous, gitDiffLoading: false, gitDiffError: errorText(error) });
    }
  },

  addDiffComment: (comment) =>
    set((state) => ({
      diffComments: [
        ...state.diffComments,
        { ...comment, id: `${comment.path}:${comment.side}:${comment.line}:${Date.now()}`, createdAt: Date.now() },
      ],
    })),

  removeDiffComment: (id) =>
    set((state) => ({ diffComments: state.diffComments.filter((comment) => comment.id !== id) })),

  clearDiffComments: () => set({ diffComments: [] }),

  loadGitFileBody: async (path, cursor = null) => {
    const sessionId = get().sessionId;
    const view = get().diffView;
    if (isSessionDiffView(view)) return;
    const commitOid = view === "committed" ? get().gitCommitOid : null;
    const workspaceRoot = get().workspaceRoot;
    if (!workspaceRoot) return;
    const existing = get().gitFileBodies[path];
    const scopePage = get().gitDiff;
    const sourceIdentity = gitFileSourceIdentity(scopePage?.fileIndex?.find((file) => file.path === path), scopePage?.headOid);
    if (existing?.loading && bodyRequests.get(path)?.sourceIdentity === sourceIdentity) return;
    // A fresh load starts a new page list; a continuation appends to the one
    // the cursor came from.
    const basePages = cursor
      ? existing?.pages.length
        ? existing.pages
        : scopePage?.scopeKind === "file" && scopePage.path === path && scopePage.nextCursor === cursor
          ? [scopePage.diff]
          : []
      : [];
    if (cursor && (basePages.length === 0 || existing?.stale || (existing && existing.nextCursor !== cursor))) {
      set((state) => ({
        gitFileBodies: {
          ...state.gitFileBodies,
          [path]: {
            ...existing,
            pages: existing?.pages ?? [],
            nextCursor: null,
            complete: false,
            error: "Diff page is no longer available. Reload the diff.",
            loading: false,
            sourceIdentity: existing?.sourceIdentity ?? null,
            stale: existing?.stale ?? false,
          },
        },
      }));
      return;
    }
    const empty: GitFileBodyState = {
      pages: basePages,
      nextCursor: null,
      complete: false,
      error: null,
      loading: false,
      sourceIdentity: null,
      stale: false,
    };
    const patch = (next: Partial<GitFileBodyState>) =>
      set((state) => ({
        gitFileBodies: {
          ...state.gitFileBodies,
          [path]: { ...empty, ...state.gitFileBodies[path], ...next },
        },
      }));
    const bodyRequest = { sourceIdentity };
    bodyRequests.set(path, bodyRequest);
    const isCurrent = () => get().workspaceRoot === workspaceRoot && get().sessionId === sessionId && get().diffView === view && (view !== "committed" || get().gitCommitOid === commitOid) && bodyRequests.get(path) === bodyRequest;
    patch({ loading: true, error: null, nextCursor: null });
    try {
      const response = await codeModeWorkspaceGitDiff({ kind: "file", path }, { cursor, view, commitOid }, sessionId);
      if (!isCurrent()) return;
      if ((response.view ?? "uncommitted") !== view || (view === "committed" && (response.commitOid ?? null) !== commitOid)) {
        throw new Error("Git diff file response belongs to another view.");
      }
      const responseIdentity = gitFileSourceIdentity(response.fileIndex?.find((file) => file.path === path), response.headOid);
      if (sourceIdentity !== null && responseIdentity !== sourceIdentity) {
        throw new Error("File changed while loading changes. Refresh the diff to try again.");
      }
      const indexed = scopePage?.fileIndex?.find((file) => file.path === path);
      if (!cursor && indexed && indexed.addedLines + indexed.removedLines > 0 && !response.diff.trim()) {
        throw new Error("The indexed file has changes, but Git returned no patch. Refresh the workspace and retry.");
      }
      patch({
        pages: [...basePages, response.diff],
        loading: false,
        error: null,
        nextCursor: response.nextCursor ?? null,
        complete: response.complete ?? true,
        sourceIdentity: responseIdentity,
        stale: false,
      });
    } catch (error) {
      if (!isCurrent()) return;
      patch({ loading: false, error: errorText(error) });
    } finally {
      if (bodyRequests.get(path) === bodyRequest) bodyRequests.delete(path);
    }
  },

  refreshGitStatus: (rerun = false) => {
    const sessionId = get().sessionId;
    const workspaceRoot = get().workspaceRoot;
    const effectiveRoot = get().tree?.root;
    if (!workspaceRoot) {
      set({ gitStatus: null, gitStatusError: null, gitBranchError: null });
      return Promise.resolve();
    }
    return queueRefresh(`status:${sessionId}:${workspaceRoot}:${effectiveRoot}`, async () => {
      const current = () => get().sessionId === sessionId && get().workspaceRoot === workspaceRoot && get().tree?.root === effectiveRoot;
      if (!current()) return;
      try {
        const gitStatus = await codeModeWorkspaceGitStatus(sessionId);
        if (!current()) return;
        set({ gitStatus, gitStatusError: null, gitBranchError: null, ...(gitStatus === null ? { gitBranches: null } : {}) });
      } catch (error) {
        if (!current()) return;
        set({ gitStatus: null, gitStatusError: errorText(error), gitBranchError: errorText(error) });
      }
    }, rerun);
  },

  refreshGitBranches: (rerun = false) => {
    const sessionId = get().sessionId;
    const workspaceRoot = get().workspaceRoot;
    const effectiveRoot = get().tree?.root;
    if (!workspaceRoot) {
      set({ gitBranches: null, gitBranchLoading: false, gitBranchError: null });
      return Promise.resolve();
    }
    return queueRefresh(`branches:${sessionId}:${workspaceRoot}:${effectiveRoot}`, async () => {
      const current = () => get().sessionId === sessionId && get().workspaceRoot === workspaceRoot && get().tree?.root === effectiveRoot;
      if (!current()) return;
      set({ gitBranchLoading: true, gitBranchError: null });
      try {
        const gitBranches = await codeModeWorkspaceGitBranches(sessionId);
        if (!current()) return;
        set({ gitBranches, gitBranchLoading: false, gitBranchError: null });
      } catch (error) {
        if (!current()) return;
        set({ gitBranches: null, gitBranchLoading: false, gitBranchError: errorText(error) });
      }
    }, rerun);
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
    set({ gitStatus: result.status, gitCommitOid: null, gitCommits: [], gitCommitError: null });
    try {
      await get().refresh();
      if (get().diffView === "committed") void get().loadGitCommits();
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
    set({ gitStatus: result.status, gitCommitOid: null, gitCommits: [], gitCommitError: null });
    try {
      await get().refresh();
      if (get().diffView === "committed") void get().loadGitCommits();
      set({ gitBranchLoading: false, gitBranchError: null });
    } catch (error) {
      set({ gitBranchLoading: false, lastError: errorText(error) });
      throw error;
    }
  },

  loadWorkspace: async (preferredRoot) => {
    const sessionId = get().sessionId;
    const owner = findChatHistoryStore(sessionId);
    const sessionEditPolicy = owner?.getState().editPolicy ?? "ledger";
    const durable = Boolean(sessionId && !sessionId.startsWith("incognito-"));
    set({ loading: true, lastError: null });
    try {
      if (preferredRoot === null || (owner?.getState().workspaceSelection === "just_chatting" && !owner.getState().activeTakeoverRunId)) {
        // Durable selections are owned by the session record. Hydration must
        // not issue picker mutations, especially Clear after Just Chatting.
        // Only the ephemeral compatibility picker still needs an explicit clear.
        if (!durable && hasTauriRuntime()) {
          await codeModeClearWorkspaceRoot(sessionId).catch(() => undefined);
        }
        if (get().sessionId !== sessionId) {
          set({ loading: false });
          return;
        }
        bodyRequests.clear();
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
          gitCommitOid: null,
          gitCommits: [],
          gitCommitError: null,
          gitDiff: null,
          gitFileBodies: {},
          diffComments: [],
          gitDiffLoading: false,
          gitDiffError: null,
          gitStatus: null, gitStatusError: null,
          gitBranches: null,
          gitBranchError: null,
          gitBranchLoading: false,
          loading: false,
          lastError: null,
        });
        return;
      }
      if (!durable && preferredRoot && hasTauriRuntime()) {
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
      if (get().sessionId !== sessionId) return;
      const workspaceRoot = rootState.root ?? null;
      const unchangedRoot = sameWorkspacePath(get().workspaceRoot, workspaceRoot);
      if (!unchangedRoot) bodyRequests.clear();
      set({
        ...(unchangedRoot ? {} : {
          tree: null, pendingDiffs: [], appliedDiffs: [],
          activeFilePath: null, activeFileContent: "", activeFilePreview: null,
          activeFileObservation: null, observedReads: {}, diffScope: null,
          gitCommitOid: null, gitCommits: [], gitCommitError: null,
          gitDiff: null, gitFileBodies: {}, diffComments: [], gitDiffError: null,
          gitStatus: null, gitStatusError: null, gitBranches: null, gitBranchError: null,
        }),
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
          gitCommitOid: null,
          gitCommits: [],
          gitCommitError: null,
          gitDiff: null,
          gitFileBodies: {},
          diffComments: [],
          gitDiffLoading: false,
          gitDiffError: null,
          gitStatus: null, gitStatusError: null,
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
      options: { directory: true, multiple: false, title: "Select project" } });
    const path = Array.isArray(picked) ? picked[0] ?? null : picked;
    // Selecting a folder is not a workspace mutation. The caller first binds
    // the durable session owner, then sets the root on that owner's store.
    return path;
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
      const unchangedRoot = sameWorkspacePath(get().workspaceRoot, workspaceRoot);
      set({
        workspaceRoot,
        dialogAvailable: rootState.dialogAvailable,
        diffScope: null,
        ...(unchangedRoot ? {} : { gitCommitOid: null, gitCommits: [], gitCommitError: null }),
        gitDiff: null,
        gitFileBodies: {},
        diffComments: [],
        gitDiffError: null,
        gitStatus: null, gitStatusError: null,
        gitBranches: null,
        gitBranchError: null,
        // Rebinding the same project (a mount/hydration refresh) must never
        // discard the file selected by a citation. A different root still
        // discards all file/read evidence for the old workspace.
        ...(unchangedRoot ? {} : {
          activeFilePath: null,
          activeFileContent: "",
          activeFilePreview: null,
          activeFileObservation: null,
          observedReads: {},
        }),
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

  selectJustChatting: async () => {
    const sessionId = get().sessionId;
    if (!sessionId) {
      throw new Error("Just Chatting requires a session identity before it can be selected.");
    }
    set({ loading: true, lastError: null });
    try {
      await codeModeSelectJustChatting(sessionId);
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
        gitFileBodies: {},
        diffComments: [],
        gitDiffLoading: false,
        gitDiffError: null,
        gitStatus: null,
        gitStatusError: null,
        gitBranches: null,
        gitBranchError: null,
        gitBranchLoading: false,
      });
      const owner = findChatHistoryStore(sessionId);
      if (owner) {
        await owner.getState().setWorkspaceRootForSession(null, {
          persist: false,
          selection: "just_chatting",
        });
      }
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

  refresh: () => {
    const sessionId = get().sessionId;
    const workspaceRoot = get().workspaceRoot;
    return queueRefresh(`workspace:${sessionId}:${workspaceRoot}`, async () => {
      if (get().sessionId !== sessionId || get().workspaceRoot !== workspaceRoot) return;
      const effectiveRoot = get().tree?.root;
      const [tree, pendingDiffs, appliedDiffs] = await Promise.all([
        codeModeWorkspaceTree(sessionId),
        codeModePendingDiffs(sessionId),
        codeModeAppliedDiffs(sessionId).catch(() => []),
      ]);
      if (get().sessionId !== sessionId || get().workspaceRoot !== workspaceRoot || get().tree?.root !== effectiveRoot) return;
      // A new effective workspace (for example a private worker takeover)
      // cannot inherit the old tree's file selection; normal refreshes must
      // preserve it because unchanged files are absent from the compact tree.
      const sameEffectiveRoot = !effectiveRoot || sameWorkspacePath(effectiveRoot, tree.root);
      const activeFilePath = sameEffectiveRoot
        ? activeFileOrFirst(tree, pendingDiffs, get().activeFilePath)
        : null;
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
      const previousBranch = get().gitStatus?.currentBranch;
      await Promise.all([get().refreshGitStatus(true), get().loadGitDiff()]);
      if (!get().gitBranches || previousBranch !== get().gitStatus?.currentBranch) {
        await get().refreshGitBranches(true);
      }
    }, true);
  },

  selectFile: async (path) => {
    const cleanPath = parseSourceReference(path)?.path ?? path;
    set({ activeCitationLineOffset: 0, activeCitationPath: null });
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
      // A Just Chatting session has no project root, but a generated report
      // under the app output area is still a readable session-owned artifact.
      // Use the separate backend-authorized artifact reader ONLY for an
      // already registered document, never for an arbitrary model-supplied
      // absolute path. This also supports Files' explicit Open action.
      const ownerSessionId = get().sessionId;
      const identity = pathIdentity(cleanPath);
      const ownerArtifacts = ownerSessionId
        ? planProjectionForSession(usePlanArtifactStore.getState(), ownerSessionId)
        : null;
      const created = new Set((ownerArtifacts?.createdPaths ?? []).map(pathIdentity));
      const matchingDocuments = ownerArtifacts
        ? ownerArtifacts.deliverables
            .filter((artifact) =>
              isDocumentDeliverable(artifact) &&
              absoluteArtifactPath(artifact.path) &&
              // Prose alone can register a suggested path as a tab. It must
              // never grant this rootless workspace file-reader fallback.
              created.has(pathIdentity(artifact.path)) &&
              (pathIdentity(artifact.path) === identity ||
                (!absoluteArtifactPath(cleanPath) && pathIdentity(artifact.path).endsWith(`/${identity}`)))
            )
        : [];
      if (ownerSessionId && matchingDocuments.length === 1) {
        try {
          const artifact = await codeModeReadOutputArtifact(matchingDocuments[0].path, ownerSessionId);
          set({
            activeFilePath: artifact.path,
            activeFileContent: artifact.content,
            activeFilePreview: artifact,
            activeFileObservation: null,
            codeFocusLine: null,
            lastError: null,
          });
          return;
        } catch (artifactError) {
          set({
            activeFilePath: cleanPath,
            activeFileContent: "",
            activeFilePreview: null,
            activeFileObservation: null,
            codeFocusLine: null,
            lastError: errorText(artifactError),
          });
          return;
        }
      }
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

  selectCitationPreview: (preview, lineOffset) => set({
    activeFilePath: preview.path,
    activeFileContent: preview.content,
    activeFilePreview: { ...preview, readOnly: true },
    activeFileObservation: null,
    activeCitationLineOffset: Math.max(0, Math.floor(lineOffset)),
    activeCitationPath: preview.path,
    codeFocusLine: null,
    lastError: null,
  }),
  showCitationError: (path, message) => set({
    activeFilePath: path,
    activeFileContent: "",
    activeFilePreview: null,
    activeFileObservation: null,
    activeCitationLineOffset: 0,
    activeCitationPath: null,
    codeFocusLine: null,
    lastError: message,
  }),

  recordObservedRead: (event) => {
    const sessionId = get().sessionId;
    if (event.sessionId && event.sessionId !== sessionId) return;
    // F7: workspaceRoot is the project association (R), while the backend tree
    // is rooted at the authoritative effective assignment (R/M/W). Relativize
    // execution evidence against the effective tree root or isolated-M reads
    // leak back into the editor as absolute managed-worktree paths.
    const observed = recordFromExecutionEvent(event, get().tree?.root ?? get().workspaceRoot);
    const gitState = gitStateFromCodeModeEvent(event);
    if (!observed && !gitState) return;
    if (gitState?.gitDiff && get().diffView === "uncommitted") {
      set((state) => ({ gitDiffRequestSequence: state.gitDiffRequestSequence + 1 }));
      applyGitDiff(gitState.gitDiff);
    } else if (gitState) set(gitState);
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
      // Agent reads provide evidence for explicit file selection. They must
      // not navigate the user's Files viewer or replace its current preview.
      // selectFile() uses these observations when the user opens that path.
      return { observedReads: { ...state.observedReads, [observed.path]: observed } };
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

  acknowledgeAppliedDiff: async (path) => {
    const sessionId = get().sessionId;
    const appliedDiffs = await codeModeAcknowledgeAppliedDiff(path, sessionId);
    set({ appliedDiffs, lastError: null });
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
  }));
  if (initialSessionId) codeModeStoresBySession.set(initialSessionId, store);
  return store;
}
