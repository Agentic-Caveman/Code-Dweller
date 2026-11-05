import { useEffect, useRef, useState } from "react";
import {
  AlertTriangle,
  Ban,
  CheckCircle2,
  ChevronDown,
  ChevronRight,
  Clock,
  LoaderCircle,
  XCircle,
} from "lucide-react";
import { describeError } from "../lib/describeError";
import { cn } from "../lib/cn";
import { listenExecutionEvents } from "../ipc/executionStream";
import {
  cancelBackgroundCommandJob,
  getBackgroundCommandJobSnapshot,
  listBackgroundCommandJobs,
  readBackgroundCommandOutput,
  type BackgroundCommandOutputDetails,
  type BackgroundCommandOutputPage,
  type BackgroundCommandUiJob,
  type BackgroundCommandSnapshot,
  type BackgroundCommandStatus,
} from "../ipc/backgroundCommandJobs";

const STATUS_META: Record<BackgroundCommandStatus, { label: string; className: string; Icon: typeof Clock }> = {
  starting: {
    label: "starting",
    className: "border-[rgba(168,166,158,0.28)] bg-[rgba(168,166,158,0.08)] text-[var(--text-secondary)]",
    Icon: Clock,
  },
  running: {
    label: "running",
    className: "border-[rgba(var(--mode-accent-rgb),0.34)] bg-[rgba(231,229,224,0.11)] text-[var(--mode-accent)]",
    Icon: LoaderCircle,
  },
  completed: {
    label: "completed",
    className: "border-[rgba(78,201,139,0.34)] bg-[rgba(78,201,139,0.08)] text-[var(--status-green)]",
    Icon: CheckCircle2,
  },
  failed: {
    label: "failed",
    className: "border-[rgba(217,85,85,0.36)] bg-[rgba(217,85,85,0.08)] text-[var(--status-red)]",
    Icon: XCircle,
  },
  cancelled: {
    label: "cancelled",
    className: "border-[rgba(168,166,158,0.28)] bg-[rgba(168,166,158,0.08)] text-[var(--text-secondary)]",
    Icon: Ban,
  },
  lost: {
    label: "outcome unknown",
    className: "border-[rgba(224,130,48,0.38)] bg-[rgba(224,130,48,0.1)] text-[var(--status-amber)]",
    Icon: AlertTriangle,
  },
};

const HISTORY_STATUSES = new Set<BackgroundCommandStatus>(["completed", "failed", "cancelled", "lost"]);

type StreamCursors = { stdoutCursor: number; stderrCursor: number };
type OutputView = {
  open: boolean;
  loading: boolean;
  error: string | null;
  cursor: StreamCursors;
  previous: StreamCursors[];
  metadata: BackgroundCommandSnapshot | null;
  page: BackgroundCommandOutputPage | null;
};

function durationLabel(durationMs: number): string {
  const seconds = Math.floor(Math.max(0, durationMs) / 1000);
  if (seconds < 60) return seconds === 0 ? "under 1s" : `${seconds}s`;
  const minutes = Math.floor(seconds / 60);
  const remainder = seconds % 60;
  return remainder === 0 ? `${minutes}m` : `${minutes}m ${remainder}s`;
}

function timestampLabel(timestamp: string): string {
  const date = new Date(timestamp);
  return Number.isNaN(date.getTime()) ? timestamp : date.toLocaleString();
}

function JobRow({
  job,
  onCancel,
  cancelling,
  cancelRequested,
  cancelError,
  output,
  onToggleOutput,
  onNextOutputPage,
  onPreviousOutputPage,
  onRefreshOutput,
}: {
  job: BackgroundCommandUiJob;
  onCancel?: (job: BackgroundCommandUiJob) => void;
  cancelling?: boolean;
  cancelRequested?: boolean;
  cancelError?: string;
  output?: OutputView;
  onToggleOutput: (job: BackgroundCommandUiJob) => void | Promise<void>;
  onNextOutputPage: (job: BackgroundCommandUiJob) => void | Promise<void>;
  onPreviousOutputPage: (job: BackgroundCommandUiJob) => void | Promise<void>;
  onRefreshOutput: (job: BackgroundCommandUiJob) => void | Promise<void>;
}) {
  const status = STATUS_META[job.status];
  const Icon = status.Icon;
  const outputDetails: BackgroundCommandOutputDetails | undefined = output?.metadata?.outputDetails;
  const hasMoreOutput = Boolean(output?.page?.hasMoreStdout || output?.page?.hasMoreStderr);
  return (
    <article
      data-background-job={job.handle}
      data-background-job-status={job.status}
      className="space-y-2 rounded-lg border border-[var(--glass-border)] bg-[rgba(16,16,18,0.28)] px-3 py-2.5"
    >
      <div className="flex min-w-0 items-start gap-2">
        <div className="min-w-0 flex-1">
          <div className="truncate text-body font-medium text-[var(--text-primary)]" title={job.command}>{job.command}</div>
          <div className="mt-1 flex min-w-0 flex-wrap gap-x-2 gap-y-0.5 text-label text-[var(--text-muted)]">
            {job.workspace && <span className="max-w-full truncate" title={job.workspace}>{job.workspace}</span>}
            <span data-background-duration={job.durationMs}>{durationLabel(job.durationMs)}</span>
            {job.exitCode !== null && <span>exit {job.exitCode}</span>}
          </div>
        </div>
        <span className={cn("mono inline-flex shrink-0 items-center gap-1 rounded-control border px-2 py-0.5 text-label font-semibold uppercase", status.className)}>
          <Icon size={10} className={job.status === "running" || job.status === "starting" ? "animate-spin" : undefined} />
          {status.label}
        </span>
      </div>
      <div className="flex flex-wrap gap-x-3 gap-y-1 text-label text-[var(--text-muted)]">
        <span data-background-job-started-at={job.startedAt}>Started {timestampLabel(job.startedAt)}</span>
        {job.finishedAt && <span data-background-job-finished-at={job.finishedAt}>Finished {timestampLabel(job.finishedAt)}</span>}
      </div>
      <div className="space-y-2">
        <button
          type="button"
          data-background-output-toggle={job.handle}
          aria-expanded={Boolean(output?.open)}
          onClick={() => onToggleOutput(job)}
          className="rounded-control border border-[var(--glass-border)] px-2 py-1 text-label text-[var(--text-secondary)] transition hover:bg-[rgba(255,255,255,0.06)]"
        >
          Output
        </button>
        {output?.open && (
          <div data-background-output-panel={job.handle} className="space-y-2 rounded-control border border-[var(--glass-border)] px-2 py-2">
            <div className="space-y-1 text-label text-[var(--text-muted)]">
              <div data-background-output-metadata="stdout">
                stdout · {outputDetails?.stdoutBytes ?? job.stdoutBytes} bytes · {outputDetails?.stdoutArtifactRef ?? job.stdoutArtifactRef ?? "retained output path pending"}
              </div>
              <div data-background-output-metadata="stderr">
                stderr · {outputDetails?.stderrBytes ?? job.stderrBytes} bytes · {outputDetails?.stderrArtifactRef ?? job.stderrArtifactRef ?? "retained output path pending"}
              </div>
              {outputDetails && <div>{outputDetails.complete ? "Output retained" : "Output is still being written"} · page {output.previous.length + 1}</div>}
            </div>
            {output.loading && <div role="status" className="mono text-label text-[var(--text-muted)]">Loading output…</div>}
            {output.error && <div role="alert" className="text-label text-[var(--status-red)]">Could not load output: {output.error}</div>}
            {output.page?.stdout && <pre data-background-output-stream="stdout" className="mono max-h-40 overflow-auto whitespace-pre-wrap break-words rounded-control bg-[rgba(16,16,18,0.3)] px-2 py-1.5 text-label text-[var(--text-primary)]">{output.page.stdout}</pre>}
            {output.page?.stderr && <pre data-background-output-stream="stderr" className="mono max-h-40 overflow-auto whitespace-pre-wrap break-words rounded-control bg-[rgba(16,16,18,0.3)] px-2 py-1.5 text-label text-[var(--status-red)]">{output.page.stderr}</pre>}
            {output.page && !output.page.stdout && !output.page.stderr && !hasMoreOutput && (
              <div data-background-output-empty className="text-label text-[var(--text-muted)]">No output has been recorded yet.</div>
            )}
            {outputDetails && (
              <div className="flex flex-wrap gap-2">
                {output.previous.length > 0 && (
                  <button type="button" data-background-output-previous={job.handle} disabled={output.loading} onClick={() => onPreviousOutputPage(job)} className="text-label text-[var(--text-secondary)] hover:text-[var(--text-primary)] disabled:opacity-60">Previous page</button>
                )}
                {hasMoreOutput && (
                  <button type="button" data-background-output-next={job.handle} disabled={output.loading} onClick={() => onNextOutputPage(job)} className="text-label text-[var(--text-secondary)] hover:text-[var(--text-primary)] disabled:opacity-60">Next page</button>
                )}
                {!hasMoreOutput && (job.status === "running" || job.status === "starting") && (
                  <button type="button" data-background-output-refresh={job.handle} disabled={output.loading} onClick={() => onRefreshOutput(job)} className="text-label text-[var(--text-secondary)] hover:text-[var(--text-primary)] disabled:opacity-60">Refresh output</button>
                )}
              </div>
            )}
          </div>
        )}
      </div>
      {onCancel && (
        <div className="flex items-center gap-2">
          <button
            type="button"
            data-background-cancel={job.handle}
            aria-label={`Cancel ${job.command}`}
            disabled={cancelling || cancelRequested}
            onClick={() => onCancel(job)}
            className="rounded-control border border-[var(--glass-border)] px-2 py-1 text-label text-[var(--text-secondary)] transition hover:bg-[rgba(255,255,255,0.06)] disabled:opacity-60"
          >
            {cancelling ? "Cancelling…" : cancelRequested ? "Cancellation requested" : "Cancel"}
          </button>
          {cancelError && <span role="alert" className="text-label text-[var(--status-red)]">{cancelError}</span>}
        </div>
      )}
    </article>
  );
}

export function BackgroundTasksSection({
  sessionId,
  workspace,
  onScrollChange,
}: {
  sessionId: string | null;
  workspace: string | null;
  onScrollChange?: (scroll: boolean) => void;
}) {
  const scopeIdentity = `${sessionId ?? ""}\u0000${workspace ?? ""}`;
  const scopeRef = useRef(scopeIdentity);
  scopeRef.current = scopeIdentity;
  const [snapshot, setSnapshot] = useState<Awaited<ReturnType<typeof listBackgroundCommandJobs>> | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [bridgeError, setBridgeError] = useState<string | null>(null);
  const [historyOpen, setHistoryOpen] = useState(false);
  const [cancellingHandles, setCancellingHandles] = useState<Set<string>>(() => new Set());
  const [cancelRequestedHandles, setCancelRequestedHandles] = useState<Set<string>>(() => new Set());
  const [cancelErrors, setCancelErrors] = useState<Record<string, string>>({});
  const [outputs, setOutputs] = useState<Record<string, OutputView>>({});

  useEffect(() => {
    let disposed = false;
    let inFlight = false;
    scopeRef.current = scopeIdentity;
    setSnapshot(null);
    setLoadError(null);
    setBridgeError(null);
    setHistoryOpen(false);
    setCancellingHandles(new Set());
    setCancelRequestedHandles(new Set());
    setCancelErrors({});
    setOutputs({});
    if (!sessionId) return () => { disposed = true; };

    const refresh = async () => {
      if (inFlight) return;
      inFlight = true;
      try {
        const next = await listBackgroundCommandJobs(sessionId, workspace ?? undefined);
        if (disposed) return;
        setSnapshot(next);
        setLoadError(null);
        const runningHandles = new Set(next.jobs
          .filter((job) => job.status === "starting" || job.status === "running")
          .map((job) => job.handle));
        setCancelRequestedHandles((current) => new Set([...current].filter((handle) => runningHandles.has(handle))));
      } catch (error) {
        if (!disposed) setLoadError(describeError(error));
      } finally {
        inFlight = false;
      }
    };

    void refresh();
    let unlisten: (() => void) | undefined;
    void listenExecutionEvents((event) => {
      const eventSessionId = typeof event.sessionId === "string"
        ? event.sessionId
        : typeof event.session_id === "string" ? event.session_id : null;
      if (eventSessionId && eventSessionId !== sessionId) return;
      if (["toolStarted", "toolExecuted", "toolExecutionDenied", "permissionRequested", "permissionResolved", "permissionTimedOut"].includes(event.type)) {
        void refresh();
      }
    }).then((stop) => {
      if (disposed) stop();
      else unlisten = stop;
    }).catch((error) => {
      if (!disposed) setBridgeError(describeError(error));
    });
    // ponytail: 2s snapshots keep durations runtime-authoritative between lifecycle events.
    const timer = globalThis.setInterval(() => void refresh(), 2_000);
    return () => {
      disposed = true;
      globalThis.clearInterval(timer);
      unlisten?.();
      if (scopeRef.current === scopeIdentity) scopeRef.current = "";
    };
  }, [sessionId, workspace, scopeIdentity]);

  const activeJobs = snapshot?.jobs.filter((job) => job.status === "starting" || job.status === "running") ?? [];
  const historyJobs = snapshot?.jobs.filter((job) => HISTORY_STATUSES.has(job.status)) ?? [];
  const hasHistory = Boolean(snapshot?.hasEverBackgrounded || historyJobs.length);
  const visible = Boolean(loadError || bridgeError || activeJobs.length || historyJobs.length || snapshot?.hasHistory || snapshot?.hasEverBackgrounded);

  useEffect(() => {
    onScrollChange?.(activeJobs.length > 3 || historyOpen);
  }, [activeJobs.length, historyOpen, onScrollChange]);

  if (!visible) return null;

  const loadOutput = async (job: BackgroundCommandUiJob, cursor: StreamCursors, previous: StreamCursors[]) => {
    if (!sessionId) return;
    const requestScope = scopeIdentity;
    setOutputs((current) => ({
      ...current,
      [job.handle]: {
        open: true,
        loading: true,
        error: null,
        cursor,
        previous,
        metadata: current[job.handle]?.metadata ?? null,
        page: current[job.handle]?.page ?? null,
      },
    }));
    try {
      let metadata = outputs[job.handle]?.metadata ?? null;
      if (!metadata) {
        metadata = await getBackgroundCommandJobSnapshot(sessionId, job.requestId, job.handle);
        if (scopeRef.current !== requestScope) return;
        setOutputs((current) => ({
          ...current,
          [job.handle]: { ...current[job.handle], open: true, metadata },
        }));
      }
      const page = await readBackgroundCommandOutput(
        sessionId,
        job.requestId,
        job.handle,
        cursor.stdoutCursor,
        cursor.stderrCursor,
      );
      if (scopeRef.current !== requestScope) return;
      setOutputs((current) => ({
        ...current,
        [job.handle]: { ...current[job.handle], open: true, loading: false, error: null, cursor, previous, metadata, page },
      }));
    } catch (error) {
      if (scopeRef.current !== requestScope) return;
      setOutputs((current) => ({
        ...current,
        [job.handle]: { ...current[job.handle], open: true, loading: false, error: describeError(error) },
      }));
    }
  };

  const toggleOutput = async (job: BackgroundCommandUiJob) => {
    const current = outputs[job.handle];
    if (current?.open) {
      setOutputs((state) => ({ ...state, [job.handle]: { ...state[job.handle], open: false } }));
      return;
    }
    if (current?.page) {
      setOutputs((state) => ({ ...state, [job.handle]: { ...state[job.handle], open: true } }));
      return;
    }
    await loadOutput(job, { stdoutCursor: 0, stderrCursor: 0 }, []);
  };

  const nextOutputPage = async (job: BackgroundCommandUiJob) => {
    const current = outputs[job.handle];
    if (!current?.page) return;
    await loadOutput(job, {
      stdoutCursor: current.page.nextStdoutCursor,
      stderrCursor: current.page.nextStderrCursor,
    }, [...current.previous, current.cursor]);
  };

  const previousOutputPage = async (job: BackgroundCommandUiJob) => {
    const current = outputs[job.handle];
    if (!current || current.previous.length === 0) return;
    await loadOutput(job, current.previous[current.previous.length - 1], current.previous.slice(0, -1));
  };

  const refreshOutput = async (job: BackgroundCommandUiJob) => {
    const current = outputs[job.handle];
    if (!current?.page) return;
    await loadOutput(job, {
      stdoutCursor: current.page.nextStdoutCursor,
      stderrCursor: current.page.nextStderrCursor,
    }, [...current.previous, current.cursor]);
  };

  const cancel = async (job: BackgroundCommandUiJob) => {
    if (!sessionId || cancellingHandles.has(job.handle) || cancelRequestedHandles.has(job.handle)) return;
    const requestScope = scopeIdentity;
    setCancelErrors((current) => ({ ...current, [job.handle]: "" }));
    setCancellingHandles((current) => new Set(current).add(job.handle));
    try {
      const accepted = await cancelBackgroundCommandJob(sessionId, job.requestId, job.handle);
      if (scopeRef.current !== requestScope) return;
      if (!accepted) {
        setCancelErrors((current) => ({ ...current, [job.handle]: "This task could not be cancelled." }));
      } else {
        setCancelRequestedHandles((current) => new Set(current).add(job.handle));
      }
    } catch (error) {
      if (scopeRef.current === requestScope) {
        setCancelErrors((current) => ({ ...current, [job.handle]: `Could not cancel task: ${describeError(error)}` }));
      }
    } finally {
      if (scopeRef.current === requestScope) {
        setCancellingHandles((current) => {
          const next = new Set(current);
          next.delete(job.handle);
          return next;
        });
      }
    }
  };

  return (
    <section data-workspace-background-tasks="true" className="space-y-0.5">
      <header className="flex h-10 min-w-0 items-center gap-2 px-2">
        <span className="truncate text-body text-[var(--text-secondary)]">Background Tasks</span>
        {activeJobs.length > 0 && <span className="ml-auto shrink-0 text-body text-[var(--mode-accent)]">{activeJobs.length} active</span>}
      </header>
      <div className="space-y-2 px-2 pb-2">
        {loadError && <div role="alert" className="rounded-lg border border-[rgba(217,85,85,0.36)] px-2 py-1.5 text-label text-[var(--status-red)]">Background tasks could not be loaded: {loadError}</div>}
        {bridgeError && <div role="alert" className="rounded-lg border border-[rgba(217,85,85,0.36)] px-2 py-1.5 text-label text-[var(--status-red)]">Live background task updates could not be subscribed to: {bridgeError}</div>}
        {activeJobs.map((job) => (
          <JobRow
            key={job.handle}
            job={job}
            onCancel={cancel}
            cancelling={cancellingHandles.has(job.handle)}
            cancelRequested={cancelRequestedHandles.has(job.handle)}
            cancelError={cancelErrors[job.handle] || undefined}
            output={outputs[job.handle]}
            onToggleOutput={toggleOutput}
            onNextOutputPage={nextOutputPage}
            onPreviousOutputPage={previousOutputPage}
            onRefreshOutput={refreshOutput}
          />
        ))}
        {hasHistory && (
          <>
            <button
              type="button"
              data-background-history-toggle="true"
              aria-expanded={historyOpen}
              onClick={() => setHistoryOpen((open) => !open)}
              className="flex h-9 items-center gap-1.5 px-2 text-left text-body text-[var(--text-muted)] hover:text-[var(--text-secondary)]"
            >
              {historyOpen ? <ChevronDown size={13} /> : <ChevronRight size={13} />}
              History{historyJobs.length > 0 ? ` · ${historyJobs.length}` : ""}
            </button>
            {historyOpen && historyJobs.length === 0 && <div data-background-history-empty className="px-2 text-label text-[var(--text-muted)]">No retained background task records.</div>}
            {historyOpen && historyJobs.map((job) => (
              <JobRow
                key={job.handle}
                job={job}
                output={outputs[job.handle]}
                onToggleOutput={toggleOutput}
                onNextOutputPage={nextOutputPage}
                onPreviousOutputPage={previousOutputPage}
                onRefreshOutput={refreshOutput}
              />
            ))}
          </>
        )}
      </div>
    </section>
  );
}
