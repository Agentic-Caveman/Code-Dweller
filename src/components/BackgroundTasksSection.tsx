import { useEffect, useRef, useState } from "react";
import {
  AlertTriangle,
  Ban,
  CheckCircle2,
  ChevronDown,
  ChevronRight,
  Clock,
  Copy,
  Check,
  LoaderCircle,
  XCircle,
} from "lucide-react";
import { describeError } from "../lib/describeError";
import { cn } from "../lib/cn";
import { WrapToggleButton } from "./ui/WrapToggleButton";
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

export const BACKGROUND_TASK_OPEN_EVENT = "workspace-open-background-task";

export interface BackgroundTaskOpenDetail {
  sessionId: string;
  handle: string;
}

type PendingBackgroundTaskOpen = {
  detail: BackgroundTaskOpenDetail;
  resolve: (opened: boolean) => void;
  timeoutId: ReturnType<typeof globalThis.setTimeout>;
};

const pendingBackgroundTaskOpens = new Map<string, PendingBackgroundTaskOpen>();
const pendingBackgroundTaskListeners = new Set<() => void>();
const PENDING_OPEN_TIMEOUT_MS = 2_000;

function normalizedBackgroundTaskOpen(detail: BackgroundTaskOpenDetail): BackgroundTaskOpenDetail | null {
  const sessionId = detail.sessionId.trim();
  const handle = detail.handle.trim();
  return sessionId && handle ? { sessionId, handle } : null;
}

/** The stable browser contract used by chat tool rows and other UI surfaces. */
export function requestOpenBackgroundTask(detail: BackgroundTaskOpenDetail): boolean {
  const normalized = normalizedBackgroundTaskOpen(detail);
  if (!normalized || typeof window === "undefined") return false;
  window.dispatchEvent(new CustomEvent<BackgroundTaskOpenDetail>(BACKGROUND_TASK_OPEN_EVENT, {
    detail: normalized,
  }));
  return true;
}

/** Internal handoff that survives navigation to the owning main session. */
export function queueBackgroundTaskOpen(
  detail: BackgroundTaskOpenDetail,
  surfaceSessionId = detail.sessionId,
): Promise<boolean> {
  const normalized = normalizedBackgroundTaskOpen(detail);
  const surface = surfaceSessionId.trim();
  if (!normalized || !surface) return Promise.resolve(false);
  const previous = pendingBackgroundTaskOpens.get(surface);
  if (previous) {
    globalThis.clearTimeout(previous.timeoutId);
    previous.resolve(false);
  }
  return new Promise((resolve) => {
    let pending: PendingBackgroundTaskOpen;
    const timeoutId = globalThis.setTimeout(() => {
      if (pendingBackgroundTaskOpens.get(surface) !== pending) return;
      pendingBackgroundTaskOpens.delete(surface);
      resolve(false);
    }, PENDING_OPEN_TIMEOUT_MS);
    pending = { detail: normalized, resolve, timeoutId };
    pendingBackgroundTaskOpens.set(surface, pending);
    for (const listener of pendingBackgroundTaskListeners) listener();
  });
}

export function takePendingBackgroundTaskOpen(surfaceSessionId: string): BackgroundTaskOpenDetail | null {
  const surface = surfaceSessionId.trim();
  if (!surface) return null;
  const pending = pendingBackgroundTaskOpens.get(surface);
  if (!pending) return null;
  pendingBackgroundTaskOpens.delete(surface);
  globalThis.clearTimeout(pending.timeoutId);
  globalThis.setTimeout(() => pending.resolve(true), 0);
  return pending.detail;
}

export function subscribePendingBackgroundTaskOpens(listener: () => void): () => void {
  pendingBackgroundTaskListeners.add(listener);
  return () => pendingBackgroundTaskListeners.delete(listener);
}

/** Legacy jobs without model metadata get a neutral executable-family label,
 * never a guessed task purpose or a raw command in the heading. */
function jobTitle(job: BackgroundCommandUiJob): string {
  const title = job.activityTitle?.trim();
  if (title) return title;
  const executable = /^(?:"([^"]+)"|'([^']+)'|(\S+))/.exec(job.command.trim());
  const name = (executable?.[1] ?? executable?.[2] ?? executable?.[3] ?? "")
    .split(/[\\/]/).pop()?.toLowerCase().replace(/\.exe$/, "");
  if (name && /^(python(?:3(?:\.\d+)?)?|py)$/.test(name)) return "Python command";
  const families: Record<string, string> = {
    bun: "Bun", node: "Node.js", npm: "npm", pnpm: "pnpm", yarn: "Yarn",
    cargo: "Cargo", git: "Git", powershell: "PowerShell", pwsh: "PowerShell",
    cmd: "Command Prompt", bash: "Bash", sh: "Shell", wsl: "WSL",
  };
  return name && Object.prototype.hasOwnProperty.call(families, name) ? `${families[name]} command` : "Shell command";
}

function ExecutedCommand({ job }: { job: BackgroundCommandUiJob }) {
  const [expanded, setExpanded] = useState(false);
  const [wrap, setWrap] = useState(false);
  const [copyStatus, setCopyStatus] = useState<"idle" | "copied" | "failed">("idle");
  useEffect(() => {
    if (copyStatus === "idle") return;
    const timer = globalThis.setTimeout(() => setCopyStatus("idle"), 1500);
    return () => globalThis.clearTimeout(timer);
  }, [copyStatus]);
  const copy = async () => {
    try {
      await navigator.clipboard.writeText(job.command);
      setCopyStatus("copied");
    } catch {
      setCopyStatus("failed");
    }
  };
  return (
    <div className="min-w-0 shrink-0 overflow-hidden rounded-control border border-[var(--glass-border)]">
      <div className="flex min-w-0 items-center gap-2 px-3 py-2">
        <button type="button" data-background-command-toggle={job.handle}
          aria-expanded={expanded} onClick={() => setExpanded((value) => !value)}
          className="flex min-w-0 flex-1 items-center gap-2 text-left text-label font-medium text-[var(--text-primary)]">
          {expanded ? <ChevronDown size={14} /> : <ChevronRight size={14} />}
          Executed command
        </button>
        {expanded && <>
          <WrapToggleButton dataKey="background-command-wrap" wrap={wrap} onToggle={() => setWrap((value) => !value)} />
          <button type="button" data-background-command-copy={job.handle} onClick={copy}
            title={copyStatus === "failed" ? "Copy failed" : copyStatus === "copied" ? "Copied command" : "Copy command"}
            aria-label={copyStatus === "copied" ? "Copied command" : "Copy command"}
            className="shrink-0 rounded-control p-1 text-[var(--text-secondary)] hover:text-[var(--text-primary)]">
            {copyStatus === "copied" ? <Check size={14} /> : <Copy size={14} />}
          </button>
        </>}
      </div>
      {expanded && <div data-background-command-viewport={job.handle}
        className="max-h-[min(40vh,480px)] min-w-0 overflow-auto border-t border-[var(--glass-border)] bg-[rgba(9,9,12,0.7)] p-3">
        <pre data-background-command-text={job.handle}
          className={cn("mono m-0 text-label leading-relaxed text-[var(--text-primary)]",
            wrap ? "whitespace-pre-wrap [overflow-wrap:anywhere]" : "w-max min-w-full whitespace-pre")}>{job.command}</pre>
      </div>}
      {expanded && copyStatus === "failed" && <div role="alert" className="px-3 py-1 text-label text-[var(--status-red)]">Could not copy command.</div>}
    </div>
  );
}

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
const OUTPUT_PAGE_BYTES = 64 * 1024;
function initialOutputCursor(job: BackgroundCommandUiJob): StreamCursors {
  if (job.status === "failed" || job.status === "lost") {
    return {
      stdoutCursor: Math.max(0, job.stdoutBytes - OUTPUT_PAGE_BYTES),
      stderrCursor: Math.max(0, job.stderrBytes - OUTPUT_PAGE_BYTES),
    };
  }
  return { stdoutCursor: 0, stderrCursor: 0 };
}

type StreamCursors = { stdoutCursor: number; stderrCursor: number };
type OutputView = {
  open: boolean;
  loading: boolean;
  /** A running job advances automatically while viewing its newest page.
   *  Browsing earlier pages pauses follow until explicitly resumed. */
  followLive: boolean;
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
  const outputViewportRef = useRef<HTMLDivElement>(null);
  const initiallyScrolledToFailureRef = useRef(false);
  useEffect(() => {
    if (initiallyScrolledToFailureRef.current || !output?.open || !output.page
      || (job.status !== "failed" && job.status !== "lost")) return;
    const viewport = outputViewportRef.current;
    if (!viewport) return;
    // Failed command summaries are generally at the end of retained output.
    // The initial page is tail-first; position the viewport at that page's
    // end once, without overriding subsequent user navigation or scrolling.
    viewport.scrollTop = viewport.scrollHeight;
    initiallyScrolledToFailureRef.current = true;
  }, [job.status, output?.open, output?.page]);
  const hasMoreOutput = Boolean(output?.page && (
    output.page.hasMoreStdout || output.page.hasMoreStderr
    || output.page.nextStdoutCursor < job.stdoutBytes
    || output.page.nextStderrCursor < job.stderrBytes
  ));
  return (
    <article
      data-background-job={job.handle}
      data-background-job-status={job.status}
      className="flex h-full min-h-0 min-w-0 flex-col gap-3 p-4"
    >
      <div className="flex min-w-0 items-start gap-2">
        <div className="min-w-0 flex-1">
          <div data-background-job-title={job.handle} className="break-words text-body font-medium text-[var(--text-primary)]">{jobTitle(job)}</div>
          {job.agentIntent?.trim() && <p data-background-job-description={job.handle} className="mt-1 break-words text-label text-[var(--text-secondary)]">{job.agentIntent}</p>}
          <div data-background-primary-meta={job.handle} className="mt-1 flex min-w-0 flex-wrap gap-x-2 gap-y-0.5 text-label text-[var(--text-muted)]">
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
      <ExecutedCommand job={job} />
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
            <div className="flex flex-wrap items-center gap-3 text-label text-[var(--text-muted)]">
              <span data-background-output-metadata="stdout">stdout · {job.stdoutBytes.toLocaleString()} bytes</span>
              <span data-background-output-metadata="stderr">stderr · {job.stderrBytes.toLocaleString()} bytes</span>
              <span>{job.outputComplete ? "Output retained" : "Output streaming"}</span>
              {job.status === "failed" && <span>Showing latest failure output first</span>}
            </div>
            {output.loading && <div role="status" className="mono text-label text-[var(--text-muted)]">Loading output…</div>}
            {output.error && <div role="alert" className="text-label text-[var(--status-red)]">Could not load output: {output.error}</div>}
            <div ref={outputViewportRef} data-background-output-viewport={job.handle} className="max-h-[min(60vh,720px)] min-h-[160px] space-y-2 overflow-auto rounded-lg bg-[rgba(9,9,12,0.7)] p-3">
              {output.page?.stdout && <pre data-background-output-stream="stdout" className="mono m-0 whitespace-pre-wrap break-words text-label leading-relaxed text-[var(--text-primary)]">{output.page.stdout}</pre>}
              {output.page?.stderr && <pre data-background-output-stream="stderr" className="mono m-0 whitespace-pre-wrap break-words border-l-2 border-[var(--status-red)] pl-3 text-label leading-relaxed text-[var(--status-red)]">{output.page.stderr}</pre>}
            </div>
            {output.page && !output.page.stdout && !output.page.stderr && !hasMoreOutput && (
              <div data-background-output-empty className="text-label text-[var(--text-muted)]">No output has been recorded yet.</div>
            )}
            {outputDetails && (
              <div className="flex flex-wrap gap-2">
                {(output.previous.length > 0 || output.cursor.stdoutCursor > 0 || output.cursor.stderrCursor > 0) && (
                  <button type="button" data-background-output-previous={job.handle} disabled={output.loading} onClick={() => onPreviousOutputPage(job)} className="text-label text-[var(--text-secondary)] hover:text-[var(--text-primary)] disabled:opacity-60">Earlier output</button>
                )}
                {hasMoreOutput && (
                  <button type="button" data-background-output-next={job.handle} disabled={output.loading} onClick={() => onNextOutputPage(job)} className="text-label text-[var(--text-secondary)] hover:text-[var(--text-primary)] disabled:opacity-60">Later output</button>
                )}
                {(job.status === "running" || job.status === "starting") && (
                  <button type="button" data-background-output-refresh={job.handle} disabled={output.loading} onClick={() => onRefreshOutput(job)} className="text-label text-[var(--text-secondary)] hover:text-[var(--text-primary)] disabled:opacity-60">{output.followLive ? "Following live output" : "Follow live output"}</button>
                )}
              </div>
            )}
            <details className="text-label text-[var(--text-muted)]">
              <summary className="cursor-pointer">Technical details</summary>
              <div className="mt-2 break-all">Handle: {job.handle}</div>
              {job.workspace && <div data-background-technical-workspace={job.handle} className="break-all">Workspace: {job.workspace}</div>}
              {outputDetails?.stdoutArtifactRef && <div className="break-all">stdout file: {outputDetails.stdoutArtifactRef}</div>}
              {outputDetails?.stderrArtifactRef && <div className="break-all">stderr file: {outputDetails.stderrArtifactRef}</div>}
            </details>
          </div>
        )}
      </div>
      {onCancel && (
        <div className="flex items-center gap-2">
          <button
            type="button"
            data-background-cancel={job.handle}
            data-background-stop={job.handle}
            aria-label={`Stop ${jobTitle(job)}`}
            disabled={cancelling || cancelRequested}
            onClick={() => onCancel(job)}
            className="rounded-control border border-[var(--glass-border)] px-2 py-1 text-label text-[var(--text-secondary)] transition hover:bg-[rgba(255,255,255,0.06)] disabled:opacity-60"
          >
            {cancelling ? "Stopping…" : cancelRequested ? "Stop requested" : "Stop"}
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
  open = false,
  target = null,
}: {
  sessionId: string | null;
  workspace: string | null;
  open?: boolean;
  target?: BackgroundTaskOpenDetail | null;
}) {
  const scopeIdentity = `${sessionId ?? ""}\u0000${workspace ?? ""}`;
  const scopeRef = useRef(scopeIdentity);
  scopeRef.current = scopeIdentity;
  const [snapshot, setSnapshot] = useState<Awaited<ReturnType<typeof listBackgroundCommandJobs>> | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [bridgeError, setBridgeError] = useState<string | null>(null);
  const [historyOpen, setHistoryOpen] = useState(false);
  const [selectedHandle, setSelectedHandle] = useState<string | null>(null);
  const [cancellingHandles, setCancellingHandles] = useState<Set<string>>(() => new Set());
  const [cancelRequestedHandles, setCancelRequestedHandles] = useState<Set<string>>(() => new Set());
  const [cancelErrors, setCancelErrors] = useState<Record<string, string>>({});
  const [outputs, setOutputs] = useState<Record<string, OutputView>>({});
  const outputsRef = useRef(outputs);
  outputsRef.current = outputs;
  const snapshotRef = useRef(snapshot);
  snapshotRef.current = snapshot;
  const handledTargetRef = useRef<BackgroundTaskOpenDetail | null>(null);

  useEffect(() => {
    let disposed = false;
    let inFlight = false;
    scopeRef.current = scopeIdentity;
    handledTargetRef.current = null;
    setSnapshot(null);
    setLoadError(null);
    setBridgeError(null);
    setHistoryOpen(false);
    setSelectedHandle(null);
    setCancellingHandles(new Set());
    setCancelRequestedHandles(new Set());
    setCancelErrors({});
    setOutputs({});
    if (!open || !sessionId) return () => { disposed = true; };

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
  }, [open, sessionId, workspace, scopeIdentity]);

  // A backgrounded command continues emitting output after its original
  // tool call returns. Follow that stream in the open panel without requiring
  // manual Refresh clicks, while keeping earlier pages reachable on demand.
  useEffect(() => {
    if (!open || !sessionId) return;
    let disposed = false;
    let inFlight = false;
    const follow = async () => {
      if (inFlight) return;
      inFlight = true;
      try {
        for (const job of snapshotRef.current?.jobs ?? []) {
          const viewed = outputsRef.current[job.handle];
          if (!viewed?.open || !viewed.followLive || viewed.loading || !viewed.page) continue;
          const cursor = {
            stdoutCursor: viewed.page.nextStdoutCursor,
            stderrCursor: viewed.page.nextStderrCursor,
          };
          try {
            const page = await readBackgroundCommandOutput(
              sessionId, job.requestId, job.handle, cursor.stdoutCursor, cursor.stderrCursor,
            );
            if (disposed || scopeRef.current !== scopeIdentity) return;
            const progressed = page.nextStdoutCursor !== cursor.stdoutCursor
              || page.nextStderrCursor !== cursor.stderrCursor;
            const isTerminal = HISTORY_STATUSES.has(job.status);
            if (!progressed && !isTerminal) continue;
            setOutputs((current) => {
              const existing = current[job.handle];
              if (!existing?.open || !existing.followLive || existing.loading || existing.page !== viewed.page) {
                return current;
              }
              return {
                ...current,
                [job.handle]: {
                  ...existing,
                  cursor,
                  previous: progressed ? [...existing.previous.slice(-63), existing.cursor] : existing.previous,
                  page: progressed ? page : existing.page,
                  followLive: !isTerminal,
                  error: null,
                },
              };
            });
          } catch (error) {
            if (!disposed && scopeRef.current === scopeIdentity) {
              setOutputs((current) => {
                const existing = current[job.handle];
                return existing?.open && existing.followLive
                  ? { ...current, [job.handle]: { ...existing, followLive: false, error: describeError(error) } }
                  : current;
              });
            }
          }
        }
      } finally {
        inFlight = false;
      }
    };
    const timer = globalThis.setInterval(() => void follow(), 1_500);
    return () => { disposed = true; globalThis.clearInterval(timer); };
  }, [open, sessionId, scopeIdentity]);

  const activeJobs = snapshot?.jobs.filter((job) => job.status === "starting" || job.status === "running") ?? [];
  const historyJobs = snapshot?.jobs.filter((job) => HISTORY_STATUSES.has(job.status)) ?? [];
  const hasHistory = Boolean(snapshot?.hasEverBackgrounded || historyJobs.length);
  const selectedJob = snapshot?.jobs.find((job) => job.handle === selectedHandle) ?? null;
  const visible = open;

  const loadOutput = async (job: BackgroundCommandUiJob, cursor: StreamCursors, previous: StreamCursors[]) => {
    if (!sessionId) return;
    const requestScope = scopeIdentity;
    setOutputs((current) => ({
      ...current,
      [job.handle]: {
        open: true,
        loading: true,
        followLive: current[job.handle]?.followLive ?? (job.status === "running" || job.status === "starting"),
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
    await loadOutput(job, initialOutputCursor(job), []);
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
    if (!current) return;
    setOutputs((state) => state[job.handle] ? {
      ...state, [job.handle]: { ...state[job.handle], followLive: false },
    } : state);
    if (current.previous.length) {
      await loadOutput(job, current.previous[current.previous.length - 1], current.previous.slice(0, -1));
    } else if (current.cursor.stdoutCursor > 0 || current.cursor.stderrCursor > 0) {
      // A failed test initially opens near the end, where Cargo summarizes
      // failures. Navigate backward through retained pages without truncating
      // or discarding the earlier output.
      await loadOutput(job, {
        stdoutCursor: Math.max(0, current.cursor.stdoutCursor - OUTPUT_PAGE_BYTES),
        stderrCursor: Math.max(0, current.cursor.stderrCursor - OUTPUT_PAGE_BYTES),
      }, []);
    }
  };

  const refreshOutput = async (job: BackgroundCommandUiJob) => {
    const current = outputs[job.handle];
    if (!current?.page) return;
    setOutputs((state) => state[job.handle] ? {
      ...state, [job.handle]: { ...state[job.handle], followLive: true },
    } : state);
    await loadOutput(job, {
      stdoutCursor: current.page.nextStdoutCursor,
      stderrCursor: current.page.nextStderrCursor,
    }, [...current.previous, current.cursor]);
  };

  useEffect(() => {
    if (!open || !sessionId || !target || target.sessionId !== sessionId || !snapshot) return;
    const job = snapshot.jobs.find((candidate) => candidate.handle === target.handle);
    if (!job || handledTargetRef.current === target) return;
    handledTargetRef.current = target;
    setSelectedHandle(job.handle);
    if (HISTORY_STATUSES.has(job.status)) setHistoryOpen(true);
  }, [open, sessionId, snapshot, target]);

  useEffect(() => {
    if (!open || !snapshot || selectedHandle || target || !snapshot.jobs.length) return;
    const first = activeJobs[0] ?? historyJobs[0];
    if (!first) return;
    setSelectedHandle(first.handle);
    if (HISTORY_STATUSES.has(first.status)) setHistoryOpen(true);
  }, [open, snapshot, selectedHandle]);

  const selectJob = (job: BackgroundCommandUiJob) => {
    setSelectedHandle(job.handle);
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

  if (!visible) return null;

  const selectButton = (job: BackgroundCommandUiJob) => (
    <button key={job.handle} type="button" data-background-job-select={job.handle}
      aria-pressed={selectedHandle === job.handle}
      onClick={() => selectJob(job)}
      className={cn(
        "w-full min-w-0 rounded-lg border px-3 py-2.5 text-left transition hover:bg-[rgba(255,255,255,0.05)]",
        selectedHandle === job.handle ? "border-[rgba(var(--mode-accent-rgb),0.42)] bg-[rgba(var(--mode-accent-rgb),0.09)]" : "border-transparent",
      )}>
      <div className="flex min-w-0 items-center gap-2">
        <span className="min-w-0 flex-1 truncate text-label text-[var(--text-primary)]" title={jobTitle(job)}>{jobTitle(job)}</span>
        <span className={cn("shrink-0 text-micro", job.status === "failed" ? "text-[var(--status-red)]"
          : job.status === "completed" ? "text-[var(--status-green)]" : "text-[var(--text-muted)]")}>{STATUS_META[job.status].label}</span>
      </div>
      <div className="mt-1 text-micro text-[var(--text-muted)]">{durationLabel(job.durationMs)}
        {job.exitCode !== null ? ` · exit ${job.exitCode}` : ""}
      </div>
    </button>
  );

  return (
    <section data-workspace-background-tasks="true" data-background-tasks-dedicated-panel="true"
      className="flex h-full min-h-0 min-w-0 flex-col bg-[var(--bg-base)]">
      <header className="flex shrink-0 items-center justify-between border-b border-[var(--glass-border)] px-4 py-3">
        <div>
          <h2 className="text-body font-semibold text-[var(--text-primary)]">Background Tasks</h2>
          <div className="text-label text-[var(--text-muted)]">
            {activeJobs.length} running · {historyJobs.length} in history
          </div>
        </div>
      </header>
      <div className="flex min-h-0 min-w-0 flex-1">
        <nav aria-label="Background command jobs" className="flex w-[min(34%,280px)] min-w-[170px] shrink-0 flex-col overflow-y-auto border-r border-[var(--glass-border)] p-2">
          <div className="px-2 py-2 text-label font-medium text-[var(--text-muted)]">Running · {activeJobs.length}</div>
          {activeJobs.map(selectButton)}
          {hasHistory && (
            <>
              <button type="button" data-background-history-toggle="true" aria-expanded={historyOpen}
                onClick={() => setHistoryOpen((value) => !value)}
                className="flex items-center gap-2 px-2 py-3 text-left text-label text-[var(--text-secondary)]">
                {historyOpen ? <ChevronDown size={14}/> : <ChevronRight size={14}/>}
                History · {historyJobs.length}
              </button>
              {historyOpen && historyJobs.map(selectButton)}
              {historyOpen && historyJobs.length === 0 && <p data-background-history-empty className="p-2 text-label text-[var(--text-muted)]">No retained jobs.</p>}
            </>
          )}
        </nav>
        <main className="min-h-0 min-w-0 flex-1 overflow-y-auto" data-background-job-details="true">
          {loadError && <p role="alert" className="p-4 text-[var(--status-red)]">Background tasks could not be loaded: {loadError}</p>}
          {bridgeError && <p role="alert" className="p-4 text-[var(--status-red)]">Live updates unavailable: {bridgeError}</p>}
          {sessionId && !snapshot && <p role="status" className="p-4 text-[var(--text-muted)]">Loading background tasks…</p>}
          {!sessionId && <p data-background-tasks-empty className="p-4 text-[var(--text-muted)]">Start a chat before using background tasks.</p>}
          {snapshot && !selectedJob && (
            <p data-background-tasks-empty className="p-4 text-[var(--text-muted)]">
              {target ? "This background task is no longer available." : "Choose a job to inspect its output."}
            </p>
          )}
          {selectedJob && <JobRow key={selectedJob.handle} job={selectedJob}
            onCancel={selectedJob.status === "running" || selectedJob.status === "starting" ? cancel : undefined}
            cancelling={cancellingHandles.has(selectedJob.handle)}
            cancelRequested={cancelRequestedHandles.has(selectedJob.handle)}
            cancelError={cancelErrors[selectedJob.handle] || undefined}
            output={outputs[selectedJob.handle]}
            onToggleOutput={toggleOutput}
            onNextOutputPage={nextOutputPage}
            onPreviousOutputPage={previousOutputPage}
            onRefreshOutput={refreshOutput}
          />}
        </main>
      </div>
    </section>
  );
}
