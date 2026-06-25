import {
  Activity,
  AlertTriangle,
  CheckCircle2,
  Circle,
  Clock,
  Code2,
  Diff,
  Eye,
  FileText,
  Radio,
  Sparkles,
  Terminal,
  UserRound,
  type LucideIcon,
} from "lucide-react";
import { useEffect, useMemo, useRef, useState, type ReactElement, type ReactNode } from "react";
import { listenExecutionEvents, type ExecutionEvent } from "../ipc/executionStream";
import type { TaskBoardTask, TaskStatus } from "../ipc/taskBoard";
import { ensureTaskBoardSubscription, useTaskBoardStore } from "../stores/taskBoardStore";
import { BrowserViewportPanel } from "./BrowserViewportPanel";
import { useCodeModeStore, type ObservedFileRead } from "../stores/codeModeStore";
import { diffScopeLabel, type DiffScope } from "../lib/workspaceTreeModel";
import { codeModeGetWorkspaceRoot, type PendingDiff, type WorkspaceFileContent, type WorkspaceGitDiff } from "../ipc/codeMode";
import { buildLiveDiffRenderState } from "../lib/liveDiffModel";
import type { GitDiffLine, GitDiffLineType } from "../lib/gitDiffModel";
import { useTransitionLifecycle } from "../diagnostics/transitionInstrumentation";
import { CodeBlock } from "./ui/CodeBlock";

type ViewportTabId = "live_diff" | "status" | "code" | "terminal" | "browser" | "reasoning";
type ObservationRecord = Record<string, unknown>;

const BASE_TABS = [
  { id: "status", label: "STATUS", icon: Activity },
  { id: "code", label: "CODE", icon: Code2 },
  { id: "terminal", label: "TERMINAL", icon: Terminal },
  { id: "browser", label: "BROWSER", icon: Eye },
  { id: "reasoning", label: "REASONING", icon: Sparkles },
] as const satisfies Array<{ id: ViewportTabId; label: string; icon: LucideIcon }>;

const CODE_TABS = [
  { id: "live_diff", label: "Live Diff", icon: Diff },
  { id: "code", label: "Code", icon: Code2 },
  { id: "terminal", label: "Terminal", icon: Terminal },
  { id: "browser", label: "Browser", icon: Eye },
  { id: "reasoning", label: "Reasoning", icon: Sparkles },
] as const satisfies Array<{ id: ViewportTabId; label: string; icon: LucideIcon }>;

const EMPTY_ACTIVITY: Record<ViewportTabId, boolean> = {
  live_diff: false,
  status: false,
  code: false,
  terminal: false,
  browser: false,
  reasoning: false,
};

const STATUS_META: Record<TaskStatus, { label: string; icon: LucideIcon; color: string }> = {
  queued: { label: "Pending", icon: Clock, color: "var(--text-muted)" },
  active: { label: "Active", icon: Radio, color: "var(--accent-cyan)" },
  delegated: { label: "Delegated", icon: UserRound, color: "var(--accent-blue)" },
  needs_planning_review: { label: "Pending Agent Review", icon: Clock, color: "var(--status-amber)" },
  pending_agent_review: { label: "Pending Agent Review", icon: Clock, color: "var(--status-amber)" },
  failed_pending_review: { label: "Pending User Review", icon: AlertTriangle, color: "var(--status-amber)" },
  pending_user_review: { label: "Pending User Review", icon: Clock, color: "var(--accent-gold)" },
  blocked_pending_external_read_grant: { label: "Awaiting Grant", icon: Clock, color: "var(--status-amber)" },
  completed: { label: "Completed", icon: CheckCircle2, color: "var(--status-green)" },
  failed: { label: "Failed/Cancelled", icon: AlertTriangle, color: "var(--status-red)" },
  cancelled: { label: "Failed/Cancelled", icon: Circle, color: "var(--status-red)" },
};

const LIVE_STATUSES = new Set<TaskStatus>(["queued", "active", "delegated", "needs_planning_review"]);

let codeViewportHydrationInFlightRoot: string | null | undefined;
let codeViewportLastHydratedRoot: string | null | undefined;

function useCodeViewportWorkspaceHydration(enabled: boolean) {
  const workspaceRoot = useCodeModeStore((state) => state.workspaceRoot);
  const workspaceTree = useCodeModeStore((state) => state.tree);
  const loadWorkspace = useCodeModeStore((state) => state.loadWorkspace);

  useEffect(() => {
    if (!enabled) return;
    let cancelled = false;

    void (async () => {
      try {
        const rootState = await codeModeGetWorkspaceRoot();
        if (cancelled) return;

        const resolvedRoot = rootState.root ?? null;
        const current = useCodeModeStore.getState();
        if (resolvedRoot) {
          if (current.workspaceRoot === resolvedRoot && (current.tree || current.loading)) return;
          if (codeViewportHydrationInFlightRoot === resolvedRoot) return;
          if (codeViewportLastHydratedRoot === resolvedRoot && workspaceRoot === resolvedRoot && workspaceTree) return;
        } else if (!current.workspaceRoot && !current.tree) {
          return;
        }

        codeViewportHydrationInFlightRoot = resolvedRoot;
        await loadWorkspace(resolvedRoot);
        if (!cancelled) codeViewportLastHydratedRoot = resolvedRoot;
      } catch (error) {
        console.warn("[code-viewport] workspace hydration failed", error);
      } finally {
        codeViewportHydrationInFlightRoot = undefined;
      }
    })();

    return () => {
      cancelled = true;
    };
  }, [enabled, loadWorkspace, workspaceRoot, workspaceTree]);
}


function taskKey(task: TaskBoardTask) {
  return task.taskId || task.id;
}

function isRecord(value: unknown): value is ObservationRecord {
  return Boolean(value && typeof value === "object" && !Array.isArray(value));
}

function asRecords(values: unknown[] | undefined): ObservationRecord[] {
  return (values ?? []).filter(isRecord);
}

function obsType(observation: ObservationRecord): string {
  return String(observation.type ?? observation.eventType ?? "");
}

function obsString(observation: ObservationRecord, key: string): string {
  const value = observation[key];
  return typeof value === "string" ? value : "";
}

function obsNumber(observation: ObservationRecord, key: string): number | null {
  const value = observation[key];
  return typeof value === "number" && Number.isFinite(value) ? value : null;
}

function obsExitCode(observation: ObservationRecord): number | null {
  return obsNumber(observation, "exitCode") ?? obsNumber(observation, "status");
}

function nestedRecord(observation: ObservationRecord, key: string): ObservationRecord {
  const value = observation[key];
  return isRecord(value) ? value : {};
}

function nestedArray(observation: ObservationRecord, key: string): string[] {
  const value = observation[key];
  return Array.isArray(value) ? value.map((entry) => String(entry)) : [];
}

function observationBelongsToTask(event: ExecutionEvent, taskId: string) {
  const eventTaskId = String(event.taskId ?? event.task_id ?? event.id ?? "");
  return !eventTaskId || eventTaskId === taskId;
}

function eventTab(event: ExecutionEvent): ViewportTabId {
  const type = String(event.type ?? "").toLowerCase();
  if (type.includes("browser") || type.includes("debug")) return "browser";
  if (type.includes("command") || type.includes("terminal") || type.includes("tool")) return "terminal";
  if (type.includes("reason")) return "reasoning";
  if (type.includes("diff")) return "live_diff";
  if (type.includes("code") || type.includes("file")) return "code";
  return "status";
}

function observationTab(observation: ObservationRecord): ViewportTabId {
  const type = obsType(observation);
  if (type === "browserAction") return "browser";
  if (type === "commandRan" || type === "toolExecuted") return "terminal";
  if (type === "reasoningStep") return "reasoning";
  if (type === "codeActivity") return "code";
  return "status";
}

function isLiveTask(task: TaskBoardTask | null): boolean {
  return Boolean(task && LIVE_STATUSES.has(task.status));
}

function latestStatus(observations: ObservationRecord[]) {
  return [...observations].reverse().find((observation) => obsType(observation) === "statusUpdate") ?? {};
}

function contentText(observation: ObservationRecord): string {
  return String(observation.content ?? observation.summary ?? observation.plainStatus ?? observation.command ?? "");
}

function languageFromPath(path: string | null): string {
  const ext = path?.split(".").pop()?.toLowerCase();
  if (!ext) return "text";
  const map: Record<string, string> = {
    css: "css",
    html: "html",
    js: "javascript",
    jsx: "jsx",
    json: "json",
    md: "markdown",
    py: "python",
    rs: "rust",
    ts: "typescript",
    tsx: "tsx",
    yml: "yaml",
    yaml: "yaml",
  };
  return map[ext] ?? "text";
}

function countByType(observations: ObservationRecord[], type: string) {
  return observations.filter((observation) => obsType(observation) === type).length;
}

export function AgentViewportPanel({
  panelId,
  mode,
  rightOffset,
  PanelChrome,
}: {
  panelId: "agentViewport" | "codeViewport";
  mode: "docked" | "detached";
  rightOffset?: number;
  PanelChrome: (props: {
    panelId: "agentViewport" | "codeViewport";
    mode: "docked" | "detached";
    rightOffset?: number;
    children: ReactNode;
  }) => ReactElement;
}) {
  useTransitionLifecycle("AgentViewportPanel", { mode });
  const initialTaskId = useMemo(() => new URLSearchParams(window.location.search).get("taskId") ?? "", []);
  // Viewport identity is fixed by panel id, not by interaction mode: the Code
  // Viewport always renders the live-diff/code experience and the Agentic
  // Viewport always renders the task-centric experience.
  const isCodeViewport = panelId === "codeViewport";
  const [selectedTaskId, setSelectedTaskId] = useState(initialTaskId);
  const [activeTab, setActiveTabState] = useState<ViewportTabId>(() => (isCodeViewport ? "live_diff" : "status"));
  const [activityByTab, setActivityByTab] = useState<Record<ViewportTabId, boolean>>(EMPTY_ACTIVITY);
  const activitySeedRef = useRef("");
  const liveRef = useRef({ activeTab: "status" as ViewportTabId, selectedTaskId: "", live: false });
  const tasks = useTaskBoardStore((state) => state.tasks);
  const observationsByTask = useTaskBoardStore((state) => state.observationsByTask);
  const loadSnapshot = useTaskBoardStore((state) => state.loadSnapshot);
  const loadObservations = useTaskBoardStore((state) => state.loadObservations);
  const codePendingDiffs = useCodeModeStore((state) => state.pendingDiffs);
  const codeActiveFilePath = useCodeModeStore((state) => state.activeFilePath);
  const codeActiveFileContent = useCodeModeStore((state) => state.activeFileContent);
  const codeActiveFilePreview = useCodeModeStore((state) => state.activeFilePreview);
  const codeActiveFileObservation = useCodeModeStore((state) => state.activeFileObservation);
  const acceptAllCodeDiffs = useCodeModeStore((state) => state.acceptAllDiffs);
  const diffScope = useCodeModeStore((state) => state.diffScope);
  const setDiffScope = useCodeModeStore((state) => state.setDiffScope);
  const gitDiff = useCodeModeStore((state) => state.gitDiff);
  const gitDiffLoading = useCodeModeStore((state) => state.gitDiffLoading);
  const gitDiffError = useCodeModeStore((state) => state.gitDiffError);
  const loadGitDiff = useCodeModeStore((state) => state.loadGitDiff);
  const codeWorkspaceRoot = useCodeModeStore((state) => state.workspaceRoot);
  const tabs = isCodeViewport ? CODE_TABS : BASE_TABS;

  useCodeViewportWorkspaceHydration(isCodeViewport);

  const selectedTask = useMemo(
    () => tasks.find((task) => taskKey(task) === selectedTaskId) ?? null,
    [selectedTaskId, tasks],
  );
  const selectedTaskKey = selectedTask ? taskKey(selectedTask) : selectedTaskId;
  const observations = useMemo(
    () => asRecords(observationsByTask[selectedTaskKey]),
    [observationsByTask, selectedTaskKey],
  );
  const live = isLiveTask(selectedTask);
  const historical = Boolean(selectedTask && !live);

  useEffect(() => {
    ensureTaskBoardSubscription();
    void loadSnapshot().catch(() => undefined);
  }, [loadSnapshot]);

  useEffect(() => {
    if (tasks.length === 0) return;
    if (selectedTask) return;
    const preferred = tasks.find((task) => task.status === "active") ?? tasks[0];
    setSelectedTaskId(taskKey(preferred));
  }, [selectedTask, tasks]);

  useEffect(() => {
    if (!selectedTaskKey) return;
    void loadObservations(selectedTaskKey).catch(() => undefined);
  }, [loadObservations, selectedTaskKey]);

  useEffect(() => {
    liveRef.current = { activeTab, selectedTaskId: selectedTaskKey, live };
  }, [activeTab, live, selectedTaskKey]);

  useEffect(() => {
    if (isCodeViewport && activeTab === "status") {
      setActiveTabState("live_diff");
    }
    if (!isCodeViewport && activeTab === "live_diff") {
      setActiveTabState("status");
    }
  }, [activeTab, codePendingDiffs.length, isCodeViewport]);

  useEffect(() => {
    if (!isCodeViewport || !codeWorkspaceRoot) return;
    void loadGitDiff(diffScope);
  }, [codeWorkspaceRoot, diffScope, isCodeViewport, loadGitDiff]);

  useEffect(() => {
    let disposed = false;
    let unlisten: (() => void) | undefined;
    void listenExecutionEvents((event) => {
      const tab = eventTab(event);
      const current = liveRef.current;
      if (tab !== current.activeTab) {
        setActivityByTab((state) => ({ ...state, [tab]: true }));
      }
      if (current.live && current.selectedTaskId && observationBelongsToTask(event, current.selectedTaskId)) {
        void useTaskBoardStore.getState().loadObservations(current.selectedTaskId);
      }
    })
      .then((nextUnlisten) => {
        if (disposed) nextUnlisten();
        else unlisten = nextUnlisten;
      })
      .catch(() => undefined);
    return () => {
      disposed = true;
      unlisten?.();
    };
  }, []);

  useEffect(() => {
    const key = `${selectedTaskKey}:${observations.length}`;
    if (!selectedTaskKey || key === activitySeedRef.current) return;
    activitySeedRef.current = key;
    const seeded = observations.reduce<Record<ViewportTabId, boolean>>(
      (state, observation) => {
        const tab = observationTab(observation);
        return { ...state, [tab]: tab !== activeTab };
      },
      { ...EMPTY_ACTIVITY },
    );
    setActivityByTab(seeded);
  }, [activeTab, observations, selectedTaskKey]);

  function setActiveTab(tab: ViewportTabId) {
    setActiveTabState(tab);
    setActivityByTab((state) => ({ ...state, [tab]: false }));
  }

  const statusObservation = latestStatus(observations);
  const codeObservations = observations.filter((observation) => obsType(observation) === "codeActivity");
  const terminalObservations = observations.filter((observation) => obsType(observation) === "commandRan" && obsString(observation, "origin") === "agent");
  const browserObservations = observations.filter((observation) => obsType(observation) === "browserAction");
  const reasoningObservations = observations.filter((observation) => obsType(observation) === "reasoningStep");
  const selectorLabels = new Set(tasks.map((task) => STATUS_META[task.status]?.label).filter(Boolean));
  const activeFileDiff = codePendingDiffs.find((diff) => diff.path === codeActiveFilePath) ?? null;
  const agentIdle = !isCodeViewport && !selectedTask;

  return (
    <PanelChrome panelId={panelId} mode={mode} rightOffset={rightOffset}>
      <section
        data-agent-viewport-panel="true"
        data-task-centric="true"
        data-agent-tabs="false"
        data-tauri-listen="execution-event"
        data-all-tabs-listen="true"
        data-live-source="execution-event"
        data-historical-source="task-observations"
        data-code-dweller-tabs={isCodeViewport}
        data-code-active-file={codeActiveFilePath ?? ""}
        data-code-pending-count={codePendingDiffs.length}
        data-selected-task={selectedTaskKey}
        data-live-updating={live}
        data-observation-count={observations.length}
        className="flex min-h-0 flex-1 flex-col overflow-hidden"
      >
        <div className={`flex h-11 shrink-0 items-center border-b border-[var(--glass-border)] px-3 ${isCodeViewport ? "gap-0.5" : "gap-1"}`}>
          {tabs.map(({ id, label, icon: Icon }) => (
            <button
              key={id}
              type="button"
              data-viewport-tab={id}
              data-tab-active={activeTab === id}
              data-tab-has-activity={activityByTab[id]}
              onClick={() => setActiveTab(id)}
              title={label}
              className={`relative flex h-8 min-w-0 shrink-0 items-center gap-1.5 border-b-2 transition ${
                isCodeViewport
                  ? "gap-1 px-1.5 text-[10.5px] font-semibold tracking-normal"
                  : "mono px-2 text-[9.5px] font-semibold uppercase tracking-[0.7px]"
              } ${
                activeTab === id
                  ? "border-[var(--accent-cyan)] text-[var(--accent-cyan)]"
                  : "border-transparent text-[var(--text-secondary)] hover:text-[var(--text-primary)]"
              }`}
            >
              <Icon size={11} />
              <span className="truncate">{label}</span>
              {id === "live_diff" && codePendingDiffs.length > 0 && (
                <span className="mono rounded-[4px] bg-[rgba(77,184,200,0.12)] px-1 py-0.5 text-[8px] tracking-[0.2px] text-[var(--accent-cyan)]">
                  +{codePendingDiffs.reduce((sum, diff) => sum + diff.added, 0)} -{codePendingDiffs.reduce((sum, diff) => sum + diff.removed, 0)}
                </span>
              )}
              {activityByTab[id] && (
                <span
                  data-tab-activity-indicator={id}
                  className="absolute right-0.5 top-1 h-1.5 w-1.5 rounded-full bg-[var(--status-amber)] shadow-[0_0_8px_var(--status-amber)]"
                />
              )}
            </button>
          ))}
          {isCodeViewport && activeTab === "live_diff" && (
            <button
              type="button"
              data-code-mode-accept-all="true"
              disabled={codePendingDiffs.length === 0}
              onClick={() => void acceptAllCodeDiffs()}
              className="mono ml-auto h-6 min-w-[68px] whitespace-nowrap rounded-[7px] border border-[rgba(201,168,76,0.32)] bg-[rgba(201,168,76,0.08)] px-2 text-[9px] font-semibold uppercase tracking-[0.3px] text-[var(--accent-gold)] transition hover:border-[rgba(201,168,76,0.52)] disabled:cursor-not-allowed disabled:opacity-45"
            >
              Accept all
            </button>
          )}
        </div>
        <div className="min-h-0 flex-1 overflow-hidden">
          {activeTab === "live_diff" && (
            <LiveDiffTab
              pendingDiffs={codePendingDiffs}
              scope={diffScope}
              gitDiff={gitDiff}
              gitDiffLoading={gitDiffLoading}
              gitDiffError={gitDiffError}
              onClearScope={() => setDiffScope(null)}
            />
          )}
          {agentIdle ? (
            <AgentViewportIdleState>
              <StatusTab
                task={selectedTask}
                observations={observations}
                statusObservation={statusObservation}
                live={live}
                historical={historical}
              />
            </AgentViewportIdleState>
          ) : activeTab === "status" && (
            <StatusTab
              task={selectedTask}
              observations={observations}
              statusObservation={statusObservation}
              live={live}
              historical={historical}
            />
          )}
          {activeTab === "code" &&
            (isCodeViewport ? (
              <WorkspaceCodeTab
                path={codeActiveFilePath}
                content={codeActiveFileContent}
                preview={codeActiveFilePreview}
                observation={codeActiveFileObservation}
                diff={activeFileDiff}
              />
            ) : (
              <CodeTab observations={codeObservations} live={live} historical={historical} />
            ))}
          {activeTab === "terminal" && <TerminalTab observations={terminalObservations} live={live} historical={historical} />}
          {activeTab === "browser" && (
            <BrowserTab observations={browserObservations} live={live} historical={historical} />
          )}
          {activeTab === "reasoning" && (
            <ReasoningTab observations={reasoningObservations} live={live} historical={historical} />
          )}
        </div>
        {!isCodeViewport && (
          <div
            data-viewport-task-selector="true"
            data-selector-secondary-labels={selectorLabels.size > 0}
            className="shrink-0 border-t border-[var(--glass-border)] bg-[rgba(8,14,24,0.52)] px-3 py-2"
          >
            <div className="mono mb-1.5 flex items-center justify-between text-[9px] font-semibold uppercase tracking-[1.3px] text-[var(--text-muted)]">
              <span>Task selector</span>
              <span data-task-selector-count={tasks.length}>{tasks.length} tasks</span>
            </div>
            <div className="flex max-h-[116px] flex-col gap-1 overflow-auto">
              {tasks.length === 0 ? (
                <div className="mono rounded-[7px] border border-[var(--glass-border)] bg-[rgba(20,34,54,0.38)] px-2.5 py-2 text-[10px] text-[var(--text-muted)]">
                  No task observations loaded
                </div>
              ) : (
                tasks.map((task) => {
                  const key = taskKey(task);
                  const meta = STATUS_META[task.status];
                  const Icon = meta.icon;
                  return (
                    <button
                      key={key}
                      type="button"
                      data-viewport-task-option={key}
                      data-task-status={task.status}
                      data-task-secondary-label={meta.label}
                      data-task-active={key === selectedTaskKey}
                      onClick={() => setSelectedTaskId(key)}
                      className={`grid grid-cols-[14px_minmax(0,1fr)_auto] items-center gap-2 rounded-[7px] border px-2 py-1.5 text-left transition ${
                        key === selectedTaskKey
                          ? "border-[rgba(77,184,200,0.42)] bg-[rgba(77,184,200,0.1)]"
                          : "border-[var(--glass-border)] bg-[rgba(20,34,54,0.32)] hover:border-[var(--glass-border-hi)]"
                      }`}
                    >
                      <Icon size={12} style={{ color: meta.color }} />
                      <span className="min-w-0">
                        <span className="block truncate text-[11px] font-semibold text-[var(--text-primary)]">
                          {task.description}
                        </span>
                        <span className="mono block truncate text-[9px] uppercase tracking-[0.7px]" style={{ color: meta.color }}>
                          {meta.label}
                        </span>
                      </span>
                      <span className="mono max-w-[96px] truncate text-[9px] text-[var(--text-muted)]">{task.assignedAgent ?? "unassigned"}</span>
                    </button>
                  );
                })
              )}
            </div>
          </div>
        )}
      </section>
    </PanelChrome>
  );
}

function LiveDiffTab({
  pendingDiffs,
  scope,
  gitDiff,
  gitDiffLoading,
  gitDiffError,
  onClearScope,
}: {
  pendingDiffs: PendingDiff[];
  scope: DiffScope;
  gitDiff: WorkspaceGitDiff | null;
  gitDiffLoading: boolean;
  gitDiffError: string | null;
  onClearScope: () => void;
}) {
  // Scope follows the Project Root tree selection: a file shows only its own
  // diff, a folder shows the combined diffs of changed files beneath it.
  const renderState = buildLiveDiffRenderState({
    pendingDiffs,
    scope,
    gitDiff,
    gitDiffLoading,
    gitDiffError,
  });
  const pendingCount = renderState.kind === "pending" ? renderState.scopedDiffs.length : 0;
  const gitLineCount = renderState.kind === "git" ? renderState.lines.length : 0;
  return (
    <div
      data-viewport-live-diff-tab="true"
      data-pending-count={pendingCount}
      data-git-diff-state={renderState.kind}
      data-git-diff-lines={gitLineCount}
      data-diff-scope={scope ? scope.path : ""}
      data-diff-scope-kind={scope ? scope.kind : "all"}
      className="mono h-full overflow-auto py-1.5 text-[10.5px] leading-[1.65]"
    >
      {scope && (
        <div className="flex items-center gap-2 px-3 pb-1.5 text-[9px] uppercase tracking-[0.8px] text-[var(--text-muted)]">
          <span className="min-w-0 flex-1 truncate">Showing changes in {diffScopeLabel(scope)}</span>
          <button
            type="button"
            data-diff-scope-clear="true"
            onClick={onClearScope}
            className="shrink-0 rounded-[5px] border border-[var(--glass-border)] px-1.5 py-0.5 text-[8.5px] uppercase tracking-[0.5px] text-[var(--text-secondary)] transition hover:text-[var(--accent-cyan)]"
          >
            Show all
          </button>
        </div>
      )}
      {renderState.kind === "pending" ? (
        renderState.scopedDiffs.map((diff, index) => (
          <div
            key={diff.path}
            data-live-diff-pending-file={diff.path}
            className={index > 0 ? "border-t border-[var(--glass-border)] pt-1.5" : undefined}
          >
            <div className="flex items-center gap-2 px-3 py-1 text-[9px] uppercase tracking-[0.8px] text-[var(--text-muted)]">
              <Diff size={10} className="text-[var(--accent-gold)]" />
              <span className="min-w-0 flex-1 truncate">{diff.path}</span>
              <span className="text-[var(--status-green)]">+{diff.added}</span>
              <span className="text-[var(--status-red)]">-{diff.removed}</span>
            </div>
            <DiffPreview diff={diff} />
          </div>
        ))
      ) : renderState.kind === "git" ? (
        <div data-live-diff-git-body="true">
          <div className="flex items-center gap-2 px-3 py-1 text-[9px] uppercase tracking-[0.8px] text-[var(--text-muted)]">
            <Diff size={10} className="text-[var(--accent-cyan)]" />
            <span className="min-w-0 flex-1 truncate">Git working tree · {renderState.scopeLabel}</span>
          </div>
          <GitDiffPreview lines={renderState.lines} />
        </div>
      ) : (
        <div className="px-3 py-2">
          <EmptyLine>{renderState.message}</EmptyLine>
        </div>
      )}
    </div>
  );
}

function GitDiffPreview({ lines }: { lines: GitDiffLine[] }) {
  return (
    <div className="min-w-full overflow-x-auto py-1">
      {lines.map((line, index) => (
        <div
          key={`${index}-${line.text}`}
          data-git-diff-line-type={line.type}
          className={`grid w-max min-w-full grid-cols-[42px_max-content] px-0 pr-3 ${gitDiffLineClass(line.type)}`}
        >
          <span className="select-none pr-2 text-right text-[var(--text-muted)] opacity-65">
            {line.type === "meta" || line.type === "hunk" ? "" : index + 1}
          </span>
          <span className="whitespace-pre">{line.text}</span>
        </div>
      ))}
    </div>
  );
}

function gitDiffLineClass(type: GitDiffLineType): string {
  if (type === "add") return "bg-[rgba(61,186,110,0.1)] text-[rgba(155,220,182,0.9)]";
  if (type === "rem") return "bg-[rgba(217,85,85,0.1)] text-[rgba(232,165,165,0.9)]";
  if (type === "hunk") return "bg-[rgba(77,184,200,0.08)] text-[var(--accent-cyan)]";
  if (type === "meta") return "text-[var(--text-muted)]";
  return "text-[var(--text-secondary)]";
}

function WorkspaceCodeTab({
  path,
  content,
  preview,
  observation,
  diff,
}: {
  path: string | null;
  content: string;
  preview: WorkspaceFileContent | null;
  observation: ObservedFileRead | null;
  diff?: PendingDiff | null;
}) {
  const previewTooLarge = Boolean(preview?.tooLarge);
  const observedRange = observation
    ? observation.startLine && observation.endLine
      ? `lines ${observation.startLine}-${observation.endLine}`
      : "observed file slice"
    : null;
  return (
    <div
      data-viewport-code-tab="true"
      data-code-mode-file={path ?? ""}
      data-read-only="true"
      aria-readonly="true"
      className="flex h-full flex-col overflow-hidden bg-[rgba(3,7,13,0.7)]"
    >
      <div className="sticky top-0 z-10 mono flex h-9 shrink-0 items-center gap-2 border-b border-[var(--glass-border)] bg-[rgba(8,14,24,0.86)] px-3 text-[10px] text-[var(--text-secondary)] backdrop-blur-[18px]">
        <FileText size={12} className="text-[var(--accent-cyan)]" />
        <span className="min-w-0 flex-1 truncate">{path ?? "No file selected"}</span>
        {observation && (
          <span
            data-code-observed-read="true"
            className="min-w-0 max-w-[46%] truncate rounded-[var(--r-sm)] border border-[rgba(77,184,200,0.24)] px-1.5 py-px text-[var(--font-label)] text-[var(--accent-cyan)]"
            title={`${observation.toolName}${observedRange ? ` · ${observedRange}` : ""}`}
          >
            {observation.toolName} · {observedRange}
          </span>
        )}
        {diff && (
          <span className="rounded-[var(--r-sm)] border border-[rgba(77,184,200,0.24)] px-1.5 py-px text-[var(--font-label)] text-[var(--accent-cyan)]">
            +{diff.added} -{diff.removed}
          </span>
        )}
        <span className="rounded-[var(--r-sm)] border border-[var(--glass-border)] px-1.5 py-px text-[var(--font-label)] uppercase text-[var(--text-muted)]">READ ONLY</span>
      </div>
      <div className="min-h-0 flex-1 overflow-auto p-3">
        {previewTooLarge ? (
          <div
            data-code-preview-too-large="true"
            data-code-preview-size={preview?.sizeBytes ?? 0}
            data-code-preview-limit={preview?.limitBytes ?? 0}
            className="mono rounded-[8px] border border-[rgba(201,168,76,0.26)] bg-[rgba(201,168,76,0.08)] p-3 text-[10.5px] leading-[1.6] text-[var(--accent-gold)]"
          >
            <div className="mb-1 font-semibold uppercase tracking-[0.8px]">File too large for full preview</div>
            <div className="text-[var(--text-secondary)]">
              {preview?.message ?? "The Code pane only shows content the agent actually read for large files."}
            </div>
          </div>
        ) : (
          <CodeBlock code={content || "No source loaded"} language={languageFromPath(path)} showLineNumbers />
        )}
      </div>
    </div>
  );
}

function DiffPreview({ diff }: { diff: PendingDiff }) {
  const rows = buildDiffRows(diff);
  return (
    <div className="min-w-full overflow-x-auto py-1">
      {rows.map((row) => (
        <div
          key={row.key}
          data-diff-row-type={row.type}
          className={`grid w-max min-w-full grid-cols-[42px_16px_max-content] px-0 pr-3 ${
            row.type === "add"
              ? "bg-[rgba(61,186,110,0.1)] text-[rgba(155,220,182,0.9)]"
              : row.type === "rem"
                ? "bg-[rgba(217,85,85,0.1)] text-[rgba(232,165,165,0.9)]"
                : "text-[var(--text-secondary)]"
          }`}
        >
          <span className="select-none pr-2 text-right text-[var(--text-muted)] opacity-65">
            {row.lineNumber}
          </span>
          <span
            className={`select-none ${
              row.type === "add"
                ? "text-[var(--status-green)]"
                : row.type === "rem"
                  ? "text-[var(--status-red)]"
                  : "text-[var(--text-muted)]"
            }`}
          >
            {row.prefix}
          </span>
          <span className="whitespace-pre">{row.code}</span>
        </div>
      ))}
    </div>
  );
}

function AgentViewportIdleState({ children }: { children: ReactNode }) {
  return (
    <div data-agent-viewport-idle="true" className="flex h-full min-h-0 flex-col items-center justify-center gap-3 p-4">
      <div className="flex flex-col items-center gap-2 text-center">
        <span className="h-2.5 w-2.5 rounded-full bg-[var(--accent-blue)] shadow-[0_0_16px_rgba(58,123,213,0.5)]" />
        <div className="mono text-[var(--font-label)] font-semibold uppercase tracking-[1.2px] text-[var(--accent-blue)]">
          IDLE — no bound task
        </div>
        <div className="max-w-[300px] text-[var(--font-ui)] leading-[1.5] text-[var(--text-secondary)]">
          Start or select a task to bind the Agentic Viewport to live execution state.
        </div>
      </div>
      <details className="w-full max-w-[420px] rounded-[var(--r-md)] border border-[var(--glass-border)] bg-[rgba(8,14,24,0.34)] p-2">
        <summary className="mono cursor-pointer text-[var(--font-label)] font-semibold uppercase tracking-[0.8px] text-[var(--text-muted)]">
          Show raw status
        </summary>
        <div className="mt-2 h-[240px] overflow-hidden rounded-[var(--r-sm)] border border-[var(--glass-border)]">
          {children}
        </div>
      </details>
    </div>
  );
}

type DiffRow = {
  key: string;
  type: "ctx" | "rem" | "add";
  lineNumber: number;
  prefix: " " | "-" | "+";
  code: string;
};

function splitDiffContent(content: string) {
  const lines = content.split(/\r?\n/);
  return lines.filter((line, index) => line || index < lines.length - 1);
}

function buildDiffRows(diff: PendingDiff): DiffRow[] {
  if (diff.previewRows?.length) {
    return diff.previewRows.map((row, index) => ({
      key: `preview-${index}`,
      type: row.type,
      lineNumber: row.n,
      prefix: row.type === "add" ? "+" : row.type === "rem" ? "-" : " ",
      code: row.code,
    }));
  }

  const oldLines = splitDiffContent(diff.oldContent);
  const newLines = splitDiffContent(diff.newContent);
  const matrix = Array.from({ length: oldLines.length + 1 }, () => Array<number>(newLines.length + 1).fill(0));

  for (let oldIndex = oldLines.length - 1; oldIndex >= 0; oldIndex -= 1) {
    for (let newIndex = newLines.length - 1; newIndex >= 0; newIndex -= 1) {
      matrix[oldIndex][newIndex] =
        oldLines[oldIndex] === newLines[newIndex]
          ? matrix[oldIndex + 1][newIndex + 1] + 1
          : Math.max(matrix[oldIndex + 1][newIndex], matrix[oldIndex][newIndex + 1]);
    }
  }

  const rows: DiffRow[] = [];
  let oldIndex = 0;
  let newIndex = 0;
  let oldLineNumber = 1;
  let newLineNumber = 1;

  while (oldIndex < oldLines.length || newIndex < newLines.length) {
    if (oldIndex < oldLines.length && newIndex < newLines.length && oldLines[oldIndex] === newLines[newIndex]) {
      rows.push({
        key: `ctx-${oldIndex}-${newIndex}`,
        type: "ctx",
        lineNumber: newLineNumber,
        prefix: " ",
        code: oldLines[oldIndex],
      });
      oldIndex += 1;
      newIndex += 1;
      oldLineNumber += 1;
      newLineNumber += 1;
    } else if (
      newIndex < newLines.length &&
      (oldIndex === oldLines.length || matrix[oldIndex][newIndex + 1] >= matrix[oldIndex + 1][newIndex])
    ) {
      rows.push({
        key: `add-${newIndex}-${rows.length}`,
        type: "add",
        lineNumber: newLineNumber,
        prefix: "+",
        code: newLines[newIndex],
      });
      newIndex += 1;
      newLineNumber += 1;
    } else if (oldIndex < oldLines.length) {
      rows.push({
        key: `rem-${oldIndex}-${rows.length}`,
        type: "rem",
        lineNumber: oldLineNumber,
        prefix: "-",
        code: oldLines[oldIndex],
      });
      oldIndex += 1;
      oldLineNumber += 1;
    }
  }

  return rows;
}

function StatusTab({
  task,
  observations,
  statusObservation,
  live,
  historical,
}: {
  task: TaskBoardTask | null;
  observations: ObservationRecord[];
  statusObservation: ObservationRecord;
  live: boolean;
  historical: boolean;
}) {
  const tokens = nestedRecord(statusObservation, "tokens");
  const memory = nestedRecord(statusObservation, "memory");
  const toolHistory = observations.filter((observation) =>
    ["commandRan", "toolExecuted", "browserAction"].includes(obsType(observation)),
  );
  return (
    <div
      data-viewport-status-tab="true"
      data-status-live={live && observations.length > 0}
      data-status-historical={historical && observations.length > 0}
      className="grid h-full grid-rows-[auto_1fr] overflow-hidden"
    >
      <div className="grid grid-cols-2 gap-2 border-b border-[var(--glass-border)] p-3">
        <DataPanel title="Identity">
          <DataRow label="Agent" value={task?.assignedAgent ?? obsString(statusObservation, "agentName") ?? "unassigned"} />
          <DataRow label="Persona" value={obsString(statusObservation, "soul") || "none"} />
          <DataRow label="Mode" value={obsString(statusObservation, "mode") || task?.taskType || "task"} />
        </DataPanel>
        <DataPanel title="Bound task">
          <DataRow label="Task" value={task?.description ?? "No task selected"} />
          <DataRow label="Status" value={task ? STATUS_META[task.status].label : "unknown"} />
          <DataRow label="Source" value={task?.source ?? "none"} />
        </DataPanel>
      </div>
      <div className="grid min-h-0 grid-cols-2 gap-2 overflow-auto p-3">
        <DataPanel title="Tool history">
          <div data-status-tool-history="true" className="flex flex-col gap-1.5">
            {toolHistory.length === 0 ? (
              <EmptyLine>No tool observations</EmptyLine>
            ) : (
              toolHistory.map((observation, index) => (
                <div key={`${obsType(observation)}-${index}`} className="rounded-[7px] border border-[var(--glass-border)] bg-[rgba(8,14,24,0.36)] px-2 py-1.5">
                  <div className="mono text-[9px] font-semibold uppercase tracking-[0.8px] text-[var(--accent-cyan)]">
                    {obsType(observation)}
                  </div>
                  <div className="truncate text-[11px] text-[var(--text-secondary)]">{contentText(observation) || "recorded"}</div>
                </div>
              ))
            )}
          </div>
        </DataPanel>
        <DataPanel title="Token usage">
          <DataRow label="Used" value={String(tokens.used ?? "0")} />
          <DataRow label="Remaining" value={String(tokens.remaining ?? "0")} />
          <DataRow label="Frontier" value={String(tokens.frontierCost ?? "$0.00")} />
        </DataPanel>
        <DataPanel title="Memory">
          <DataRow label="Knowledge graph read" value={String(memory.lastKgRead ?? "none")} />
          <DataRow label="Knowledge graph write" value={String(memory.lastKgWrite ?? "none")} />
          <DataRow label="Skill" value={String(memory.lastSkillAccess ?? "none")} />
          <DataRow label="Nodes" value={String(memory.nodeCount ?? countByType(observations, "memoryActivity"))} />
        </DataPanel>
        <DataPanel title="Observation record">
          <DataRow label="Live feed" value={live ? "subscribed" : "paused"} />
          <DataRow label="Historical" value={historical ? "loaded" : "available"} />
          <DataRow label="Count" value={String(observations.length)} />
        </DataPanel>
      </div>
    </div>
  );
}

function CodeTab({
  observations,
  live,
  historical,
}: {
  observations: ObservationRecord[];
  live: boolean;
  historical: boolean;
}) {
  const hasStream = observations.some((observation) => obsString(observation, "mode") === "stream");
  const hasDiff = observations.some((observation) => obsString(observation, "mode") === "diff");
  return (
    <div
      data-viewport-code-tab="true"
      data-code-live={live && observations.length > 0}
      data-code-historical={historical && observations.length > 0}
      data-code-stream={hasStream}
      data-code-diff={hasDiff}
      data-read-only="true"
      aria-readonly="true"
      className="flex h-full flex-col gap-2 overflow-auto p-3"
    >
      {observations.length === 0 ? (
        <EmptyLine>No code observations</EmptyLine>
      ) : (
        observations.map((observation, index) => (
          <div key={`${obsString(observation, "path")}-${index}`} className="overflow-hidden rounded-[8px] border border-[var(--glass-border)] bg-[rgba(8,14,24,0.46)]">
            <div className="mono flex h-8 items-center gap-2 border-b border-[var(--glass-border)] px-3 text-[10px] text-[var(--text-secondary)]">
              <FileText size={11} className="text-[var(--accent-cyan)]" />
              <span className="min-w-0 flex-1 truncate">{obsString(observation, "path") || "code activity"}</span>
              <span className="uppercase">{obsString(observation, "mode") || "stream"}</span>
            </div>
            {obsString(observation, "mode") === "diff" ? (
              <div className="mono overflow-x-auto p-3 text-[10.5px] leading-[1.55]">
                {nestedArray(observation, "oldLines").map((line) => (
                  <div key={`old-${line}`} className="w-max min-w-full whitespace-pre text-[var(--status-red)]">{line}</div>
                ))}
                {nestedArray(observation, "newLines").map((line) => (
                  <div key={`new-${line}`} className="w-max min-w-full whitespace-pre text-[var(--status-green)]">{line}</div>
                ))}
              </div>
            ) : (
              <pre className="mono m-0 overflow-auto whitespace-pre p-3 text-[10.5px] leading-[1.55] text-[var(--text-secondary)]">
                {obsString(observation, "content") || "No streamed source body"}
              </pre>
            )}
          </div>
        ))
      )}
    </div>
  );
}

function TerminalTab({
  observations,
  live,
  historical,
}: {
  observations: ObservationRecord[];
  live: boolean;
  historical: boolean;
}) {
  const hasRunningOutput = observations.some((observation) => obsString(observation, "status") === "running");
  const hasCompletedOutput = observations.some((observation) => {
    const status = obsString(observation, "status");
    return status === "succeeded" || status === "failed";
  });
  return (
    <div
      data-viewport-terminal-tab="true"
      data-terminal-readonly="true"
      data-agent-only="true"
      data-terminal-live={live && hasRunningOutput}
      data-terminal-historical={historical && hasCompletedOutput}
      data-command-log-count={observations.length}
      aria-readonly="true"
      className="h-full overflow-auto bg-[rgba(3,7,13,0.7)] p-3"
    >
      <div className="mono mb-2 text-[9px] font-semibold uppercase tracking-[1.4px] text-[var(--text-muted)]">
        Agent run_command stream
      </div>
      {observations.length === 0 ? (
        <EmptyLine>No agent terminal output</EmptyLine>
      ) : (
        <div className="flex flex-col gap-2">
          {observations.map((observation, index) => {
            const exitCode = obsExitCode(observation);
            const status = obsString(observation, "status");
            const failed = status === "failed" || (exitCode !== null && exitCode !== 0);
            const stdout = obsString(observation, "stdout");
            const stderr = obsString(observation, "stderr");
            return (
              <div
                key={`${obsString(observation, "command")}-${index}`}
                className={`rounded-[8px] border p-3 ${failed ? "border-[rgba(217,85,85,0.28)] bg-[rgba(217,85,85,0.08)]" : "border-[var(--glass-border)] bg-[rgba(8,14,24,0.5)]"}`}
              >
                <div className={`flex items-center gap-2 text-[10px] ${failed ? "text-[var(--status-red)]" : "text-[var(--accent-cyan)]"}`}>
                  <Terminal size={12} />
                  <span className="mono min-w-0 flex-1 truncate">{obsString(observation, "command")}</span>
                  <span className={`mono ${failed ? "text-[var(--status-red)]" : "text-[var(--text-muted)]"}`}>
                    {failed ? "Command Failed" : status || "pending"}
                    {exitCode !== null ? ` · exit ${exitCode}` : ""}
                  </span>
                </div>
                {stdout.trim() !== "" && (
                  <pre className="mono mt-2 max-h-[130px] overflow-auto whitespace-pre-wrap text-[10.5px] leading-[1.55] text-[var(--text-secondary)]">
                    {stdout}
                  </pre>
                )}
                {stderr.trim() !== "" && (
                  <pre className="mono mt-2 max-h-[130px] overflow-auto whitespace-pre-wrap text-[10.5px] leading-[1.55] text-[var(--status-red)]">
                    {stderr}
                  </pre>
                )}
                {stdout.trim() === "" && stderr.trim() === "" && (
                  <pre className="mono mt-2 max-h-[130px] overflow-auto whitespace-pre-wrap text-[10.5px] leading-[1.55] text-[var(--text-secondary)]">
                    exit {exitCode ?? "pending"}
                  </pre>
                )}
              </div>
            );
          })}
        </div>
      )}
    </div>
  );
}

function BrowserTab({
  observations,
  live,
  historical,
}: {
  observations: ObservationRecord[];
  live: boolean;
  historical: boolean;
}) {
  return (
    <div
      data-viewport-browser-tab="true"
      data-browser-passive="true"
      data-browser-live={live}
      data-browser-live-screenshot-stream={live && observations.length > 1}
      data-browser-historical={historical && observations.length > 0}
      className="grid h-full grid-rows-[minmax(180px,1fr)_auto] overflow-hidden"
    >
      <div className="min-h-0 overflow-hidden p-3">
        {live ? <BrowserViewportPanel /> : <HistoricalBrowserShot observation={observations[0]} />}
      </div>
      <div className="max-h-[150px] overflow-auto border-t border-[var(--glass-border)] p-3">
        <div className="mono mb-2 text-[9px] font-semibold uppercase tracking-[1.4px] text-[var(--text-muted)]">
          Historical browser observations
        </div>
        <div className="grid grid-cols-2 gap-2">
          {observations.map((observation, index) => (
            <HistoricalBrowserShot key={`${obsString(observation, "timestamp")}-${index}`} observation={observation} compact />
          ))}
        </div>
      </div>
    </div>
  );
}

function HistoricalBrowserShot({
  observation,
  compact = false,
}: {
  observation?: ObservationRecord;
  compact?: boolean;
}) {
  const detail = observation ? nestedRecord(observation, "detail") : {};
  const png = String(detail.pngBase64 ?? "");
  return (
    <div
      data-historical-browser-shot={Boolean(png)}
      className={`overflow-hidden rounded-[8px] border border-[var(--glass-border)] bg-[rgba(8,14,24,0.48)] ${compact ? "min-h-[80px]" : "h-full min-h-[220px]"}`}
    >
      {png ? (
        <img src={`data:image/png;base64,${png}`} alt="" className="h-full w-full object-contain" />
      ) : (
        <div className="flex h-full items-center justify-center p-4 text-center">
          <span className="mono text-[10px] uppercase tracking-[1px] text-[var(--text-muted)]">
            No historical screenshot
          </span>
        </div>
      )}
    </div>
  );
}

function ReasoningTab({
  observations,
  live,
  historical,
}: {
  observations: ObservationRecord[];
  live: boolean;
  historical: boolean;
}) {
  return (
    <div
      data-viewport-reasoning-tab="true"
      data-reasoning-live={live && observations.length > 0}
      data-reasoning-historical={historical && observations.length > 0}
      data-authoritative-context="false"
      data-excluded-from-context="T-08"
      className="h-full overflow-auto p-3"
    >
      {observations.length === 0 ? (
        <EmptyLine>No reasoning observations</EmptyLine>
      ) : (
        <div className="flex flex-col gap-2">
          {observations.map((observation, index) => (
            <div key={`${obsString(observation, "timestamp")}-${index}`} className="rounded-[8px] border border-[var(--glass-border)] bg-[rgba(20,34,54,0.36)] px-3 py-2">
              <div className="mono mb-1 text-[9px] font-semibold uppercase tracking-[1.1px] text-[var(--accent-gold)]">
                Reasoning step
              </div>
              <p className="m-0 text-[12px] leading-[1.55] text-[var(--text-secondary)]">{contentText(observation)}</p>
            </div>
          ))}
        </div>
      )}
    </div>
  );
}

function DataPanel({ title, children }: { title: string; children: ReactNode }) {
  return (
    <section className="min-w-0 rounded-[8px] border border-[var(--glass-border)] bg-[rgba(20,34,54,0.34)] p-3">
      <div className="mono mb-2 text-[9px] font-semibold uppercase tracking-[1.4px] text-[var(--text-muted)]">{title}</div>
      <div className="flex min-w-0 flex-col gap-1.5">{children}</div>
    </section>
  );
}

function DataRow({ label, value }: { label: string; value: string }) {
  return (
    <div className="grid min-w-0 grid-cols-[68px_minmax(0,1fr)] gap-2 text-[11px]">
      <span className="mono truncate text-[var(--text-muted)]">{label}</span>
      <span className="truncate text-[var(--text-secondary)]" title={value}>{value}</span>
    </div>
  );
}

function EmptyLine({ children }: { children: ReactNode }) {
  return (
    <div className="mono rounded-[7px] border border-[var(--glass-border)] bg-[rgba(8,14,24,0.36)] px-3 py-2 text-[10px] text-[var(--text-muted)]">
      {children}
    </div>
  );
}
