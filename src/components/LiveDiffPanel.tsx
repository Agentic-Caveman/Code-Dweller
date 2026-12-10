import { Check, ChevronLeft, ChevronRight, Diff, Maximize2, RotateCcw, X, type LucideIcon } from "lucide-react";
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { latestTurnReview, reviewTargetKey, reviewStats } from "../lib/diffReview";
import { TurnDiffCards } from "./chat/ToolTimelineBlock";
import { AgentRunEvidenceCard } from "./chat/AgentRunEvidenceCard";
import { buildLiveDiffRenderState } from "../lib/liveDiffModel";
import { pendingDiffLines } from "../lib/diffRowsModel";
import { describeError } from "../lib/describeError";
import {
  joinGitDiffPages,
  modeChange,
  parseGitDiffLines,
  type GitDiffFile,
  type GitDiffLine,
} from "../lib/gitDiffModel";
import { diffScopeLabel, pathsInScope, type DiffScope } from "../lib/workspaceTreeModel";
import {
  codeModeAppliedDiffPreview,
  type AppliedDiff,
  type PendingDiff,
  type WorkspaceGitDiff,
} from "../ipc/codeMode";
import {
  type CodeModeStoreHook,
  type DiffLineComment,
  type GitFileBodyState,
} from "../stores/codeModeStore";
import { useCodeModeStoreForSurface } from "../stores/codeModeContext";
import { useChatHistoryStoreForSurface } from "../stores/chatHistoryContext";
import { useCenterStageStore } from "../stores/centerStageStore";
import { useComposerDraftStore } from "../stores/composerDraftStore";
import { useWorkspaceCodeHydration } from "../hooks/useWorkspaceCodeHydration";
import { DiffViewSelect } from "./DiffViewSelect";
import { DiffDisplayControls } from "./diff/DiffDisplayControls";
import { appliedDiffsForView, isSessionDiffView, type DiffView } from "../lib/diffView";
import {
  readLiveDiffLayout,
  readLiveDiffWrap,
} from "../lib/liveDiffPreferences";
import { EmptyLine } from "./EmptyLine";
import { LiveDiffFileHeader } from "./LiveDiffFileHeader";
import {
  DiffRowsView,
  type DiffCommentAnchor,
  type DiffLayout,
  type DiffRowComment,
} from "./diff/DiffRowsView";

/**
 * Reviewing changes is its own surface. It opens beside the conversation like
 * any other workspace surface and owns its own data: it hydrates the workspace
 * and loads the working-tree diff itself.
 */
export function LiveDiffPanel() {
  const codeMode = useCodeModeStoreForSurface();
  const pendingDiffs = codeMode((state) => state.pendingDiffs);
  const appliedDiffs = codeMode((state) => state.appliedDiffs);
  const scope = codeMode((state) => state.diffScope);
  const diffView = codeMode((state) => state.diffView);
  const setDiffView = codeMode((state) => state.setDiffView);
  const gitCommits = codeMode((state) => state.gitCommits);
  const gitCommitOid = codeMode((state) => state.gitCommitOid);
  const gitCommitError = codeMode((state) => state.gitCommitError);
  const setGitCommitOid = codeMode((state) => state.setGitCommitOid);
  const setDiffScope = codeMode((state) => state.setDiffScope);
  const gitDiff = codeMode((state) => state.gitDiff);
  const gitDiffLoading = codeMode((state) => state.gitDiffLoading);
  const gitDiffError = codeMode((state) => state.gitDiffError);
  const loadGitDiff = codeMode((state) => state.loadGitDiff);
  const workspaceRoot = codeMode((state) => state.workspaceRoot);
  const acceptDiff = codeMode((state) => state.acceptDiff);
  const acceptAllDiffs = codeMode((state) => state.acceptAllDiffs);
  const rejectDiff = codeMode((state) => state.rejectDiff);
  const rejectAllDiffs = codeMode((state) => state.rejectAllDiffs);
  const acknowledgeDiff = codeMode((state) => state.acknowledgeAppliedDiff);
  const undoDiff = codeMode((state) => state.undoAppliedDiff);
  const undoAllDiffs = codeMode((state) => state.undoAllAppliedDiffs);
  const fileBodies = codeMode((state) => state.gitFileBodies);
  const loadFileBody = codeMode((state) => state.loadGitFileBody);
  const diffComments = codeMode((state) => state.diffComments);
  const addDiffComment = codeMode((state) => state.addDiffComment);
  const removeDiffComment = codeMode((state) => state.removeDiffComment);
  const clearDiffComments = codeMode((state) => state.clearDiffComments);
  const chatStore = useChatHistoryStoreForSurface();
  const sessionId = chatStore((state) => state.sessionId);
  const messages = chatStore((state) => state.messages);
  const reviewTarget = codeMode((state) => state.reviewTarget);
  const lastTurn = useMemo(() => latestTurnReview(messages), [messages]);
  const turnView = diffView === "review" || diffView === "last_turn";
  const target = diffView === "review" ? reviewTarget : lastTurn;
  const targetStats = reviewStats(target, scope);
  const hasRecordedChanges = target?.kind === "run" ? (target.artifact.totalFiles ?? target.artifact.files.length) > 0 : targetStats.added !== 0 || targetStats.removed !== 0;

  const commentsFor = useCallback(
    (path: string) =>
      diffComments
        .filter((comment) => comment.path === path)
        .map((comment) => ({ id: comment.id, side: comment.side, line: comment.line, body: comment.body })),
    [diffComments],
  );

  // Notes are collected while reading and handed over as one request. Firing a
  // message per line would bury the review in the transcript and give the
  // agent the remarks out of order.
  const sendCommentsToComposer = () => {
    if (!sessionId || diffComments.length === 0) return;
    const byFile = new Map<string, DiffLineComment[]>();
    for (const comment of diffComments) {
      byFile.set(comment.path, [...(byFile.get(comment.path) ?? []), comment]);
    }
    const request = [
      "Please address these review comments:",
      "",
      ...[...byFile.entries()].flatMap(([path, entries]) => [
        `${path}`,
        ...entries
          .slice()
          .sort((left, right) => left.line - right.line)
          .map((entry) => `  line ${entry.line} (${entry.side === "old" ? "removed" : "current"}): ${entry.body}`),
        "",
      ]),
    ].join("\n");
    const drafts = useComposerDraftStore.getState();
    const existing = drafts.draftFor(sessionId).text;
    drafts.setDraftText(sessionId, existing ? `${existing.replace(/\s+$/, "")}\n\n${request}` : request);
    clearDiffComments();
  };

  // How the reader wants to read, not a property of any one diff — so it is
  // a durable user preference, not disposable panel state. Closing/reopening
  // Live Diff must not reset how the user reads diffs.
  const [layout, setLayout] = useState<DiffLayout>(() => readLiveDiffLayout());
  const [wrap, setWrap] = useState(() => readLiveDiffWrap());

  useWorkspaceCodeHydration(true);

  // The panel loads its own diff: nothing else is guaranteed to be mounted.
  useEffect(() => {
    if (!workspaceRoot || isSessionDiffView(diffView)) return;
    void loadGitDiff(scope);
  }, [workspaceRoot, scope, diffView, loadGitDiff]);

  return (
    // `w-full min-w-0` is load-bearing. The workspace mounts this as a flex
    // item, whose `min-width: auto` floors it at its content's min-content
    // width — which a long diff line inflates past the pane. The panel then
    // overflowed its surface, and the surface's `overflow-hidden` clipped
    // whatever sat at the right edge: the view controls and the body's own
    // scrollbar. Both looked absent rather than off-screen.
    <div
      data-live-diff-panel="true"
      className="flex h-full min-h-0 w-full min-w-0 flex-col bg-[var(--bg-base)]"
    >
      <header className="flex h-9 shrink-0 items-center gap-2 border-b border-[var(--glass-border)] px-2 text-meta font-semibold text-[var(--text-secondary)]">
        <Diff size={11} className="shrink-0 text-[var(--mode-accent)]" />
        <span className="truncate">Live Diff</span>
        {!turnView && pendingDiffs.length > 0 && (
          <span className="mono shrink-0 rounded-control bg-[rgba(231,229,224,0.12)] px-1 py-0.5 text-micro tracking-[0.2px] text-[var(--mode-accent)]">
            +{pendingDiffs.reduce((sum, diff) => sum + diff.added, 0)} -
            {pendingDiffs.reduce((sum, diff) => sum + diff.removed, 0)}
          </span>
        )}
        <div className="ml-auto flex shrink-0 items-center gap-1">
          <DiffDisplayControls layout={layout} wrap={wrap} onLayoutChange={setLayout} onWrapChange={setWrap} />
          {diffComments.length > 0 && (
            <button
              type="button"
              data-diff-comments-send="true"
              title="Put these review comments in the composer"
              onClick={sendCommentsToComposer}
              className="h-6 whitespace-nowrap rounded-control border border-[rgba(var(--mode-accent-rgb),0.4)] bg-[rgba(var(--mode-accent-rgb),0.14)] px-2 text-micro uppercase tracking-[0.4px] text-[var(--mode-accent)] transition hover:border-[var(--glass-border-hi)]"
            >
              Request {diffComments.length} {diffComments.length === 1 ? "change" : "changes"}
            </button>
          )}
          {!turnView && pendingDiffs.length > 0 && (
            <button
              type="button"
              data-code-mode-accept-all="true"
              onClick={() => void acceptAllDiffs()}
              className="mono h-6 whitespace-nowrap rounded-panel border border-[rgba(201,168,76,0.32)] bg-[rgba(201,168,76,0.08)] px-2 text-label font-semibold uppercase tracking-[0.3px] text-[var(--accent-gold)] transition hover:border-[rgba(201,168,76,0.52)]"
            >
              Accept all
            </button>
          )}
        </div>
      </header>
      {/* The body owns the single vertical scrollbar; the header above it is
          shrink-0 so it can never be scrolled away or clipped. */}
      <div className="min-h-0 flex-1 overflow-hidden">
        {turnView ? (
          <div data-live-diff-tab="true" data-live-diff-evidence-view={diffView} className="h-full overflow-y-auto overflow-x-hidden">
            <div className="flex items-center gap-2 px-3 py-1.5">
              <DiffViewSelect value={diffView} onChange={setDiffView} compact />
              {scope && <button type="button" onClick={() => setDiffScope(null)}>Clear scope</button>}
            </div>
            {target && hasRecordedChanges ? (
              target.kind === "turn" ? (
                <TurnDiffCards key={diffView + reviewTargetKey(target)} timeline={target.timeline} review scope={scope} layout={layout} wrap={wrap} />
              ) : (
                <AgentRunEvidenceCard key={diffView + reviewTargetKey(target)} artifact={target.artifact} disposition={target.disposition}
                  initiallyExpandedPaths={target.artifact.files.map(file => file.path)} review layout={layout} wrap={wrap} />
              )
            ) : (
              <div className="px-3 py-2"><EmptyLine>No recorded changes for this {diffView === "last_turn" ? "last turn" : "review"}.</EmptyLine></div>
            )}
          </div>
        ) : <LiveDiffBody
          pendingDiffs={pendingDiffs}
          appliedDiffs={appliedDiffs}
          diffView={diffView}
          onDiffViewChange={setDiffView}
          gitCommits={gitCommits}
          gitCommitOid={gitCommitOid}
          gitCommitError={gitCommitError}
          onGitCommitChange={setGitCommitOid}
          scope={scope}
          gitDiff={gitDiff}
          gitDiffLoading={gitDiffLoading}
          gitDiffError={gitDiffError}
          onClearScope={() => setDiffScope(null)}
          onAcceptDiff={(path) => void acceptDiff(path)}
          onRejectDiff={(path) => void rejectDiff(path)}
          onRejectAll={() => void rejectAllDiffs()}
          onAcknowledgeDiff={(path) => void acknowledgeDiff(path)}
          onUndoDiff={(path) => void undoDiff(path)}
          onUndoAll={() => void undoAllDiffs()}
          fileBodies={fileBodies}
          onLoadFileBody={(path, cursor) => void loadFileBody(path, cursor)}
          layout={layout}
          wrap={wrap}
          commentsFor={commentsFor}
          onAddComment={addDiffComment}
          onRemoveComment={removeDiffComment}
        />}
      </div>
    </div>
  );
}

/**
 * A diff this size is worth pulling in for the reader; past it, they ask.
 */
const AUTO_LOAD_MAX_CHANGED_LINES = 2_000;
/** A ceiling on how many bodies one view pulls in unasked. */
const AUTO_LOAD_FILE_LIMIT = 60;
/** Past this many rendered rows, show one file at a time instead. */
const FILE_PAGER_LINE_BUDGET = 2_500;
/** …and past this many files, whatever their size. */
const FILE_PAGER_MAX_FILES = 12;

const EMPTY_FILES: GitDiffFile[] = [];

function LiveDiffActionButton({
  label,
  tone,
  icon: Icon,
  onClick,
}: {
  label: string;
  tone: "accept" | "reject" | "undo";
  icon: LucideIcon;
  onClick: () => void;
}) {
  const toneClass =
    tone === "accept"
      ? "border-[rgba(78,201,139,0.34)] bg-[rgba(78,201,139,0.08)] text-[var(--status-green)] hover:border-[rgba(78,201,139,0.6)]"
      : tone === "reject"
        ? "border-[rgba(217,85,85,0.36)] bg-[rgba(217,85,85,0.08)] text-[var(--status-red)] hover:border-[rgba(217,85,85,0.6)]"
        : "border-[rgba(224,130,48,0.38)] bg-[rgba(224,130,48,0.1)] text-[var(--status-amber)] hover:border-[rgba(224,130,48,0.6)]";
  return (
    <button
      type="button"
      data-live-diff-action={tone}
      onClick={onClick}
      className={`mono inline-flex shrink-0 items-center gap-1 rounded-control border px-1.5 py-0.5 text-micro font-semibold uppercase tracking-[0.3px] transition ${toneClass}`}
    >
      <Icon size={9} /> {label}
    </button>
  );
}

function LiveDiffBody({
  pendingDiffs,
  appliedDiffs,
  diffView,
  onDiffViewChange,
  gitCommits,
  gitCommitOid,
  gitCommitError,
  onGitCommitChange,
  scope,
  gitDiff,
  gitDiffLoading,
  gitDiffError,
  onClearScope,
  onAcceptDiff,
  onRejectDiff,
  onRejectAll,
  onAcknowledgeDiff,
  onUndoDiff,
  onUndoAll,
  fileBodies,
  onLoadFileBody,
  layout,
  wrap,
  commentsFor,
  onAddComment,
  onRemoveComment,
}: {
  pendingDiffs: PendingDiff[];
  appliedDiffs: AppliedDiff[];
  diffView: DiffView;
  onDiffViewChange: (view: DiffView) => void;
  gitCommits: Array<{ oid: string; subject: string }>;
  gitCommitOid: string | null;
  gitCommitError: string | null;
  onGitCommitChange: (oid: string) => void;
  scope: DiffScope;
  gitDiff: WorkspaceGitDiff | null;
  gitDiffLoading: boolean;
  gitDiffError: string | null;
  onClearScope: () => void;
  onAcceptDiff: (path: string) => void;
  onRejectDiff: (path: string) => void;
  onRejectAll: () => void;
  onAcknowledgeDiff: (path: string) => void;
  onUndoDiff: (path: string) => void;
  onUndoAll: () => void;
  fileBodies: Record<string, GitFileBodyState>;
  onLoadFileBody: (path: string, cursor?: string | null) => void;
  layout: DiffLayout;
  wrap: boolean;
  commentsFor: (path: string) => DiffRowComment[];
  onAddComment: (comment: Omit<DiffLineComment, "id" | "createdAt">) => void;
  onRemoveComment: (id: string) => void;
}) {
  // Scope follows the Project Root tree selection: a file shows only its own
  // diff, a folder shows the combined diffs of changed files beneath it.
  const liveDiffCodeMode = useCodeModeStoreForSurface();
  const liveDiffSessionId = useChatHistoryStoreForSurface()((state) => state.sessionId);
  // Memoized because the result holds the parsed file sections the diff
  // bodies render from: rebuilding it every render handed each body a fresh
  // array identity, which re-parsed and re-tokenized every file on any
  // unrelated state change.
  const sessionView = isSessionDiffView(diffView);
  const renderState = useMemo(
    () => buildLiveDiffRenderState({
      pendingDiffs: diffView === "session" ? pendingDiffs : [],
      scope,
      gitDiff: sessionView ? null : gitDiff,
      gitDiffLoading: sessionView ? false : gitDiffLoading,
      gitDiffError: sessionView ? null : gitDiffError,
    }),
    [pendingDiffs, scope, gitDiff, gitDiffLoading, gitDiffError, sessionView],
  );
  const appliedInScope = pathsInScope(appliedDiffsForView(appliedDiffs, diffView), scope);
  // Paths whose file has since been deleted. The row and its body fetch
  // separately, and the buttons have to know what the body just learned.
  const [missingPaths, setMissingPaths] = useState<ReadonlySet<string>>(new Set());
  const visibleApplied = appliedInScope;
  const scrollRef = useRef<HTMLDivElement | null>(null);

  // The all/folder response inlines bodies only while its byte budget lasts,
  // so on a branch with dozens of changed files almost every row arrived as a
  // "Load diff" button. That is the transport's business, not the reader's:
  // they opened a diff viewer to see diffs. Ordinary files therefore pull
  // their own body in, one at a time — each is its own bounded request, and
  // finishing one re-runs this to start the next. Genuinely large diffs keep
  // the button, because fetching megabytes nobody asked to read is the cost
  // the bounded view exists to avoid.
  const gitFiles = renderState.kind === "git" ? renderState.files : EMPTY_FILES;

  // A branch-sized diff is tens of thousands of rows. Rendering them all at
  // once is what made scrolling stutter — the cost is the DOM, not the data —
  // so past a certain size the panel shows one file at a time and moving
  // between them is instant because only one file is ever mounted.
  const totalChangedLines = gitFiles.reduce((sum, file) => sum + file.added + file.removed, 0);
  const paginated =
    gitFiles.length > 1 &&
    (totalChangedLines > FILE_PAGER_LINE_BUDGET || gitFiles.length > FILE_PAGER_MAX_FILES);
  const [fileCursor, setFileCursor] = useState(0);
  useEffect(() => {
    setFileCursor(0);
  }, [scope?.kind, scope?.path]);
  const cursor = Math.min(fileCursor, Math.max(gitFiles.length - 1, 0));
  const visibleFiles = paginated ? gitFiles.slice(cursor, cursor + 1) : gitFiles;

  const autoLoadedFiles = useRef(0);
  useEffect(() => {
    autoLoadedFiles.current = 0;
  }, [gitDiff]);
  useEffect(() => {
    if (autoLoadedFiles.current >= AUTO_LOAD_FILE_LIMIT) return;
    // Only what is on screen: paginated, that is the one file the reader is
    // looking at, so a large diff costs one request instead of sixty.
    const next = visibleFiles.find(
      (file) =>
        file.hunks.length === 0 &&
        !fileBodies[file.path] &&
        file.added + file.removed <= AUTO_LOAD_MAX_CHANGED_LINES,
    );
    if (!next) return;
    autoLoadedFiles.current += 1;
    onLoadFileBody(next.path);
  }, [visibleFiles, fileBodies, onLoadFileBody]);

  const pendingCount = renderState.kind === "pending" ? renderState.scopedDiffs.length : 0;
  const gitLineCount = renderState.kind === "git" ? renderState.lines.length : 0;
  const fileAnchorCount =
    (renderState.kind === "pending" ? renderState.scopedDiffs.length : 0) +
    (renderState.kind === "git" ? renderState.files.length : 0) +
    visibleApplied.length;

  function stepChange(direction: 1 | -1) {
    const container = scrollRef.current;
    if (!container) return;
    const anchors = Array.from(container.querySelectorAll<HTMLElement>("[data-live-diff-file]"));
    if (anchors.length === 0) return;
    const top = container.getBoundingClientRect().top;
    // Index of the first anchor at/below the fold, then step from there.
    const currentIndex = anchors.findIndex((anchor) => anchor.getBoundingClientRect().top - top > 1);
    const base = currentIndex < 0 ? anchors.length - 1 : currentIndex;
    const nextIndex = Math.min(Math.max(base + direction, 0), anchors.length - 1);
    const reducedMotion = window.matchMedia("(prefers-reduced-motion: reduce)").matches;
    anchors[nextIndex]?.scrollIntoView({ block: "start", behavior: reducedMotion ? "auto" : "smooth" });
  }

  return (
    <div
      ref={scrollRef}
      data-live-diff-tab="true"
      data-pending-count={pendingCount}
      data-applied-count={visibleApplied.length}
      data-git-diff-state={renderState.kind}
      data-git-diff-lines={gitLineCount}
      data-diff-scope={scope ? scope.path : ""}
      data-diff-scope-kind={scope ? scope.kind : "all"}
      className="mono h-full overflow-y-auto overflow-x-hidden pb-1.5 text-meta leading-[1.65]"
    >
      {(
        <div data-live-diff-view-header="true" className="flex items-center gap-2 px-3 pt-1.5 pb-1.5 text-label uppercase tracking-[0.8px] text-[var(--text-muted)]">
          <div className="min-w-0 flex-1 flex items-center gap-2">
            <DiffViewSelect value={diffView} onChange={onDiffViewChange} compact />
            {diffView === "committed" && gitCommits.length > 0 && (
              <select aria-label="Commit to inspect" value={gitCommitOid ?? ""}
                onChange={(event) => onGitCommitChange(event.currentTarget.value)}
                className="min-w-0 max-w-[220px] flex-1 truncate rounded-control border border-[var(--glass-border)] bg-[var(--bg-base)] px-1.5 py-0.5 text-label normal-case text-[var(--text-secondary)]">
                <option value="">Latest commit</option>
                {gitCommits.map(({ oid, subject }) => (
                  <option value={oid} key={oid}>{oid.slice(0, 8)} · {subject}</option>
                ))}
              </select>
            )}
            {diffView === "committed" && gitCommitError && (
              <span role="alert" title={gitCommitError} className="min-w-0 truncate text-[var(--status-red)]">
                Commit history unavailable: {gitCommitError}
              </span>
            )}
            {scope && <span className="min-w-0 truncate normal-case" title={diffScopeLabel(scope)}>{diffScopeLabel(scope)}</span>}
          </div>
          {/* Scrolling to the next file anchor only means something when the
              files are all mounted. Paginated, the pager below *is* the way
              between files, and this stepper had nothing left to scroll to. */}
          {fileAnchorCount > 1 && !paginated && (
            <div data-live-diff-stepper="true" className="flex shrink-0 items-center gap-0.5">
              <button
                type="button"
                data-live-diff-step="prev"
                title="Previous change"
                onClick={() => stepChange(-1)}
                className="rounded-control border border-[var(--glass-border)] p-0.5 text-[var(--text-secondary)] transition hover:text-[var(--mode-accent)]"
              >
                <ChevronLeft size={11} />
              </button>
              <button
                type="button"
                data-live-diff-step="next"
                title="Next change"
                onClick={() => stepChange(1)}
                className="rounded-control border border-[var(--glass-border)] p-0.5 text-[var(--text-secondary)] transition hover:text-[var(--mode-accent)]"
              >
                <ChevronRight size={11} />
              </button>
            </div>
          )}
          {scope && (
            <button
              type="button"
              data-diff-scope-clear="true"
              title="Stop scoping to the selected file or folder"
              onClick={onClearScope}
              className="shrink-0 rounded-control border border-[var(--glass-border)] px-1.5 py-0.5 text-micro uppercase tracking-[0.5px] text-[var(--text-secondary)] transition hover:text-[var(--mode-accent)]"
            >
              Clear scope
            </button>
          )}
        </div>
      )}

      {renderState.kind === "pending" && (
        <section data-live-diff-section="pending">
          <div className="flex items-center gap-2 px-3 py-1 text-label font-semibold uppercase tracking-[0.9px] text-[var(--text-muted)]">
            <span className="min-w-0 flex-1 truncate">Pending · {renderState.scopedDiffs.length}</span>
            <LiveDiffActionButton
              label="Reject all"
              tone="reject"
              icon={X}
              onClick={onRejectAll}
            />
          </div>
          {renderState.scopedDiffs.map((diff, index) => (
            <div
              key={diff.path}
              data-live-diff-file={diff.path}
              data-cd-entity="pendingDiff"
              data-cd-entity-id={`diff:${diff.path}`}
              data-live-diff-pending-file={diff.path}
              tabIndex={0}
              role="group"
              aria-label={`Pending diff for ${diff.path} — A accept, R reject`}
              aria-keyshortcuts="A R"
              onKeyDown={(event) => {
                const key = event.key.toLowerCase();
                if (key === "a") {
                  event.preventDefault();
                  onAcceptDiff(diff.path);
                } else if (key === "r") {
                  event.preventDefault();
                  onRejectDiff(diff.path);
                }
              }}
              className={`scroll-mt-8 outline-none focus-visible:bg-[rgba(231,229,224,0.07)] ${index > 0 ? "border-t border-[var(--glass-border)] pt-1.5" : ""}`}
            >
              <LiveDiffFileHeader
                path={diff.path}
                added={diff.added}
                removed={diff.removed}
                actions={(
                  <>
                    <button
                      type="button"
                      data-center-stage-expand="diff"
                      title="Expand"
                      onClick={() =>
                        useCenterStageStore.getState().openCenterStage({
                          kind: "diff",
                          path: diff.path,
                          diff: pendingDiffLines(diff)
                            .filter((line) => line.type !== "hunk")
                            .map((line) => line.text)
                            .join("\n"),
                        })
                      }
                      className="flex h-5 w-5 shrink-0 items-center justify-center rounded-control border border-transparent text-[var(--text-secondary)] transition hover:border-[var(--glass-border-hi)] hover:text-[var(--mode-accent)]"
                    >
                      <Maximize2 size={9} />
                    </button>
                    <LiveDiffActionButton label="Accept" tone="accept" icon={Check} onClick={() => onAcceptDiff(diff.path)} />
                    <LiveDiffActionButton label="Reject" tone="reject" icon={X} onClick={() => onRejectDiff(diff.path)} />
                  </>
                )}
              />
              <DiffRowsView
                lines={pendingDiffLines(diff)}
                path={diff.path}
                layout={layout}
                wrap={wrap}
              />
            </div>
          ))}
        </section>
      )}

      {visibleApplied.length > 0 && (
        <section data-live-diff-section="applied" className={renderState.kind === "pending" ? "border-t border-[var(--glass-border)] pt-1.5" : undefined}>
          <div className="flex items-center gap-2 px-3 py-1 text-label font-semibold uppercase tracking-[0.9px] text-[var(--text-muted)]">
            <span className="min-w-0 flex-1 truncate">Applied changes · {visibleApplied.length}</span>
            <LiveDiffActionButton label="Undo all" tone="undo" icon={RotateCcw} onClick={onUndoAll} />
          </div>
          {visibleApplied.map((diff) => (
            <div
              key={`${diff.path}-${diff.appliedAt}`}
              data-live-diff-file={diff.path}
              data-live-diff-applied-file={diff.path}
              data-cd-entity="appliedDiff"
              data-cd-entity-id={`diff:${diff.path}`}
              tabIndex={0}
              role="group"
              aria-label={`Applied diff for ${diff.path} — K keep, U undo`}
              aria-keyshortcuts="K U"
              onKeyDown={(event) => {
                const key = event.key.toLowerCase();
                if (key === "k") {
                  event.preventDefault();
                  onAcknowledgeDiff(diff.path);
                } else if (key === "u") {
                  event.preventDefault();
                  onUndoDiff(diff.path);
                }
              }}
              className="scroll-mt-8 outline-none focus-visible:bg-[rgba(231,229,224,0.07)]"
            >
              <LiveDiffFileHeader
                path={diff.path}
                added={diff.added}
                removed={diff.removed}
                icon={Diff}
                status={diff.turnId?.startsWith("task-") ? `task agent · ${diff.turnId.slice(0, 24)}…` : "applied"}
                actions={(
                  <>
                    <button
                      type="button"
                      data-center-stage-expand="applied-diff"
                      title="Expand"
                      onClick={() => void openAppliedDiffCenterStage(diff.path, liveDiffSessionId, liveDiffCodeMode)}
                      className="flex h-5 w-5 shrink-0 items-center justify-center rounded-control border border-transparent text-[var(--text-secondary)] transition hover:border-[var(--glass-border-hi)] hover:text-[var(--mode-accent)]"
                    >
                      <Maximize2 size={9} />
                    </button>
                    {missingPaths.has(diff.path) ? (
                      // Keep has nothing to keep and Undo has nothing to revert
                      // to. One honest action beats two that cannot fire.
                      <LiveDiffActionButton
                        label="Dismiss"
                        tone="accept"
                        icon={Check}
                        onClick={() => onAcknowledgeDiff(diff.path)}
                      />
                    ) : (
                      <>
                        <LiveDiffActionButton
                          label="Keep"
                          tone="accept"
                          icon={Check}
                          onClick={() => onAcknowledgeDiff(diff.path)}
                        />
                        <LiveDiffActionButton label="Undo" tone="undo" icon={RotateCcw} onClick={() => onUndoDiff(diff.path)} />
                      </>
                    )}
                  </>
                )}
              />
              <AppliedDiffBody
                path={diff.path}
                revision={diff.afterHash ?? `${diff.added}:${diff.removed}:${diff.appliedAt}`}
                layout={layout}
                wrap={wrap}
                onMissing={() => setMissingPaths((prev) => new Set(prev).add(diff.path))}
              />
            </div>
          ))}
        </section>
      )}

      {renderState.kind === "git" && (
        <section data-live-diff-git-body="true" className={visibleApplied.length > 0 ? "border-t border-[var(--glass-border)] pt-1.5" : undefined}>
          <div className="flex items-center gap-2 px-3 py-1 text-label uppercase tracking-[0.8px] text-[var(--text-muted)]">
            <Diff size={10} className="text-[var(--mode-accent)]" />
            {/* The scope strip above already names what is in view; repeating
                it here read as two headings for one list. */}
            <span className="min-w-0 flex-1 truncate">
              {renderState.files.length} {renderState.files.length === 1 ? "file" : "files"} changed
              {renderState.refreshing ? " · refreshing" : ""}
            </span>
            {paginated && (
              <div data-live-diff-file-pager="true" className="flex shrink-0 items-center gap-1 normal-case">
                <button
                  type="button"
                  data-file-pager="prev"
                  title="Previous file"
                  disabled={cursor === 0}
                  onClick={() => setFileCursor(Math.max(cursor - 1, 0))}
                  className="rounded-control border border-[var(--glass-border)] p-0.5 text-[var(--text-secondary)] transition hover:text-[var(--mode-accent)] disabled:opacity-35 disabled:hover:text-[var(--text-secondary)]"
                >
                  <ChevronLeft size={11} />
                </button>
                <span className="tabular-nums text-[var(--text-secondary)]">
                  File {cursor + 1} of {gitFiles.length}
                </span>
                <button
                  type="button"
                  data-file-pager="next"
                  title="Next file"
                  disabled={cursor >= gitFiles.length - 1}
                  onClick={() => setFileCursor(Math.min(cursor + 1, gitFiles.length - 1))}
                  className="rounded-control border border-[var(--glass-border)] p-0.5 text-[var(--text-secondary)] transition hover:text-[var(--mode-accent)] disabled:opacity-35 disabled:hover:text-[var(--text-secondary)]"
                >
                  <ChevronRight size={11} />
                </button>
              </div>
            )}
            <button
              type="button"
              data-center-stage-expand="git-diff"
              title="Expand"
              onClick={() =>
                useCenterStageStore.getState().openCenterStage({
                  kind: "diff",
                  path: renderState.scopeLabel,
                  diff: renderState.rawDiff,
                })
              }
              className="flex h-5 w-5 shrink-0 items-center justify-center rounded-control border border-transparent text-[var(--text-secondary)] transition hover:border-[var(--glass-border-hi)] hover:text-[var(--mode-accent)]"
            >
              <Maximize2 size={9} />
            </button>
          </div>
          {paginated && (
            <div className="mx-3 mb-1.5 rounded-control border border-[var(--glass-border)] bg-[rgba(231,229,224,0.04)] px-2 py-1 text-label normal-case text-[var(--text-muted)]">
              This diff is large, so it shows one file at a time.
            </div>
          )}
          {visibleFiles.map((file, index) => {
            // Bodies pulled in on demand live beside the scope response rather
            // than replacing it, so loading one file leaves the reader exactly
            // where they were in the all/folder view.
            const loaded = fileBodies[file.path];
            const loadedLines = loaded?.pages.length ? joinGitDiffPages(loaded.pages) : null;
            // A successful body request can still return no textual rows.
            // An empty array is truthy, so passing it to DiffRowsView silently
            // rendered nothing despite the file's nonzero change counts.
            // Keep the row actionable rather than presenting a blank diff.
            const body = loadedLines?.some((line) => line.type !== "meta")
              ? loadedLines
              : file.hunks.length > 0
                ? file.hunks
                : null;
            const nextCursor = loaded
              ? loaded.nextCursor
              : gitDiff?.scopeKind === "file" && gitDiff.path === file.path
                ? gitDiff.nextCursor
                : null;
            return (
              <article
                key={`${file.path}-${file.oldPath ?? ""}`}
                data-live-diff-file={file.path}
                data-live-diff-git-file={file.path}
                data-live-diff-file-status={file.status}
                data-live-diff-body-loaded={body ? "true" : "false"}
                className={`scroll-mt-8 ${index > 0 ? "mt-2 border-t border-[var(--glass-border)] pt-1" : ""}`}
              >
                <LiveDiffFileHeader
                  path={file.path}
                  oldPath={file.oldPath}
                  added={file.added}
                  removed={file.removed}
                  status={file.status}
                  mode={modeChange(file.metadata)}
                  actions={
                    body && loaded?.loading ? (
                      <span
                        role="status"
                        aria-live="polite"
                        data-git-diff-body-refreshing={file.path}
                        className="shrink-0 rounded-control border border-[var(--glass-border)] px-1 py-0.5 text-micro normal-case text-[var(--text-muted)]"
                      >
                        Refreshing…
                      </span>
                    ) : loaded?.error ? (
                      <button
                        type="button"
                        data-git-diff-retry-file={file.path}
                        onClick={() => onLoadFileBody(file.path)}
                        className="shrink-0 rounded-control border border-[var(--glass-border)] px-1 py-0.5 text-micro uppercase text-[var(--mode-accent)] hover:border-[var(--glass-border-hi)]"
                      >
                        Retry
                      </button>
                    ) : !body && !loaded?.loading ? (
                      <button
                        type="button"
                        data-git-diff-load-file={file.path}
                        onClick={() => onLoadFileBody(file.path)}
                        className="shrink-0 rounded-control border border-[var(--glass-border)] px-1 py-0.5 text-micro uppercase text-[var(--mode-accent)] hover:border-[var(--glass-border-hi)]"
                      >
                        Load diff
                      </button>
                    ) : undefined
                  }
                />
                {loaded?.error && (
                  <div className="px-3 py-1.5 text-meta text-[var(--status-red)]">{loaded.error}</div>
                )}
                {body ? (
                  <GitDiffPreview
                    lines={body}
                    path={file.path}
                    layout={layout}
                    wrap={wrap}
                    comments={commentsFor(file.path)}
                    onAddComment={(anchor, text) =>
                      onAddComment({ path: file.path, side: anchor.side, line: anchor.line, body: text })
                    }
                    onRemoveComment={onRemoveComment}
                  />
                ) : loaded?.error ? null : loaded?.loading ? (
                  <div className="px-3 py-1.5 text-meta text-[var(--text-muted)]">Loading changes…</div>
                ) : (
                  <div className="px-3 py-1.5 text-meta text-[var(--text-muted)]">
                    {file.added + file.removed > 0
                      ? `${(file.added + file.removed).toLocaleString()} changed ${file.added + file.removed === 1 ? "line" : "lines"}`
                      : "Changes available"}
                  </div>
                )}
                {nextCursor && !loaded?.loading && (
                  <div className="px-3 py-1.5">
                    <button
                      type="button"
                      data-git-diff-load-more-file={file.path}
                      onClick={() => onLoadFileBody(file.path, nextCursor)}
                      className="rounded-control border border-[var(--glass-border)] px-1.5 py-0.5 text-micro uppercase tracking-[0.4px] text-[var(--mode-accent)] hover:border-[var(--glass-border-hi)]"
                    >
                      Load more
                    </button>
                  </div>
                )}
              </article>
            );
          })}
        </section>
      )}

      {renderState.kind !== "pending" && renderState.kind !== "git" && visibleApplied.length === 0 && (
        <div className="px-3 py-2">
          <EmptyLine>{renderState.message}</EmptyLine>
        </div>
      )}
    </div>
  );
}

async function openAppliedDiffCenterStage(
  path: string,
  sessionId: string | null,
  codeMode: CodeModeStoreHook,
) {
  try {
    const preview = await codeModeAppliedDiffPreview(path, sessionId);
    const diff = preview.truncated ? `${preview.diff}\n… diff truncated for preview` : preview.diff;
    useCenterStageStore.getState().openCenterStage({ kind: "diff", path, diff });
  } catch (error) {
    codeMode.setState({ lastError: describeError(error) });
  }
}

// Inline red/green body for an applied edit. Applied diffs live on disk with
// undo tracking, so their body is reconstructed on demand (git --no-index
// between the session-baseline snapshot and the current file) rather than
// carried in the store. Fetched per file so each applied entry renders as
// header-then-full-diff, mirroring the Pending renderer.
function AppliedDiffBody({
  path,
  revision,
  layout,
  wrap,
  onMissing,
}: {
  path: string;
  revision: string;
  layout: DiffLayout;
  wrap: boolean;
  onMissing: () => void;
}) {
  const sessionId = useChatHistoryStoreForSurface()((state) => state.sessionId);
  const [lines, setLines] = useState<GitDiffLine[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [missing, setMissing] = useState(false);
  useEffect(() => {
    let cancelled = false;
    setLines(null);
    setError(null);
    setMissing(false);
    void codeModeAppliedDiffPreview(path, sessionId)
      .then((preview) => {
        if (cancelled) return;
        if (preview.missing) {
          setMissing(true);
          onMissing();
          return;
        }
        setLines(parseGitDiffLines(preview.diff));
      })
      .catch((err) => {
        if (!cancelled) setError(describeError(err));
      });
    return () => {
      cancelled = true;
    };
    // `onMissing` is a setState closure from the parent and stable enough for
    // this effect's purpose; re-running on its identity would refetch the
    // preview on every parent render.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [path, revision, sessionId]);

  // Deleted is a state, not a failure. Red text and a git error read as "the
  // preview broke"; this reads as what happened.
  if (missing) {
    return (
      <div className="px-3 py-1.5 text-label text-[var(--text-muted)]">
        This file no longer exists. The change is kept as a record of what was applied.
      </div>
    );
  }
  if (error) {
    return <div className="px-3 py-1.5 text-label text-[var(--status-red)]">Preview unavailable: {error}</div>;
  }
  if (lines === null) {
    return <div className="px-3 py-1.5 text-label text-[var(--text-muted)]">Loading preview…</div>;
  }
  if (lines.length === 0) {
    return <div className="px-3 py-1.5 text-label text-[var(--text-muted)]">No line-level changes to preview.</div>;
  }
  return <GitDiffPreview lines={lines} path={path} layout={layout} wrap={wrap} />;
}

function GitDiffPreview({
  lines,
  path,
  layout,
  wrap,
  comments,
  onAddComment,
  onRemoveComment,
}: {
  lines: GitDiffLine[];
  path?: string | null;
  layout?: DiffLayout;
  wrap?: boolean;
  comments?: DiffRowComment[];
  onAddComment?: (anchor: DiffCommentAnchor, body: string) => void;
  onRemoveComment?: (id: string) => void;
}) {
  // Shared renderer: real file line numbers, separated +/- marker, syntax and
  // word-level highlighting — the same body the chat diff cards render.
  return (
    <DiffRowsView
      lines={lines}
      dataTag="live-diff"
      path={path}
      layout={layout}
      wrap={wrap}
      comments={comments}
      onAddComment={onAddComment}
      onRemoveComment={onRemoveComment}
    />
  );
}
