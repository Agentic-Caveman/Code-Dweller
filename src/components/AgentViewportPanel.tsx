import {
  Activity,
  AlertTriangle,
  Check,
  CheckCircle2,
  ChevronLeft,
  ChevronRight,
  Circle,
  Clock,
  Code2,
  Diff,
  Eye,
  FileText,
  Maximize2,
  Radio,
  RotateCcw,
  Sparkles,
  Terminal,
  X,
  type LucideIcon,
} from "lucide-react";
import { useEffect, useMemo, useRef, useState, type ReactElement, type ReactNode } from "react";
import { listenExecutionEvents, type ExecutionEvent } from "../ipc/executionStream";
import { isTerminalRun, type AgentRunSession, type RunStatus } from "../ipc/agentRuns";
import { agentRunsFor, useAgentRunStore } from "../stores/agentRunStore";
import { useCenterStageStore } from "../stores/centerStageStore";
import { type CodeModeStoreHook, type ObservedFileRead } from "../stores/codeModeStore";
import { useCodeModeStoreForSurface } from "../stores/codeModeContext";
import { useChatHistoryStoreForSurface } from "../stores/chatHistoryContext";
import { viewportEventsForSession, useViewportSessionEventStore, type SessionViewportEvent } from "../stores/viewportSessionEventStore";
import { diffScopeLabel, pathsInScope, type DiffScope } from "../lib/workspaceTreeModel";
import { codeModeAppliedDiffPreview, type AppliedDiff, type GitDiffScopeInput, type PendingDiff, type WorkspaceFileContent, type WorkspaceGitDiff } from "../ipc/codeMode";
import { buildLiveDiffRenderState } from "../lib/liveDiffModel";
import { buildDiffRows } from "../lib/diffRowsModel";
import { meaningfulMetadata, parseGitDiffLines, type GitDiffLine } from "../lib/gitDiffModel";
import { DiffRowsView } from "./diff/DiffRowsView";
import { useTransitionLifecycle } from "../diagnostics/transitionInstrumentation";
import { VirtualizedCode } from "./ui/VirtualizedLineSurface";
import { eventTab, observationTab, isRecord, obsType, type ViewportTabId, type ObservationRecord } from "../lib/viewportEventRouting";
import { usePlanArtifactStore } from "../stores/planArtifactStore";
import { LiveDiffFileHeader } from "./LiveDiffFileHeader";
import { describeError } from "../lib/describeError";

export type { ViewportTabId, ObservationRecord };

const SESSION_BINDING = "session" as const;
type TaskBinding = string;
type ViewportBinding = typeof SESSION_BINDING | TaskBinding;

/** Tasks that may appear in the viewport Binding selector (non-terminal only). */
export function bindableViewportTasks(tasks: AgentRunSession[]): AgentRunSession[] {
  return tasks.filter((session) => !isTerminalRun(session.run.status));
}

/** Whether a viewport binding is still valid against the current bindable set. */
export function isValidViewportBinding(
  binding: ViewportBinding,
  bindableTasks: AgentRunSession[],
): boolean {
  if (binding === SESSION_BINDING) return true;
  return bindableTasks.some((session) => session.sessionId === binding);
}

const UNIFIED_TABS = [
  { id: "status", label: "Status", icon: Activity },
  { id: "live_diff", label: "Live Diff", icon: Diff },
  { id: "code", label: "Code", icon: Code2 },
  { id: "terminal", label: "Terminal", icon: Terminal },
  { id: "browser", label: "Browser", icon: Eye },
  { id: "reasoning", label: "Reasoning", icon: Sparkles },
] as const satisfies Array<{ id: ViewportTabId; label: string; icon: LucideIcon }>;

function sessionEventToObservation(entry: SessionViewportEvent): ObservationRecord {
  const event = entry.event as Record<string, unknown>;
  const observation = {
    ...event,
    type: event.type ?? entry.type,
    // Surface the correlation ids the ring buffer already extracted so the
    // Reasoning tab can coalesce contiguous streamed chunks by segment.
    requestId: event.requestId ?? event.request_id ?? entry.requestId ?? undefined,
    hostMessageId: event.hostMessageId ?? event.host_message_id ?? entry.hostMessageId ?? undefined,
  };
  if (observation.type === "toolExecuted" && event.toolName) {
    return {
      ...observation,
      type: "statusUpdate",
      toolName: event.toolName,
      ok: event.ok,
      message: event.ok ? `${event.toolName} completed` : `${event.toolName} failed`,
    };
  }
  return observation;
}

const EMPTY_ACTIVITY: Record<ViewportTabId, boolean> = {
  live_diff: false,
  status: false,
  code: false,
  terminal: false,
  browser: false,
  reasoning: false,
};

const STATUS_META: Record<RunStatus, { label: string; icon: LucideIcon; color: string }> = {
  waiting_capacity: { label: "Waiting", icon: Clock, color: "var(--text-muted)" },
  working: { label: "Working", icon: Radio, color: "var(--mode-accent)" },
  waiting_for_parent: { label: "Has a question", icon: Clock, color: "var(--accent-gold)" },
  ready_for_review: { label: "Ready for review", icon: Clock, color: "var(--accent-gold)" },
  correcting: { label: "Correcting", icon: Radio, color: "var(--mode-accent)" },
  completed: { label: "Completed", icon: CheckCircle2, color: "var(--status-green)" },
  failed: { label: "Failed", icon: AlertTriangle, color: "var(--status-red)" },
  stopped: { label: "Paused", icon: Circle, color: "var(--text-muted)" },
  taken_over: { label: "Taken over", icon: Circle, color: "var(--text-muted)" },
};

const LIVE_STATUSES = new Set<RunStatus>([
  "waiting_capacity",
  "working",
  "correcting",
  "waiting_for_parent",
]);

const codeViewportHydrationInFlightRoot = new Map<string, string | null>();
const codeViewportLastHydratedRoot = new Map<string, string | null>();

function useCodeViewportWorkspaceHydration(enabled: boolean) {
  const chatStore = useChatHistoryStoreForSurface();
  const codeMode = useCodeModeStoreForSurface();
  const sessionId = chatStore((state) => state.sessionId);
  const sessionWorkspaceRoot = chatStore((state) => state.workspaceRoot);
  const workspaceRoot = codeMode((state) => state.workspaceRoot);
  const workspaceTree = codeMode((state) => state.tree);
  const loadWorkspace = codeMode((state) => state.loadWorkspace);

  useEffect(() => {
    if (!enabled) return;
    let cancelled = false;

    void (async () => {
      try {
        if (cancelled || !sessionId) return;
        // The chat session owns the selected root. Do not ask a process-global
        // Code Mode cache for a root while a different session is visible.
        const resolvedRoot = sessionWorkspaceRoot ?? null;
        const current = codeMode.getState();
        if (resolvedRoot) {
          if (current.workspaceRoot === resolvedRoot && (current.tree || current.loading)) return;
          if (codeViewportHydrationInFlightRoot.get(sessionId) === resolvedRoot) return;
          if (codeViewportLastHydratedRoot.get(sessionId) === resolvedRoot && workspaceRoot === resolvedRoot && workspaceTree) return;
        } else if (!current.workspaceRoot && !current.tree) {
          return;
        }

        codeViewportHydrationInFlightRoot.set(sessionId, resolvedRoot);
        await loadWorkspace(resolvedRoot);
        if (!cancelled) codeViewportLastHydratedRoot.set(sessionId, resolvedRoot);
      } catch (error) {
        console.warn("[code-viewport] workspace hydration failed", error);
      } finally {
        if (sessionId) codeViewportHydrationInFlightRoot.delete(sessionId);
      }
    })();

    return () => {
      cancelled = true;
    };
  }, [codeMode, enabled, loadWorkspace, sessionId, sessionWorkspaceRoot, workspaceRoot, workspaceTree]);
}


function taskKey(session: AgentRunSession) {
  return session.sessionId;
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

function eventTargetsRun(event: ExecutionEvent, runId: string) {
  const eventRunId = String(event.sessionId ?? event.session_id ?? event.id ?? "");
  return eventRunId === runId;
}

function activityTabForEvent(event: ExecutionEvent): ViewportTabId | null {
  const observation = sessionEventToObservation({
    event,
    sessionId: typeof event.sessionId === "string" ? event.sessionId : null,
    tab: eventTab(event),
    timestamp: Date.now(),
    type: String(event.type ?? ""),
    requestId: null,
    hostMessageId: null,
  });
  const tab = observationTab(observation);
  if (tab === "status" && !isMeaningfulStatusObservation(observation)) return null;
  return tab;
}

function isLiveTask(task: AgentRunSession | null): boolean {
  return Boolean(task && LIVE_STATUSES.has(task.run.status));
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

export function AgentViewportPanel({
  panelId,
  mode,
  rightOffset,
  PanelChrome,
  initialTab,
}: {
  panelId: "viewport";
  mode: "docked" | "detached";
  rightOffset?: number;
  PanelChrome: (props: {
    panelId: "viewport";
    mode: "docked" | "detached";
    rightOffset?: number;
    children: ReactNode;
  }) => ReactElement;
  initialTab?: ViewportTabId;
}) {
  useTransitionLifecycle("AgentViewportPanel", { mode });
  const initialTaskId = useMemo(() => new URLSearchParams(window.location.search).get("runId") ?? "", []);
  const interactionMode = useChatHistoryStoreForSurface()((state) => state.interactionMode);
  const interactionSessionId = useChatHistoryStoreForSurface()((state) => state.sessionId);
  const [selectedBinding, setSelectedBinding] = useState<ViewportBinding>(initialTaskId || SESSION_BINDING);
  const isSessionBinding = selectedBinding === SESSION_BINDING;
  const [activeTab, setActiveTabState] = useState<ViewportTabId>(() =>
    initialTab ?? (interactionMode === "code" ? "live_diff" : "status"),
  );
  const [activityByTab, setActivityByTab] = useState<Record<ViewportTabId, boolean>>(EMPTY_ACTIVITY);
  const activitySeedRef = useRef("");
  const liveRef = useRef({ activeTab: "status" as ViewportTabId, selectedTaskId: "", live: false });
  const tasks = useAgentRunStore((state) => agentRunsFor(state, interactionSessionId));
  // This viewport shows its own surface's activity; there is no "the" viewport.
  const sessionEvents = useViewportSessionEventStore((state) =>
    viewportEventsForSession(state, interactionSessionId),
  );
  const ensureSessionSubscribed = useViewportSessionEventStore((state) => state.ensureSubscribed);
  const codeMode = useCodeModeStoreForSurface();
  const codePendingDiffs = codeMode((state) => state.pendingDiffs);
  const codeActiveFilePath = codeMode((state) => state.activeFilePath);
  const codeActiveFileContent = codeMode((state) => state.activeFileContent);
  const codeActiveFilePreview = codeMode((state) => state.activeFilePreview);
  const codeActiveFileObservation = codeMode((state) => state.activeFileObservation);
  const acceptAllCodeDiffs = codeMode((state) => state.acceptAllDiffs);
  const codeAppliedDiffs = codeMode((state) => state.appliedDiffs);
  const acceptCodeDiff = codeMode((state) => state.acceptDiff);
  const rejectCodeDiff = codeMode((state) => state.rejectDiff);
  const rejectAllCodeDiffs = codeMode((state) => state.rejectAllDiffs);
  const undoCodeDiff = codeMode((state) => state.undoAppliedDiff);
  const undoAllCodeDiffs = codeMode((state) => state.undoAllAppliedDiffs);
  const liveDiffFocusNonce = codeMode((state) => state.liveDiffFocusNonce);
  const codeTabFocusNonce = codeMode((state) => state.codeTabFocusNonce);
  const codeFocusLine = codeMode((state) => state.codeFocusLine);
  const diffScope = codeMode((state) => state.diffScope);
  const setDiffScope = codeMode((state) => state.setDiffScope);
  const gitDiff = codeMode((state) => state.gitDiff);
  const gitDiffLoading = codeMode((state) => state.gitDiffLoading);
  const gitDiffError = codeMode((state) => state.gitDiffError);
  const loadGitDiff = codeMode((state) => state.loadGitDiff);
  const loadGitDiffPage = codeMode((state) => state.loadGitDiffPage);
  const codeWorkspaceRoot = codeMode((state) => state.workspaceRoot);
  const ensurePlanSubscribed = usePlanArtifactStore((state) => state.ensureSubscribed);

  useCodeViewportWorkspaceHydration(true);

  // PLAN-GATE-001: the plan store stays live here because the viewport still
  // reads it. Pulling a parked plan into view is the Artifacts panel's job now
  // — it watches the same store and opens itself.
  useEffect(() => {
    ensurePlanSubscribed(interactionSessionId);
  }, [ensurePlanSubscribed, interactionSessionId]);


  useEffect(() => {
    ensureSessionSubscribed();
  }, [ensureSessionSubscribed]);

  // Binding selector options: non-terminal only. Terminal history stays on the
  // Subagent roster; completed/failed/cancelled never appear as bindable options.
  const bindableTasks = useMemo(() => bindableViewportTasks(tasks), [tasks]);

  // Drop stale task bindings immediately when the task is removed, becomes
  // terminal, or otherwise leaves the bindable collection.
  useEffect(() => {
    if (!isValidViewportBinding(selectedBinding, bindableTasks)) {
      setSelectedBinding(SESSION_BINDING);
    }
  }, [selectedBinding, bindableTasks]);

  const selectedTask = useMemo(
    () => (isSessionBinding ? null : bindableTasks.find((task) => taskKey(task) === selectedBinding) ?? null),
    [isSessionBinding, selectedBinding, bindableTasks],
  );
  const selectedTaskKey = selectedTask ? taskKey(selectedTask) : isSessionBinding ? "" : selectedBinding;
  const observations = useMemo(
    () => sessionEvents.map(sessionEventToObservation),
    [sessionEvents],
  );
  const live = isSessionBinding ? true : isLiveTask(selectedTask);
  const historical = Boolean(!isSessionBinding && selectedTask && !live);

  useEffect(() => {
    liveRef.current = { activeTab, selectedTaskId: selectedTaskKey, live };
  }, [activeTab, live, selectedTaskKey]);

  useEffect(() => {
    if (!codeWorkspaceRoot) return;
    void loadGitDiff(diffScope);
  }, [codeWorkspaceRoot, diffScope, loadGitDiff]);

  // Review navigation: a bump of the focus nonce (from the composer diff chip)
  // pulls the viewport onto its Live Diff tab. The initial mount value is
  // skipped so opening the panel doesn't fight the default tab.
  const lastFocusNonceRef = useRef(liveDiffFocusNonce);
  useEffect(() => {
    if (liveDiffFocusNonce === lastFocusNonceRef.current) return;
    lastFocusNonceRef.current = liveDiffFocusNonce;
    setActiveTabState("live_diff");
  }, [liveDiffFocusNonce]);

  // File select (Project Root tree) pulls the viewport onto its Code tab.
  const lastCodeFocusNonceRef = useRef(codeTabFocusNonce);
  useEffect(() => {
    if (codeTabFocusNonce === lastCodeFocusNonceRef.current) return;
    lastCodeFocusNonceRef.current = codeTabFocusNonce;
    setActiveTabState("code");
  }, [codeTabFocusNonce]);

  useEffect(() => {
    let disposed = false;
    let unlisten: (() => void) | undefined;
    void listenExecutionEvents((event) => {
      const current = liveRef.current;
      if (current.selectedTaskId && !eventTargetsRun(event, current.selectedTaskId)) return;
      const tab = activityTabForEvent(event);
      if (tab && tab !== current.activeTab) {
        setActivityByTab((state) => ({ ...state, [tab]: true }));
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
  }, [activeTab, observations, selectedTaskKey, isSessionBinding]);

  function setActiveTab(tab: ViewportTabId) {
    setActiveTabState(tab);
    setActivityByTab((state) => ({ ...state, [tab]: false }));
  }

  const statusObservation = latestStatus(observations);
  const codeObservations = observations.filter((observation) => obsType(observation) === "codeActivity");
  const terminalObservations = observations.filter((observation) => obsType(observation) === "commandRan" && obsString(observation, "origin") === "agent");
  const browserObservations = observations.filter((observation) => obsType(observation) === "browserAction");
  const reasoningObservations = observations.filter((observation) => obsType(observation) === "reasoningStep");
  const selectorLabels = new Set(bindableTasks.map((session) => STATUS_META[session.run.status]?.label).filter(Boolean));
  const activeFileDiff = codePendingDiffs.find((diff) => diff.path === codeActiveFilePath) ?? null;
  const tabs = UNIFIED_TABS;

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
        data-viewport-binding={selectedBinding}
        data-code-active-file={codeActiveFilePath ?? ""}
        data-code-pending-count={codePendingDiffs.length}
        data-selected-task={selectedTaskKey}
        data-live-updating={live}
        data-observation-count={observations.length}
        className="flex min-h-0 flex-1 flex-col overflow-hidden"
      >
        <div className="flex h-11 shrink-0 items-center gap-0.5 border-b border-[var(--glass-border)] px-3">
          {tabs.map(({ id, label, icon: Icon }) => (
            <button
              key={id}
              type="button"
              data-viewport-tab={id}
              data-tab-active={activeTab === id}
              data-tab-has-activity={activityByTab[id]}
              onClick={() => setActiveTab(id)}
              title={label}
              className={`relative flex h-8 min-w-0 shrink-0 items-center gap-1.5 border-b-2 transition gap-1 px-1.5 text-meta font-semibold tracking-normal ${
                activeTab === id
                  ? "border-[var(--mode-accent)] text-[var(--mode-accent)]"
                  : "border-transparent text-[var(--text-secondary)] hover:text-[var(--text-primary)]"
              }`}
            >
              <Icon size={11} />
              <span className="truncate">{label}</span>
              {id === "live_diff" && codePendingDiffs.length > 0 && (
                <span className="mono rounded-control bg-[rgba(231,229,224,0.12)] px-1 py-0.5 text-micro tracking-[0.2px] text-[var(--mode-accent)]">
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
          {activeTab === "live_diff" && interactionMode === "code" && codePendingDiffs.length > 0 && (
            <button
              type="button"
              data-code-mode-accept-all="true"
              onClick={() => void acceptAllCodeDiffs()}
              className="mono ml-auto h-6 min-w-[68px] whitespace-nowrap rounded-panel border border-[rgba(201,168,76,0.32)] bg-[rgba(201,168,76,0.08)] px-2 text-label font-semibold uppercase tracking-[0.3px] text-[var(--accent-gold)] transition hover:border-[rgba(201,168,76,0.52)]"
            >
              Accept all
            </button>
          )}
        </div>
        <div className="min-h-0 flex-1 overflow-hidden">
          {activeTab === "live_diff" && (
            <LiveDiffTab
              pendingDiffs={codePendingDiffs}
              appliedDiffs={codeAppliedDiffs}
              scope={diffScope}
              gitDiff={gitDiff}
              gitDiffLoading={gitDiffLoading}
              gitDiffError={gitDiffError}
              onLoadGitDiffPage={(request, cursor) => void loadGitDiffPage(request, cursor)}
              onClearScope={() => setDiffScope(null)}
              onAcceptDiff={(path) => void acceptCodeDiff(path)}
              onRejectDiff={(path) => void rejectCodeDiff(path)}
              onRejectAll={() => void rejectAllCodeDiffs()}
              onUndoDiff={(path) => void undoCodeDiff(path)}
              onUndoAll={() => void undoAllCodeDiffs()}
            />
          )}
          {activeTab === "status" && (
            <StatusTab
              bindingLabel={isSessionBinding ? "This session" : selectedTask?.run.displayName ?? "No run selected"}
              task={selectedTask}
              observations={observations}
              statusObservation={statusObservation}
              live={live}
              historical={historical}
              onNavigateTab={setActiveTab}
            />
          )}
          {activeTab === "code" &&
            (isSessionBinding ? (
              <WorkspaceCodeTab
                path={codeActiveFilePath}
                content={codeActiveFileContent}
                preview={codeActiveFilePreview}
                observation={codeActiveFileObservation}
                focusLine={codeFocusLine}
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
        <div
          data-viewport-task-selector="true"
          data-selector-secondary-labels={selectorLabels.size > 0}
          className="shrink-0 border-t border-[var(--glass-border)] bg-[rgba(16,16,18,0.52)] px-3 py-2"
        >
          <div className="mono mb-1.5 flex items-center justify-between text-label font-semibold uppercase tracking-[1.3px] text-[var(--text-muted)]">
            <span>Binding</span>
            <span data-task-selector-count={bindableTasks.length}>{bindableTasks.length} tasks</span>
          </div>
          <div className="flex max-h-[132px] flex-col gap-1 overflow-auto">
            <button
              type="button"
              data-viewport-task-option="session"
              data-task-active={isSessionBinding}
              onClick={() => setSelectedBinding(SESSION_BINDING)}
              className={`grid grid-cols-[14px_minmax(0,1fr)] items-center gap-2 rounded-panel border px-2 py-1.5 text-left transition ${
                isSessionBinding
                  ? "border-[rgba(var(--mode-accent-rgb),0.42)] bg-[rgba(231,229,224,0.11)]"
                  : "border-[var(--glass-border)] bg-[rgba(28,28,32,0.32)] hover:border-[var(--glass-border-hi)]"
              }`}
            >
              <Radio size={12} className="text-[var(--mode-accent)]" />
              <span className="block truncate text-ui font-semibold text-[var(--text-primary)]">This session</span>
            </button>
            {bindableTasks.map((task) => {
              const key = taskKey(task);
              const meta = STATUS_META[task.run.status];
              const Icon = meta.icon;
              return (
                <button
                  key={key}
                  type="button"
                  data-viewport-task-option={key}
                  data-task-status={task.run.status}
                  data-task-secondary-label={meta.label}
                  data-task-active={key === selectedBinding}
                  onClick={() => setSelectedBinding(key)}
                  className={`grid grid-cols-[14px_minmax(0,1fr)_auto] items-center gap-2 rounded-panel border px-2 py-1.5 text-left transition ${
                    key === selectedBinding
                      ? "border-[rgba(var(--mode-accent-rgb),0.42)] bg-[rgba(231,229,224,0.11)]"
                      : "border-[var(--glass-border)] bg-[rgba(28,28,32,0.32)] hover:border-[var(--glass-border-hi)]"
                  }`}
                >
                  <Icon size={12} style={{ color: meta.color }} />
                  <span className="min-w-0">
                    <span className="block truncate text-ui font-semibold text-[var(--text-primary)]">
                      {task.run.displayName}
                    </span>
                    <span className="mono block truncate text-label uppercase tracking-[0.7px]" style={{ color: meta.color }}>
                      {meta.label}
                    </span>
                  </span>
                  <span className="mono max-w-[96px] truncate text-label text-[var(--text-muted)]">{task.run.soulId}</span>
                </button>
              );
            })}
          </div>
        </div>
      </section>
    </PanelChrome>
  );
}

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

function LiveDiffTab({
  pendingDiffs,
  appliedDiffs,
  scope,
  gitDiff,
  gitDiffLoading,
  gitDiffError,
  onLoadGitDiffPage,
  onClearScope,
  onAcceptDiff,
  onRejectDiff,
  onRejectAll,
  onUndoDiff,
  onUndoAll,
}: {
  pendingDiffs: PendingDiff[];
  appliedDiffs: AppliedDiff[];
  scope: DiffScope;
  gitDiff: WorkspaceGitDiff | null;
  gitDiffLoading: boolean;
  gitDiffError: string | null;
  onLoadGitDiffPage: (scope: GitDiffScopeInput, cursor?: string | null) => void;
  onClearScope: () => void;
  onAcceptDiff: (path: string) => void;
  onRejectDiff: (path: string) => void;
  onRejectAll: () => void;
  onUndoDiff: (path: string) => void;
  onUndoAll: () => void;
}) {
  // Scope follows the Project Root tree selection: a file shows only its own
  // diff, a folder shows the combined diffs of changed files beneath it.
  const liveDiffCodeMode = useCodeModeStoreForSurface();
  const liveDiffSessionId = useChatHistoryStoreForSurface()((state) => state.sessionId);
  const renderState = buildLiveDiffRenderState({
    pendingDiffs,
    scope,
    gitDiff,
    gitDiffLoading,
    gitDiffError,
  });
  const appliedInScope = pathsInScope(appliedDiffs, scope);
  // "Keep" acknowledges an applied edit without touching disk (Undo is the real
  // backend action); acknowledged paths drop out of the Applied section.
  const [keptPaths, setKeptPaths] = useState<ReadonlySet<string>>(new Set());
  // Paths whose file has since been deleted. Kept as a Set beside `keptPaths`
  // because the row and its body fetch separately, and the buttons have to know
  // what the body just learned.
  const [missingPaths, setMissingPaths] = useState<ReadonlySet<string>>(new Set());
  const visibleApplied = appliedInScope.filter((diff) => !keptPaths.has(diff.path));
  const scrollRef = useRef<HTMLDivElement | null>(null);

  const pendingCount = renderState.kind === "pending" ? renderState.scopedDiffs.length : 0;
  const gitLineCount = renderState.kind === "git" ? renderState.lines.length : 0;
  const gitResponseScope: GitDiffScopeInput =
    gitDiff?.scopeKind === "file" && gitDiff.path
      ? { kind: "file", path: gitDiff.path }
      : gitDiff?.scopeKind === "folder" && gitDiff.path
        ? { kind: "folder", path: gitDiff.path }
        : { kind: "all" };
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
      data-viewport-live-diff-tab="true"
      data-pending-count={pendingCount}
      data-applied-count={visibleApplied.length}
      data-git-diff-state={renderState.kind}
      data-git-diff-lines={gitLineCount}
      data-diff-scope={scope ? scope.path : ""}
      data-diff-scope-kind={scope ? scope.kind : "all"}
      className="mono h-full overflow-auto pb-1.5 text-meta leading-[1.65]"
    >
      {(scope || fileAnchorCount > 1) && (
        <div className="flex items-center gap-2 px-3 pb-1.5 text-label uppercase tracking-[0.8px] text-[var(--text-muted)]">
          <span className="min-w-0 flex-1 truncate">
            {scope ? `Showing changes in ${diffScopeLabel(scope)}` : "All changes"}
          </span>
          {fileAnchorCount > 1 && (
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
              onClick={onClearScope}
              className="shrink-0 rounded-control border border-[var(--glass-border)] px-1.5 py-0.5 text-micro uppercase tracking-[0.5px] text-[var(--text-secondary)] transition hover:text-[var(--mode-accent)]"
            >
              Show all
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
                          diff: buildDiffRows(diff).map((row) => `${row.prefix}${row.code}`).join("\n"),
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
              <DiffPreview diff={diff} />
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
                  setKeptPaths((prev) => new Set(prev).add(diff.path));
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
                        onClick={() => setKeptPaths((prev) => new Set(prev).add(diff.path))}
                      />
                    ) : (
                      <>
                        <LiveDiffActionButton
                          label="Keep"
                          tone="accept"
                          icon={Check}
                          onClick={() => setKeptPaths((prev) => new Set(prev).add(diff.path))}
                        />
                        <LiveDiffActionButton label="Undo" tone="undo" icon={RotateCcw} onClick={() => onUndoDiff(diff.path)} />
                      </>
                    )}
                  </>
                )}
              />
              <AppliedDiffBody
                path={diff.path}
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
            <span className="min-w-0 flex-1 truncate">
              Git working tree · {renderState.scopeLabel} · {renderState.files.length} {renderState.files.length === 1 ? "file" : "files"}
              {renderState.refreshing ? " · refreshing" : ""}
            </span>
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
          {(!renderState.complete || renderState.files.some((file) => file.bodyOmitted)) && (
            <div className="mx-3 mb-1.5 flex items-center gap-2 rounded-control border border-[var(--glass-border)] bg-[rgba(231,229,224,0.04)] px-2 py-1 text-label text-[var(--text-muted)]">
              <span className="min-w-0 flex-1">
                This is a bounded diff view. Large file bodies load separately so the viewport does not hold the entire diff in memory.
                <span className="ml-1 text-[var(--text-secondary)]">
                  {renderState.totalBytes !== null
                    ? `Showing ${renderState.returnedBytes.toLocaleString()} of ${renderState.totalBytes.toLocaleString()} bytes.`
                    : `Showing ${renderState.returnedBytes.toLocaleString()} bytes from the loaded page.`}
                </span>
              </span>
              {renderState.nextCursor && (
                <button
                  type="button"
                  data-git-diff-load-more="true"
                  onClick={() => onLoadGitDiffPage(gitResponseScope, renderState.nextCursor)}
                  className="shrink-0 rounded-control border border-[var(--glass-border)] px-1.5 py-0.5 text-micro uppercase tracking-[0.4px] text-[var(--mode-accent)] hover:border-[var(--glass-border-hi)]"
                >
                  Load more
                </button>
              )}
            </div>
          )}
          {renderState.files.map((file, index) => (
            <article
              key={`${file.path}-${file.oldPath ?? ""}`}
              data-live-diff-file={file.path}
              data-live-diff-git-file={file.path}
              data-live-diff-file-status={file.status}
              className={`scroll-mt-8 ${index > 0 ? "mt-2 border-t border-[var(--glass-border)] pt-1" : ""}`}
            >
              <LiveDiffFileHeader
                path={file.path}
                added={file.added}
                removed={file.removed}
                status={file.status}
                actions={(() => {
                  // Only surface metadata a human benefits from (rename/new/
                  // deleted/mode); the rest is git plumbing already conveyed by
                  // the header + status badge, so the disclosure is hidden when
                  // nothing meaningful remains.
                  const info = meaningfulMetadata(file.metadata);
                  return info.length > 0 || file.bodyOmitted ? (
                    <div className="flex items-center gap-1">
                      {file.bodyOmitted && (
                        <button
                          type="button"
                          data-git-diff-load-file={file.path}
                          onClick={() => onLoadGitDiffPage({ kind: "file", path: file.path })}
                          className="rounded-control border border-[var(--glass-border)] px-1 py-0.5 text-micro uppercase text-[var(--mode-accent)] hover:border-[var(--glass-border-hi)]"
                        >
                          View diff
                        </button>
                      )}
                      {info.length > 0 && <details data-git-metadata-disclosure={file.path} className="relative">
                      <summary
                        title="File lifecycle info (rename, added, deleted, mode change)"
                        className="cursor-pointer list-none rounded-control border border-[var(--glass-border)] px-1 py-0.5 text-micro uppercase text-[var(--text-secondary)]"
                      >
                        File info
                      </summary>
                      <div className="absolute right-0 top-6 z-20 max-h-48 min-w-[280px] overflow-auto rounded-panel border border-[var(--glass-border-hi)] bg-[rgb(20,20,23)] p-2 normal-case shadow-xl">
                        {info.map((line, metadataIndex) => (
                          <div key={`${metadataIndex}-${line.text}`} className="whitespace-pre text-label text-[var(--text-muted)]">
                            {line.text}
                          </div>
                        ))}
                      </div>
                      </details>}
                    </div>
                  ) : undefined;
                })()}
              />
              {file.bodyOmitted && !file.contentAvailable ? (
                <div className="px-3 py-1.5 text-label text-[var(--text-muted)]">
                  {file.summary && <div className="mb-0.5">{file.summary}</div>}
                  Diff body not loaded. Select “View diff” to fetch bounded pages for this file.
                </div>
              ) : file.hunks.length > 0 ? (
                <GitDiffPreview lines={file.hunks} />
              ) : renderState.files.length === 1 && renderState.lines.length > 0 ? (
                <GitDiffPreview lines={renderState.lines} />
              ) : (
                <div className="px-3 py-1.5 text-label text-[var(--text-muted)]">No textual hunks.</div>
              )}
              {file.contentAvailable && !file.contentComplete && gitDiff?.nextCursor && gitDiff.path === file.path && (
                <div className="px-3 py-1.5">
                  <button
                    type="button"
                    data-git-diff-load-more-file={file.path}
                    onClick={() => onLoadGitDiffPage({ kind: "file", path: file.path }, gitDiff.nextCursor)}
                    className="rounded-control border border-[var(--glass-border)] px-1.5 py-0.5 text-micro uppercase tracking-[0.4px] text-[var(--mode-accent)] hover:border-[var(--glass-border-hi)]"
                  >
                    Load next page
                  </button>
                </div>
              )}
            </article>
          ))}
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
function AppliedDiffBody({ path, onMissing }: { path: string; onMissing: () => void }) {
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
  }, [path, sessionId]);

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
  return <GitDiffPreview lines={lines} />;
}

function GitDiffPreview({ lines }: { lines: GitDiffLine[] }) {
  // Shared renderer: real file line numbers, separated +/- marker, word-level
  // highlight — the same body the chat diff cards render.
  return <DiffRowsView lines={lines} dataTag="viewport" />;
}

function WorkspaceCodeTab({
  path,
  content,
  preview,
  observation,
  focusLine,
  diff,
}: {
  path: string | null;
  content: string;
  preview: WorkspaceFileContent | null;
  observation: ObservedFileRead | null;
  focusLine?: number | null;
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
      data-cd-entity={path ? "file" : undefined}
      data-cd-entity-id={path ? `file:${path}` : undefined}
      data-read-only="true"
      aria-readonly="true"
      className="flex h-full flex-col overflow-hidden bg-[rgba(10,10,12,0.7)]"
    >
      <div className="sticky top-0 z-10 mono flex h-9 shrink-0 items-center gap-2 border-b border-[var(--glass-border)] bg-[rgba(16,16,18,0.86)] px-3 text-meta text-[var(--text-secondary)] backdrop-blur-[18px]">
        <FileText size={12} className="text-[var(--mode-accent)]" />
        <span className="min-w-0 flex-1 truncate">{path ?? "No file selected"}</span>
        {observation && (
          <span
            data-code-observed-read="true"
            className="min-w-0 max-w-[46%] truncate rounded-[var(--r-sm)] border border-[rgba(var(--mode-accent-rgb),0.24)] px-1.5 py-px text-meta text-[var(--mode-accent)]"
            title={`${observation.toolName}${observedRange ? ` · ${observedRange}` : ""}`}
          >
            {observation.toolName} · {observedRange}
          </span>
        )}
        {diff && (
          <span className="rounded-[var(--r-sm)] border border-[rgba(var(--mode-accent-rgb),0.24)] px-1.5 py-px text-meta text-[var(--mode-accent)]">
            +{diff.added} -{diff.removed}
          </span>
        )}
        <span className="rounded-[var(--r-sm)] border border-[var(--glass-border)] px-1.5 py-px text-meta uppercase text-[var(--text-muted)]">READ ONLY</span>
        {path && !previewTooLarge && (
          <button
            type="button"
            data-center-stage-expand="code"
            title="Expand"
            onClick={() =>
              useCenterStageStore.getState().openCenterStage({
                kind: "code",
                path,
                content: content || "",
                language: languageFromPath(path),
              })
            }
            className="flex h-5 w-5 shrink-0 items-center justify-center rounded-control border border-transparent text-[var(--text-secondary)] transition hover:border-[var(--glass-border-hi)] hover:text-[var(--mode-accent)]"
          >
            <Maximize2 size={10} />
          </button>
        )}
      </div>
      <div className={`min-h-0 flex-1 ${previewTooLarge ? "overflow-auto p-3" : "py-1.5"}`}>
        {previewTooLarge ? (
          <div
            data-code-preview-too-large="true"
            data-code-preview-size={preview?.sizeBytes ?? 0}
            data-code-preview-limit={preview?.limitBytes ?? 0}
            className="mono rounded-panel border border-[rgba(201,168,76,0.26)] bg-[rgba(201,168,76,0.08)] p-3 text-meta leading-[1.6] text-[var(--accent-gold)]"
          >
            <div className="mb-1 font-semibold uppercase tracking-[0.8px]">File too large for full preview</div>
            <div className="text-[var(--text-secondary)]">
              {preview?.message ?? "The Code pane only shows content the agent actually read for large files."}
            </div>
          </div>
        ) : (
          <VirtualizedCode
            code={content || "No source loaded"}
            language={languageFromPath(path)}
            showLineNumbers
            focusLine={focusLine}
          />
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

function observationTimestampMs(observation: ObservationRecord): number | null {
  const raw = observation.timestamp;
  if (typeof raw !== "string") return null;
  const ms = Date.parse(raw);
  return Number.isFinite(ms) ? ms : null;
}

function nowLineForObservation(observation: ObservationRecord): string {
  const type = obsType(observation);
  const path = obsString(observation, "path");
  const command = obsString(observation, "command");
  const message = obsString(observation, "message");
  if (type === "codeActivity") {
    const mode = obsString(observation, "mode");
    if (mode === "write" || mode === "diff") return `Applied edit to ${path || "file"}`;
    if (mode === "undo") return `Undid edit to ${path || "file"}`;
    return `Reading ${path || "file"}`;
  }
  if (type === "commandRan" || type === "toolExecuted" || type === "tool_executed") {
    const ok = observation.ok !== false && observation.status !== "failed";
    if (command) return ok ? `Ran ${command}` : `Command failed: ${command}`;
    const toolName = obsString(observation, "toolName");
    return ok ? `Ran ${toolName || "tool"}` : `Tool failed: ${toolName || "tool"}`;
  }
  if (type === "browserAction") return message || "Browser activity";
  if (type === "reasoningStep") return "Reasoning...";
  if (type === "statusUpdate") return message || "Status updated";
  return message || contentText(observation) || "Waiting for activity";
}

interface ReasoningBlock {
  key: string;
  content: string;
  timestamp: string;
  chunks: number;
}

// Streamed reasoning arrives as many tiny per-token/per-checkpoint observations
// sharing a requestId/hostMessageId. Coalesce contiguous chunks of the same
// segment into a single block, appending content in arrival order. A new block
// starts only when the correlation key changes (a genuinely new reasoning
// segment), never per token.
function coalesceReasoning(observations: ObservationRecord[]): ReasoningBlock[] {
  const blocks: ReasoningBlock[] = [];
  for (const observation of observations) {
    const key = obsString(observation, "requestId") || obsString(observation, "hostMessageId");
    const text = contentText(observation);
    const last = blocks[blocks.length - 1];
    if (last && last.key === key) {
      last.content += text;
      last.chunks += 1;
      if (!last.timestamp) last.timestamp = obsString(observation, "timestamp");
    } else {
      blocks.push({ key, content: text, timestamp: obsString(observation, "timestamp"), chunks: 1 });
    }
  }
  return blocks;
}

const STATUS_NOISE_TYPES = new Set(["tokencount", "tooltransportdiagnostic", "reasoningstep"]);

// The session ring buffer mixes user-facing lifecycle milestones with raw
// diagnostics (token counts, transport probes) and empty placeholder events.
// Keep only observations that render a meaningful status line; raw events stay
// available inside the collapsed Raw status disclosure.
function isMeaningfulStatusObservation(observation: ObservationRecord): boolean {
  const type = obsType(observation).toLowerCase();
  if (!type || STATUS_NOISE_TYPES.has(type)) return false;
  const line = nowLineForObservation(observation).trim();
  if (!line || line === "Waiting for activity") return false;
  return true;
}

function StatusTab({
  bindingLabel,
  task,
  observations,
  statusObservation,
  live,
  historical,
  onNavigateTab,
}: {
  bindingLabel: string;
  task: AgentRunSession | null;
  observations: ObservationRecord[];
  statusObservation: ObservationRecord;
  live: boolean;
  historical: boolean;
  onNavigateTab: (tab: ViewportTabId) => void;
}) {
  const tokens = nestedRecord(statusObservation, "tokens");
  // Milestones drive the hero + feed; the full ring buffer is retained only for
  // the Raw status disclosure.
  const milestones = useMemo(() => observations.filter(isMeaningfulStatusObservation), [observations]);
  const timestamps = observations.map(observationTimestampMs).filter((ms): ms is number => ms !== null);
  const oldestMs = timestamps.length > 0 ? Math.min(...timestamps) : null;
  const newestMs = timestamps.length > 0 ? Math.max(...timestamps) : null;
  const elapsedLabel = oldestMs !== null && newestMs !== null && newestMs > oldestMs
    ? `${Math.max(1, Math.round((newestMs - oldestMs) / 1000))}s`
    : "live";
  const isDone = Boolean(task && isTerminalRun(task.run.status));
  const statePill: "LIVE" | "FROZEN" | "DONE" = isDone ? "DONE" : live ? "LIVE" : "FROZEN";
  const stateColor =
    statePill === "LIVE" ? "var(--mode-accent)" : statePill === "DONE" ? "var(--status-green)" : "var(--text-muted)";
  const newestMilestone = milestones.length > 0 ? milestones[milestones.length - 1] : null;
  const nowLine = newestMilestone ? nowLineForObservation(newestMilestone) : "Waiting for activity";
  const agentLabel = task?.run.soulId ?? (obsString(statusObservation, "agentName") || null);
  const soulLabel = obsString(statusObservation, "soul") || null;
  const tokensUsed = typeof tokens.used === "number" ? tokens.used : null;
  const tokensMax = typeof tokens.max === "number" ? tokens.max : null;

  return (
    <div
      data-viewport-status-tab="true"
      data-status-live={live && observations.length > 0}
      data-status-historical={historical && observations.length > 0}
      data-status-state={statePill}
      className="flex h-full min-h-0 flex-col overflow-hidden"
    >
      {/* Hero strip */}
      <div className="shrink-0 border-b border-[var(--glass-border)] p-3">
        <div className="flex items-center gap-2">
          <span
            data-status-state-pill={statePill}
            className="mono rounded-control px-1.5 py-0.5 text-micro font-semibold uppercase tracking-[0.6px]"
            style={{ color: stateColor, border: `1px solid ${stateColor}`, background: "rgba(0,0,0,0.15)" }}
          >
            {statePill}
          </span>
          <span className="truncate text-body font-semibold text-[var(--text-primary)]">{bindingLabel}</span>
          <span className="mono ml-auto shrink-0 text-meta text-[var(--text-muted)]">{elapsedLabel}</span>
        </div>
        {(agentLabel || soulLabel) && (
          <div className="mono mt-1 flex gap-2 text-label text-[var(--text-secondary)]">
            {agentLabel && <span>agent: {agentLabel}</span>}
            {soulLabel && <span>soul: {soulLabel}</span>}
          </div>
        )}
        <div data-status-now-line="true" className="mt-1.5 truncate text-ui text-[var(--text-secondary)]">
          {nowLine}
        </div>
      </div>

      <div className="grid min-h-0 flex-1 grid-cols-[1fr_auto] overflow-hidden">
        {/* Activity feed */}
        <div data-status-activity-feed="true" data-status-milestone-count={milestones.length} className="min-h-0 overflow-auto p-2">
          {milestones.length === 0 ? (
            <EmptyLine>No activity yet</EmptyLine>
          ) : (
            <div className="flex flex-col gap-1">
              {[...milestones].reverse().map((observation, index) => {
                const tab = observationTab(observation);
                return (
                  <button
                    key={`${obsType(observation)}-${index}`}
                    type="button"
                    data-activity-row-type={obsType(observation)}
                    onClick={() => onNavigateTab(tab)}
                    className="rounded-panel border border-[var(--glass-border)] bg-[rgba(16,16,18,0.36)] px-2 py-1.5 text-left transition hover:border-[var(--glass-border-hi)]"
                  >
                    <div className="mono text-micro font-semibold uppercase tracking-[0.7px] text-[var(--mode-accent)]">
                      {obsType(observation)}
                    </div>
                    <div className="truncate text-meta text-[var(--text-secondary)]">
                      {nowLineForObservation(observation)}
                    </div>
                  </button>
                );
              })}
            </div>
          )}
        </div>

        {/* Meters rail */}
        {tokensUsed !== null && tokensUsed > 0 && (
          <div data-status-meters-rail="true" className="w-[86px] shrink-0 border-l border-[var(--glass-border)] p-2">
            <div className="mono mb-1 text-micro font-semibold uppercase tracking-[0.6px] text-[var(--text-muted)]">Tokens</div>
            <div className="mono text-ui font-semibold text-[var(--text-primary)]">{tokensUsed.toLocaleString()}</div>
            {tokensMax !== null && tokensMax > 0 && (
              <div className="mt-1 h-1 overflow-hidden rounded-full bg-[rgba(255,255,255,0.08)]">
                <div
                  className="h-full bg-[var(--mode-accent)]"
                  style={{ width: `${Math.min(100, Math.round((tokensUsed / tokensMax) * 100))}%` }}
                />
              </div>
            )}
          </div>
        )}
      </div>

      {/* Raw status disclosure — every event (including diagnostics filtered out
          of the feed above) is preserved here, never removed from view. */}
      <details data-status-raw-disclosure="true" className="shrink-0 border-t border-[var(--glass-border)] px-3 py-1.5">
        <summary className="mono cursor-pointer text-label font-semibold uppercase tracking-[0.6px] text-[var(--text-muted)]">
          Raw status ({observations.length})
        </summary>
        <div className="mono mt-1.5 max-h-[220px] overflow-auto rounded-control border border-[var(--glass-border)] bg-[rgba(16,16,18,0.5)] p-2 text-label text-[var(--text-secondary)]">
          <div className="mb-1.5 text-micro font-semibold uppercase tracking-[0.6px] text-[var(--text-muted)]">Latest status</div>
          <pre className="whitespace-pre-wrap break-all">{JSON.stringify(statusObservation, null, 2)}</pre>
          {observations.length > 0 && (
            <div data-status-raw-events="true">
              <div className="mb-1 mt-2 text-micro font-semibold uppercase tracking-[0.6px] text-[var(--text-muted)]">
                All events ({observations.length})
              </div>
              <div className="flex flex-col gap-0.5">
                {[...observations].reverse().map((observation, index) => (
                  <div key={`raw-${index}`} data-status-raw-event-type={obsType(observation)} className="flex gap-2 border-b border-[rgba(255,255,255,0.04)] py-0.5">
                    <span className="shrink-0 text-[var(--mode-accent)] opacity-70">{obsType(observation) || "—"}</span>
                    <span className="min-w-0 flex-1 truncate">{nowLineForObservation(observation)}</span>
                  </div>
                ))}
              </div>
            </div>
          )}
        </div>
      </details>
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
          <div key={`${obsString(observation, "path")}-${index}`} className="overflow-hidden rounded-panel border border-[var(--glass-border)] bg-[rgba(16,16,18,0.46)]">
            <div className="mono flex h-8 items-center gap-2 border-b border-[var(--glass-border)] px-3 text-meta text-[var(--text-secondary)]">
              <FileText size={11} className="text-[var(--mode-accent)]" />
              <span className="min-w-0 flex-1 truncate">{obsString(observation, "path") || "code activity"}</span>
              <span className="uppercase">{obsString(observation, "mode") || "stream"}</span>
            </div>
            {obsString(observation, "mode") === "diff" ? (
              <div className="mono overflow-x-auto p-3 text-meta leading-[1.55]">
                {nestedArray(observation, "oldLines").map((line) => (
                  <div key={`old-${line}`} className="w-max min-w-full whitespace-pre text-[var(--status-red)]">{line}</div>
                ))}
                {nestedArray(observation, "newLines").map((line) => (
                  <div key={`new-${line}`} className="w-max min-w-full whitespace-pre text-[var(--status-green)]">{line}</div>
                ))}
              </div>
            ) : (
              <pre className="mono m-0 overflow-auto whitespace-pre p-3 text-meta leading-[1.55] text-[var(--text-secondary)]">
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
      className="h-full overflow-auto bg-[rgba(10,10,12,0.7)] p-3"
    >
      <div className="mono mb-2 text-label font-semibold uppercase tracking-[1.4px] text-[var(--text-muted)]">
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
            const stdout = obsString(observation, "stdout") || obsString(observation, "stdoutSummary");
            const stderr = obsString(observation, "stderr") || obsString(observation, "stderrSummary");
            return (
              <div
                key={`${obsString(observation, "command")}-${index}`}
                className={`rounded-panel border p-3 ${failed ? "border-[rgba(217,85,85,0.28)] bg-[rgba(217,85,85,0.08)]" : "border-[var(--glass-border)] bg-[rgba(16,16,18,0.5)]"}`}
              >
                <div className={`flex items-center gap-2 text-meta ${failed ? "text-[var(--status-red)]" : "text-[var(--mode-accent)]"}`}>
                  <Terminal size={12} />
                  <span className="mono min-w-0 flex-1 truncate">{obsString(observation, "command")}</span>
                  <span className={`mono ${failed ? "text-[var(--status-red)]" : "text-[var(--text-muted)]"}`}>
                    {failed ? "Command Failed" : status || "pending"}
                    {exitCode !== null ? ` · exit ${exitCode}` : ""}
                  </span>
                </div>
                {stdout.trim() !== "" && (
                  <pre className="mono mt-2 max-h-[130px] overflow-auto whitespace-pre-wrap text-meta leading-[1.55] text-[var(--text-secondary)]">
                    {stdout}
                  </pre>
                )}
                {stderr.trim() !== "" && (
                  <pre className="mono mt-2 max-h-[130px] overflow-auto whitespace-pre-wrap text-meta leading-[1.55] text-[var(--status-red)]">
                    {stderr}
                  </pre>
                )}
                {stdout.trim() === "" && stderr.trim() === "" && (
                  <pre className="mono mt-2 max-h-[130px] overflow-auto whitespace-pre-wrap text-meta leading-[1.55] text-[var(--text-secondary)]">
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
      className={
        live
          ? "grid h-full grid-rows-[1fr] overflow-hidden"
          : "grid h-full grid-rows-[minmax(180px,1fr)_auto] overflow-hidden"
      }
    >
      <div className="min-h-0 overflow-hidden p-3">
        <HistoricalBrowserShot observation={observations[0]} />
      </div>
      {/* Screenshot history belongs to the old capture-based browser; the live
          surface is the page itself, so there is nothing to list beneath it. */}
      <div hidden={live} className="max-h-[150px] overflow-auto border-t border-[var(--glass-border)] p-3">
        <div className="mono mb-2 text-label font-semibold uppercase tracking-[1.4px] text-[var(--text-muted)]">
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
      className={`overflow-hidden rounded-panel border border-[var(--glass-border)] bg-[rgba(16,16,18,0.48)] ${compact ? "min-h-[80px]" : "h-full min-h-[220px]"}`}
    >
      {png ? (
        <img src={`data:image/png;base64,${png}`} alt="" className="h-full w-full object-contain" />
      ) : (
        <div className="flex h-full items-center justify-center p-4 text-center">
          <span className="mono text-meta uppercase tracking-[1px] text-[var(--text-muted)]">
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
  // Contiguous streamed chunks of the same request collapse into one live block
  // rather than a card per token.
  const blocks = useMemo(() => coalesceReasoning(observations), [observations]);
  const reasoningScrollRef = useRef<HTMLDivElement | null>(null);
  const followReasoningBottomRef = useRef(live);
  const previousReasoningLiveRef = useRef(live);
  const userReasoningScrollIntentRef = useRef(false);
  const markReasoningUserScroll = () => {
    userReasoningScrollIntentRef.current = true;
  };
  const handleReasoningScroll = () => {
    const element = reasoningScrollRef.current;
    if (!element || !userReasoningScrollIntentRef.current) return;
    userReasoningScrollIntentRef.current = false;
    const distanceFromBottom = element.scrollHeight - element.scrollTop - element.clientHeight;
    followReasoningBottomRef.current = distanceFromBottom < 24;
  };
  useEffect(() => {
    // A newly opened/started live stream should begin at the tail. Once the
    // user scrolls away, staying live must not steal the viewport back.
    if (live && !previousReasoningLiveRef.current) {
      followReasoningBottomRef.current = true;
    }
    previousReasoningLiveRef.current = live;
  }, [live]);
  useEffect(() => {
    if (!live || !followReasoningBottomRef.current) return;
    const element = reasoningScrollRef.current;
    if (element) element.scrollTop = element.scrollHeight;
  }, [blocks, live]);
  return (
    <div
      ref={reasoningScrollRef}
      data-viewport-reasoning-tab="true"
      data-reasoning-scroll
      data-reasoning-live={live && blocks.length > 0}
      data-reasoning-historical={historical && blocks.length > 0}
      data-reasoning-block-count={blocks.length}
      data-authoritative-context="false"
      data-excluded-from-context="T-08"
      onScroll={handleReasoningScroll}
      onWheel={markReasoningUserScroll}
      onTouchMove={markReasoningUserScroll}
      onPointerDown={markReasoningUserScroll}
      className="h-full overflow-auto p-3"
    >
      {blocks.length === 0 ? (
        <EmptyLine>No reasoning observations</EmptyLine>
      ) : (
        <div className="flex flex-col gap-2">
          {blocks.map((block, index) => {
            const isLive = live && index === blocks.length - 1;
            return (
              <div
                key={block.key || `reasoning-${index}`}
                data-reasoning-block={block.key || index}
                data-reasoning-block-chunks={block.chunks}
                data-reasoning-block-live={isLive}
                className="rounded-panel border border-[var(--glass-border)] bg-[rgba(28,28,32,0.36)] px-3 py-2"
              >
                <div className="mono mb-1 flex items-center gap-2 text-label font-semibold uppercase tracking-[1.1px] text-[var(--accent-gold)]">
                  <span>Reasoning</span>
                  {isLive && (
                    <span className="rounded-control border border-[var(--mode-accent)] px-1 py-px text-micro tracking-[0.4px] text-[var(--mode-accent)]">
                      Live
                    </span>
                  )}
                </div>
                <p className="m-0 whitespace-pre-wrap text-body leading-[1.55] text-[var(--text-secondary)]">
                  {block.content || "…"}
                </p>
              </div>
            );
          })}
        </div>
      )}
    </div>
  );
}

function EmptyLine({ children }: { children: ReactNode }) {
  return (
    <div className="mono rounded-panel border border-[var(--glass-border)] bg-[rgba(16,16,18,0.36)] px-3 py-2 text-meta text-[var(--text-muted)]">
      {children}
    </div>
  );
}
