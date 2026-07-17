import {
  Ban,
  ArrowRightCircle,
  CheckCircle2,
  ChevronDown,
  ChevronRight,
  Clock,
  FileText,
  LoaderCircle,
  ShieldAlert,
  ShieldX,
  Wrench,
  Terminal,
  XCircle,
} from "lucide-react";
import { openPanelDocked } from "../../panels/panelController";
import { usePlanArtifactStore } from "../../stores/planArtifactStore";
import { useEffect, useRef, useState } from "react";
import {
  capToolCallStrings,
  normalizeExecutionEvent,
  type ToolCall,
  type ToolCallStatus,
  type ToolOutputView,
  type ToolTargetView,
  type ToolTimeline,
  type ToolTimelineItem,
  type ToolWorkspaceCheckpoint,
} from "../../lib/toolTimeline";
import { executionToolCallDetail } from "../../ipc/executionStream";
import { DiffTimelineCard, GitDiffBody } from "./DiffTimelineCard";
import { parseGitDiffLines } from "../../lib/gitDiffModel";

type DetailEntry = {
  label: string;
  value: string;
  pre?: boolean;
  tone?: "default" | "error";
};

const DETAIL_LABELS: Record<string, string> = {
  commandPreview: "command",
  exitCode: "exit code",
  matchCount: "matches",
  entryCount: "entries",
  permissionTitle: "permission",
  permissionRisk: "risk",
  permissionReason: "reason",
  actionClass: "action class",
  useTool: "use tool",
  instruction: "next step",
};

type StatusMeta = {
  label: string;
  className: string;
  Icon: typeof Clock;
};

export const STATUS_META: Record<ToolCallStatus, StatusMeta> = {
  pending: {
    label: "pending",
    className: "border-[rgba(168,166,158,0.28)] bg-[rgba(168,166,158,0.08)] text-[var(--text-secondary)]",
    Icon: Clock,
  },
  permission_required: {
    label: "waiting",
    className: "border-[rgba(224,130,48,0.38)] bg-[rgba(224,130,48,0.1)] text-[var(--status-amber)]",
    Icon: ShieldAlert,
  },
  running: {
    label: "running",
    className: "border-[rgba(var(--mode-accent-rgb),0.34)] bg-[rgba(231,229,224,0.11)] text-[var(--mode-accent)]",
    Icon: LoaderCircle,
  },
  success: {
    label: "success",
    className: "border-[rgba(78,201,139,0.34)] bg-[rgba(78,201,139,0.08)] text-[var(--status-green)]",
    Icon: CheckCircle2,
  },
  failed: {
    label: "execution failed",
    className: "border-[rgba(217,85,85,0.36)] bg-[rgba(217,85,85,0.08)] text-[var(--status-red)]",
    Icon: XCircle,
  },
  denied: {
    label: "denied",
    className: "border-[rgba(217,85,85,0.36)] bg-[rgba(217,85,85,0.08)] text-[var(--status-red)]",
    Icon: Ban,
  },
  blocked: {
    label: "blocked",
    className: "border-[rgba(217,85,85,0.36)] bg-[rgba(217,85,85,0.08)] text-[var(--status-red)]",
    Icon: ShieldX,
  },
  repairing: {
    label: "needs correction",
    className: "border-[rgba(224,130,48,0.38)] bg-[rgba(224,130,48,0.1)] text-[var(--status-amber)]",
    Icon: Wrench,
  },
  repaired: {
    label: "repaired",
    className: "border-[rgba(78,201,139,0.34)] bg-[rgba(78,201,139,0.08)] text-[var(--status-green)]",
    Icon: CheckCircle2,
  },
  review: {
    label: "under review",
    className: "border-[rgba(224,130,48,0.38)] bg-[rgba(224,130,48,0.1)] text-[var(--status-amber)]",
    Icon: Clock,
  },
  redirect: {
    label: "Redirected",
    className: "border-[rgba(var(--mode-accent-rgb),0.34)] bg-[rgba(231,229,224,0.11)] text-[var(--mode-accent)]",
    Icon: ArrowRightCircle,
  },
  cancelled: {
    label: "cancelled",
    className: "border-[rgba(217,144,58,0.34)] bg-[rgba(217,144,58,0.08)] text-[var(--status-amber)]",
    Icon: XCircle,
  },
};

function preview(value: string, maxLength = 900): string {
  if (value.length <= maxLength) return value;
  return `${value.slice(0, maxLength).trimEnd()}\n... truncated`;
}

function maybeEntry(label: string, value: string | number | undefined, pre = false): DetailEntry | null {
  if (typeof value === "number") return { label, value: String(value), pre };
  if (!value) return null;
  return { label: DETAIL_LABELS[label] ?? label, value: pre ? preview(value) : value, pre };
}

export function toolTargetEntries(target: ToolTargetView): DetailEntry[] {
  return [
    maybeEntry("summary", target.summary),
    maybeEntry("path", target.path),
    maybeEntry("Runs from", target.cwd),
    maybeEntry("commandPreview", target.commandPreview, true),
    maybeEntry("url", target.url),
    maybeEntry("query", target.query),
  ].filter((entry): entry is DetailEntry => entry !== null);
}

function outputEntries(output: ToolOutputView | undefined): DetailEntry[] {
  if (!output) return [];
  return [
    maybeEntry("stdout", output.stdout, true),
    maybeEntry("stderr", output.stderr, true),
    maybeEntry("text", output.text, true),
    maybeEntry("exitCode", output.exitCode),
    maybeEntry("matchCount", output.matchCount),
    maybeEntry("entryCount", output.entryCount),
    maybeEntry("useTool", output.useTool),
    maybeEntry("instruction", output.instruction),
  ].filter((entry): entry is DetailEntry => entry !== null);
}

export function toolOutputEntries(tool: ToolCall): DetailEntry[] {
  return [
    maybeEntry("runtime", tool.runtime),
    ...outputEntries(tool.output),
    tool.error ? { label: "error", value: preview(tool.error), pre: true, tone: "error" as const } : null,
  ].filter((entry): entry is DetailEntry => entry !== null);
}

function permissionEntries(tool: ToolCall): DetailEntry[] {
  const permission = tool.permission;
  if (!permission) return [];
  return [
    maybeEntry("permissionTitle", permission.userFacingTitle),
    maybeEntry("permissionRisk", permission.userFacingRisk),
    maybeEntry("permissionReason", permission.reason),
    maybeEntry("actionClass", permission.actionClass),
    maybeEntry("actionType", permission.actionType),
    maybeEntry("decision", permission.decision),
    maybeEntry("scope", permission.scope),
    maybeEntry("origin", tool.origin),
    maybeEntry("requestId", tool.correlation.requestId),
    maybeEntry("toolCallId", tool.toolCallId),
  ].filter((entry): entry is DetailEntry => entry !== null);
}

function uniqueTools(tools: ToolCall[]): ToolCall[] {
  const seen = new Set<string>();
  const visible: ToolCall[] = [];
  for (const tool of tools) {
    if (seen.has(tool.toolCallId)) continue;
    seen.add(tool.toolCallId);
    visible.push(tool);
  }
  return visible;
}

function DetailList({ entries }: { entries: DetailEntry[] }) {
  if (entries.length === 0) return null;
  return (
    <dl className="mt-2 grid gap-1.5">
      {entries.map((entry) => (
        <div
          key={entry.label}
          data-tool-detail={entry.label}
          className="grid min-w-0 grid-cols-[108px_minmax(0,1fr)] gap-2 text-[10.5px] leading-[1.45]"
        >
          <dt className="mono truncate text-[var(--text-muted)]">{entry.label}</dt>
          <dd className="m-0 min-w-0">
            {entry.pre ? (
              <pre
                className={`mono m-0 max-h-[140px] overflow-auto whitespace-pre-wrap break-words rounded-[6px] border border-[var(--glass-border)] bg-[rgba(16,16,18,0.46)] px-2 py-1.5 text-[10px] leading-[1.5] ${
                  entry.tone === "error" ? "text-[var(--status-red)]" : "text-[var(--text-secondary)]"
                }`}
              >
                {entry.value}
              </pre>
            ) : (
              <span className="break-words text-[var(--text-secondary)]">{entry.value}</span>
            )}
          </dd>
        </div>
      ))}
    </dl>
  );
}

const LIVE_STATUSES = new Set<ToolCallStatus>(["pending", "running", "permission_required", "repairing"]);
const PRIMARY_OUTPUT_KEYS = new Set(["exit code", "matches", "entries", "use tool", "next step"]);

function toolTitle(name: string): string {
  if (name === "run_command") return "Run command";
  if (name === "read_file") return "Read file";
  if (name === "read_json") return "Read JSON";
  if (name === "list_directory") return "List folder";
  if (name === "search_large_file") return "Search large file";
  if (name === "write_file" || name === "write_file_chunked") return "Write file";
  if (name === "edit_file") return "Edit file";
  return name.replace(/_/g, " ");
}

function primaryEntries(tool: ToolCall): DetailEntry[] {
  const entries: Array<DetailEntry | null> = [];
  if (tool.target.agentIntent) entries.push(maybeEntry("Agent Intent", tool.target.agentIntent));
  if (tool.target.path) entries.push(maybeEntry("Path", tool.target.path));
  if (tool.target.commandPreview) entries.push(maybeEntry("Command", tool.target.commandPreview, true));
  if (tool.target.cwd) entries.push(maybeEntry("Runs from", tool.target.cwd));
  if (tool.permission?.userFacingRisk) entries.push(maybeEntry("Risk", tool.permission.userFacingRisk));
  if (tool.error) entries.push({ label: "Error", value: preview(tool.error, 240), pre: true, tone: "error" });
  for (const entry of outputEntries(tool.output)) {
    if (PRIMARY_OUTPUT_KEYS.has(entry.label)) entries.push(entry);
  }
  return entries.filter((entry): entry is DetailEntry => entry !== null);
}

// Detail-recovery state for rows whose heavy payloads were pruned from
// frontend memory (retention bound). Fetched from the backend execution log
// on first expand; "missing" means the evidence has aged out of the logs.
type PrunedDetailState =
  | { phase: "idle" }
  | { phase: "loading" }
  | { phase: "loaded"; tool: ToolCall }
  | { phase: "missing" };

function ToolRow({ tool: retainedTool }: { tool: ToolCall }) {
  const [detail, setDetail] = useState<PrunedDetailState>({ phase: "idle" });
  const tool = detail.phase === "loaded" ? detail.tool : retainedTool;
  const status = STATUS_META[tool.status];
  const Icon = status.Icon;
  const [open, setOpen] = useState(false);

  useEffect(() => {
    if (!open || !retainedTool.detailPruned || detail.phase !== "idle") return;
    let cancelled = false;
    setDetail({ phase: "loading" });
    executionToolCallDetail(retainedTool.toolCallId)
      .then((event) => {
        if (cancelled) return;
        const normalized = event ? normalizeExecutionEvent(event) : null;
        if (!normalized || normalized.kind !== "executed") {
          setDetail({ phase: "missing" });
          return;
        }
        setDetail({
          phase: "loaded",
          tool: capToolCallStrings({
            ...retainedTool,
            target: normalized.target ?? retainedTool.target,
            runtime: normalized.runtime ?? retainedTool.runtime,
            output: normalized.output ?? retainedTool.output,
            semantics: normalized.semantics ?? retainedTool.semantics,
            error: normalized.error ?? retainedTool.error,
            detailPruned: false,
          }),
        });
      })
      .catch(() => {
        if (!cancelled) setDetail({ phase: "missing" });
      });
    return () => {
      cancelled = true;
    };
  }, [open, retainedTool, detail.phase]);

  const primary = primaryEntries(tool);
  const rawEntries = [
    ...toolTargetEntries(tool.target),
    ...toolOutputEntries(tool),
    ...permissionEntries(tool),
  ];
  const Chevron = open ? ChevronDown : ChevronRight;
  // The backend summary is already the complete human-readable action label
  // (for example, "Edit iphone-home-screen.html"). Prefixing it with the
  // tool category produced noisy duplicates such as "Edit file · Edit ...".
  const summary = tool.target.summary || toolTitle(tool.toolName);
  const fileEdit = tool.semantics?.kind === "fileEdit" ? tool.semantics : undefined;
  const commandExecution = tool.semantics?.kind === "commandExecution" ? tool.semantics : undefined;

  return (
    <article
      data-tool-timeline-row="true"
      data-tool-call-id={tool.toolCallId}
      data-tool-name={tool.toolName}
      data-tool-status={tool.status}
      className="overflow-hidden rounded-[8px] border border-[var(--glass-border)] bg-[rgba(16,16,18,0.34)]"
    >
      <button
        type="button"
        onClick={() => setOpen((v) => !v)}
        className="flex min-w-0 w-full items-center gap-2 px-3 py-2 text-left transition hover:bg-[rgba(231,229,224,0.05)]"
      >
        <Chevron size={11} className="shrink-0 text-[var(--text-muted)]" />
        <Terminal size={12} className="shrink-0 text-[var(--mode-accent)]" />
        <span className="mono min-w-0 flex-1 truncate text-[11px] font-semibold text-[var(--text-primary)]">
          {summary}
        </span>
        {fileEdit && (
          <>
            <span data-tool-edit-added="true" className="mono shrink-0 text-[10px] text-[var(--status-green)]">
              +{fileEdit.added}
            </span>
            <span data-tool-edit-removed="true" className="mono shrink-0 text-[10px] text-[var(--status-red)]">
              -{fileEdit.removed}
            </span>
          </>
        )}
        {commandExecution && (
          <span className="mono shrink-0 text-[10px] text-[var(--text-muted)]">
            {commandExecution.commands.length} node{commandExecution.commands.length === 1 ? "" : "s"}
          </span>
        )}
        <span
          data-tool-status-label={tool.status}
          className={`mono inline-flex shrink-0 items-center gap-1 rounded-[6px] border px-2 py-0.5 text-[9px] font-semibold uppercase ${status.className}`}
        >
          <Icon size={10} className={tool.status === "running" ? "animate-spin" : undefined} />
          {status.label}
        </span>
      </button>
      {tool.status === "redirect" && tool.output?.useTool && (
        <div
          data-tool-redirect-guidance="true"
          className="border-t border-[var(--glass-border)] px-3 py-2 text-[10px] text-[var(--text-secondary)]"
        >
          <span className="mono font-semibold text-[var(--mode-accent)]">{tool.output.useTool}</span>
          {tool.output.instruction ? <span className="ml-2">{tool.output.instruction}</span> : null}
        </div>
      )}
      {open && (
        <div className="border-t border-[var(--glass-border)] px-3 py-2.5">
          {detail.phase === "loading" && (
            <div data-tool-detail-loading="true" className="mono mb-2 text-[9.5px] text-[var(--text-muted)]">
              Loading full detail from the execution log…
            </div>
          )}
          {detail.phase === "missing" && (
            <div data-tool-detail-missing="true" className="mono mb-2 text-[9.5px] text-[var(--text-muted)]">
              Full detail is no longer available (aged out of the execution logs). Summary shown.
            </div>
          )}
          {fileEdit?.diff && (
            <div
              data-tool-edit-diff="true"
              className="mb-2 max-h-[280px] overflow-auto rounded-[6px] border border-[var(--glass-border)] bg-[rgba(16,16,18,0.3)]"
            >
              <GitDiffBody lines={parseGitDiffLines(fileEdit.diff)} />
              {fileEdit.truncated && (
                <div className="border-t border-[var(--glass-border)] px-2 py-1 text-[9.5px] text-[var(--text-muted)]">
                  Diff truncated for display.
                </div>
              )}
            </div>
          )}
          {commandExecution && commandExecution.commands.length > 0 && (
            <div data-tool-command-evidence="true" className="mb-2 overflow-hidden rounded-[6px] border border-[var(--glass-border)]">
              {commandExecution.commands.map((command) => (
                <div key={`${command.pipelineId}:${command.nodeId}`} className="border-b border-[var(--glass-border)] px-2 py-1.5 last:border-b-0">
                  <div className="mono flex items-center gap-2 text-[9.5px]">
                    <span className={command.shellExitCode === 0 ? "text-[var(--status-green)]" : "text-[var(--status-red)]"}>exit {command.shellExitCode}</span>
                    <span className="text-[var(--text-primary)]">{command.command}</span>
                    <span className="text-[var(--text-muted)]">p{command.pipelineId}/n{command.nodeId} · {command.durationMs}ms · {command.stdoutBytes + command.stderrBytes}B</span>
                  </div>
                  <div className="mono mt-0.5 truncate text-[9px] text-[var(--text-muted)]">{command.argv.join(" ")}</div>
                </div>
              ))}
            </div>
          )}
          <DetailList entries={primary} />
          <details className="mono mt-2 rounded-[6px] border border-[var(--glass-border)] bg-[rgba(16,16,18,0.3)] px-2 py-1.5 text-[9.5px] text-[var(--text-muted)]">
            <summary>Raw</summary>
            <DetailList entries={rawEntries} />
          </details>
        </div>
      )}
    </article>
  );
}

// Remembers an explicit user expand/collapse per timeline group id. Kept at
// module scope so the choice survives the remount that finalizing a streaming
// message triggers — local `useState` there was what made a group flash back to
// its old state at turn end. Absence of an entry means "follow the auto state".
const groupOpenState = new Map<string, boolean>();

export function resolveToolGroupOpen({
  auto,
  override,
  streaming,
  wasStreaming,
}: {
  auto: boolean;
  override: boolean | undefined;
  streaming: boolean;
  wasStreaming: boolean;
}): boolean {
  // Once the model begins emitting its final visible answer, collapse the tool
  // groups even mid-stream — and let that win over a user's manual expand, which
  // otherwise pins a group open through the whole answer (the regression).
  return wasStreaming && !streaming ? false : override ?? auto;
}

export function resolveToolGroupAutoOpen({
  isLive,
  streaming,
  wasLiveDuringStream,
}: {
  isLive: boolean;
  streaming: boolean;
  wasLiveDuringStream: boolean;
}): boolean {
  return isLive || (streaming && wasLiveDuringStream);
}

function ToolGroup({
  item,
  streaming,
}: {
  item: { id: string; title: string; tools: ToolCall[] };
  streaming: boolean;
}) {
  const tools = uniqueTools(item.tools);
  const isLive = tools.some((t) => LIVE_STATUSES.has(t.status));
  const wasLiveDuringStreamRef = useRef(streaming && isLive);
  if (streaming && isLive) {
    wasLiveDuringStreamRef.current = true;
  }
  const auto = resolveToolGroupAutoOpen({
    isLive,
    streaming,
    wasLiveDuringStream: wasLiveDuringStreamRef.current,
  });
  // A user click overrides the auto state; the choice is remembered at module
  // scope so it survives remounts.
  const [override, setOverride] = useState<boolean | undefined>(() =>
    streaming ? groupOpenState.get(item.id) : undefined,
  );
  const wasStreamingRef = useRef(streaming);
  const open = resolveToolGroupOpen({
    auto,
    override,
    streaming,
    wasStreaming: wasStreamingRef.current,
  });

  useEffect(() => {
    if (!streaming) {
      groupOpenState.delete(item.id);
      if (wasStreamingRef.current) setOverride(undefined);
      wasLiveDuringStreamRef.current = false;
    }
    wasStreamingRef.current = streaming;
  }, [item.id, streaming]);

  const toggle = () => {
    const next = !open;
    groupOpenState.set(item.id, next);
    setOverride(next);
  };

  const Chevron = open ? ChevronDown : ChevronRight;

  return (
    <div data-tool-timeline-group="true" className="flex min-w-0 flex-col">
      <button
        type="button"
        onClick={toggle}
        className="mono inline-flex items-center gap-1.5 self-start text-[10px] font-semibold uppercase tracking-[1px] text-[var(--text-secondary)] transition-colors hover:text-[var(--text-primary)]"
      >
        <Chevron size={10} className="shrink-0" />
        {item.title}
      </button>
      {open && (
        <div className="mt-2 flex flex-col gap-2">
          {tools.map((tool) => (
            <ToolRow key={tool.toolCallId} tool={tool} />
          ))}
        </div>
      )}
    </div>
  );
}

function ArtifactLinkRow({
  item,
}: {
  item: Extract<ToolTimelineItem, { kind: "artifactLink" }>;
}) {
  const focusArtifact = usePlanArtifactStore((state) => state.focusArtifact);
  const openArtifact = () => {
    // Dock/open the viewport (no-op if already docked), then ask it to switch to
    // the Artifacts tab and surface the current implementation plan.
    void openPanelDocked("viewport");
    focusArtifact();
  };
  return (
    <button
      type="button"
      data-tool-timeline-artifact-link={item.artifactType}
      data-plan-id={item.planId ?? ""}
      onClick={openArtifact}
      className="group flex min-w-0 items-center gap-2 self-start rounded-[8px] border border-[var(--glass-border)] bg-[rgba(16,16,18,0.34)] px-3 py-2 text-left transition hover:border-[var(--glass-border-hi)] hover:bg-[rgba(231,229,224,0.05)]"
    >
      <FileText size={13} className="shrink-0 text-[var(--mode-accent)]" />
      <span className="min-w-0 truncate text-[12px] font-semibold text-[var(--text-primary)]">
        {item.label}
      </span>
      <span className="mono shrink-0 text-[9.5px] uppercase tracking-[0.6px] text-[var(--text-muted)] group-hover:text-[var(--mode-accent)]">
        Open in Artifacts
      </span>
    </button>
  );
}

function CheckpointRow({ checkpoint }: { checkpoint: ToolWorkspaceCheckpoint }) {
  const tokenDelta =
    typeof checkpoint.toolWorkspaceTokensBefore === "number" && typeof checkpoint.toolWorkspaceTokensAfter === "number"
      ? `${checkpoint.toolWorkspaceTokensBefore} -> ${checkpoint.toolWorkspaceTokensAfter}`
      : null;
  const channel = checkpoint.serializationChannel ? ` via ${checkpoint.serializationChannel}` : "";
  const footprint =
    typeof checkpoint.compactedPromptFootprint === "number"
      ? `footprint ${checkpoint.compactedPromptFootprint}`
      : null;

  return (
    <div
      data-tool-timeline-checkpoint="true"
      className="flex min-w-0 items-center gap-2 rounded-md border border-[rgba(95,168,220,0.28)] bg-[rgba(95,168,220,0.08)] px-3 py-2 text-[12px] text-[var(--text-secondary)]"
    >
      <CheckCircle2 className="h-3.5 w-3.5 flex-none text-[var(--mode-accent)]" aria-hidden="true" />
      <span className="min-w-0 flex-1 truncate">
        Checkpointed {checkpoint.collapsedPairs} completed {checkpoint.collapsedPairs === 1 ? "tool pair" : "tool pairs"}
        {checkpoint.retainedPairs > 0 ? `; retained ${checkpoint.retainedPairs}` : ""}
        {channel}
      </span>
      {footprint ? <span className="flex-none tabular-nums text-[var(--text-muted)]">{footprint}</span> : null}
      {tokenDelta ? <span className="flex-none tabular-nums text-[var(--text-muted)]">{tokenDelta}</span> : null}
    </div>
  );
}

export function resolveTaskWorkOpenTransition({
  currentOpen,
  streaming,
  answerStarted,
  authoritativeCollapseApplied,
}: {
  currentOpen: boolean;
  streaming: boolean;
  answerStarted: boolean;
  authoritativeCollapseApplied: boolean;
}): { taskOpen: boolean; authoritativeCollapseApplied: boolean } {
  if (answerStarted) {
    if (!authoritativeCollapseApplied) {
      return { taskOpen: false, authoritativeCollapseApplied: true };
    }
    return { taskOpen: currentOpen, authoritativeCollapseApplied };
  }
  return { taskOpen: streaming, authoritativeCollapseApplied: false };
}

export function ToolTimelineBlock({
  timeline,
  streaming = false,
  answerStarted = false,
}: {
  timeline?: ToolTimeline;
  streaming?: boolean;
  answerStarted?: boolean;
}) {
  if (!timeline || timeline.items.length === 0) return null;

  const toolCount = timeline.items.reduce((count, item) => count + (item.kind === "toolGroup" ? uniqueTools(item.tools).length : 0), 0);
  const authoritativeCollapseAppliedRef = useRef(answerStarted);
  const [taskOpen, setTaskOpen] = useState(streaming && !answerStarted);
  useEffect(() => {
    setTaskOpen((currentOpen) => {
      const next = resolveTaskWorkOpenTransition({
        currentOpen,
        streaming,
        answerStarted,
        authoritativeCollapseApplied: authoritativeCollapseAppliedRef.current,
      });
      authoritativeCollapseAppliedRef.current = next.authoritativeCollapseApplied;
      return next.taskOpen;
    });
  }, [answerStarted, streaming]);
  const TaskChevron = taskOpen ? ChevronDown : ChevronRight;
  // Diff cards are review surfaces — they stay visible below the fold so accept/
  // reject/keep/undo remain reachable even after the answer auto-collapses the
  // task-work group.
  const diffCards = timeline.items.filter(
    (item): item is Extract<ToolTimelineItem, { kind: "diffCard" }> => item.kind === "diffCard",
  );
  // Renderer-memory bound: a long run can accumulate thousands of timeline
  // items (the audited session held 2,853 records when the webview died).
  // Only the most recent window mounts; older work stays in the persisted
  // timeline and expands on demand.
  // "Show earlier" reveals in bounded chunks rather than mounting the entire
  // history at once — a multi-thousand-item timeline must never fully mount.
  const RENDER_WINDOW = 120;
  const [extraWindow, setExtraWindow] = useState(0);
  const hiddenCount = Math.max(0, timeline.items.length - RENDER_WINDOW - extraWindow);
  const renderedItems = hiddenCount > 0 ? timeline.items.slice(hiddenCount) : timeline.items;

  return (
    <div data-tool-timeline-block="true" className="mb-3 flex min-w-0 flex-col gap-2">
      <button
        type="button"
        data-tool-timeline-task-work="true"
        onClick={() => setTaskOpen((value) => !value)}
        className="mono inline-flex items-center gap-1.5 self-start text-[10px] font-semibold uppercase tracking-[1px] text-[var(--text-secondary)] transition-colors hover:text-[var(--text-primary)]"
      >
        <TaskChevron size={10} className="shrink-0" />
        Task work · {toolCount} {toolCount === 1 ? "tool call" : "tool calls"}
      </button>
      {taskOpen && (
        <div className="flex min-w-0 flex-col gap-2 border-l border-[var(--glass-border)] pl-3">
      {hiddenCount > 0 && (
        <button
          type="button"
          data-tool-timeline-show-earlier="true"
          onClick={() => setExtraWindow((value) => value + RENDER_WINDOW)}
          className="mono self-start text-[10px] font-semibold text-[var(--text-muted)] transition-colors hover:text-[var(--text-primary)]"
        >
          … show {Math.min(hiddenCount, RENDER_WINDOW)} of {hiddenCount} earlier timeline {hiddenCount === 1 ? "item" : "items"}
        </button>
      )}
      {renderedItems.map((item) => {
        if (item.kind === "progress") {
          if (!/[^\s\x00]/.test(item.content)) return null;
          return (
            <div
              key={item.id}
              data-tool-timeline-progress="true"
              className="border-l-2 border-[var(--mode-accent)] py-1.5 pl-3 text-[13px] font-semibold leading-[1.65] text-[var(--text-primary)]"
            >
              {item.content}
            </div>
          );
        }

        if (item.kind === "artifactLink") {
          return <ArtifactLinkRow key={item.id} item={item} />;
        }

        if (item.kind === "checkpoint") {
          return <CheckpointRow key={item.id} checkpoint={item.checkpoint} />;
        }

        // Diff cards render below the fold (always visible), not here.
        if (item.kind === "diffCard") return null;

        return <ToolGroup key={item.id} item={item} streaming={streaming} />;
      })}
        </div>
      )}
      {/* Diff review cards belong to the end-of-turn summary — while the
          turn is still streaming they churn per intermediate rewrite and
          crowd the transcript, so they stay hidden until the run settles. */}
      {!streaming && diffCards.length > 0 && (
        <div data-tool-timeline-diff-cards="true" className="flex min-w-0 flex-col gap-2">
          {diffCards.map((item) => (
            <DiffTimelineCard key={item.id} item={item} />
          ))}
        </div>
      )}
    </div>
  );
}
