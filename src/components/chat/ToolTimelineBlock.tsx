import {
  AlertTriangle,
  Ban,
  ArrowRightCircle,
  CheckCircle2,
  ChevronDown,
  ChevronRight,
  Clock,
  LoaderCircle,
  ShieldAlert,
  ShieldX,
  Wrench,
  Terminal,
  FileText,
  FilePen,
  FilePlus,
  FolderOpen,
  Search,
  ImageIcon,
  RotateCcw,
  XCircle,
} from "lucide-react";
import { ChatArtifactLink } from "./ChatArtifactLink";
import { useEffect, useMemo, useRef, useState } from "react";
import {
  capToolCallStrings,
  normalizeExecutionEvent,
  type ToolCall,
  type ToolCallStatus,
  type ToolOutputView,
  type ToolTargetView,
  type ToolTimeline,
  type ToolTimelineItem,
  type SegmentAnchor,
  type ToolWorkspaceCheckpoint,
  type SessionCompactionRequired,
} from "../../lib/toolTimeline";
import { executionToolCallDetail } from "../../ipc/executionStream";
import { codeModeUndoAssistantTurn } from "../../ipc/codeMode";
import { DiffTimelineCard, GitDiffBody } from "./DiffTimelineCard";
import { ChangeSummaryCard } from "./ChangeSummaryCard";
import { GeneratedImageCard } from "./GeneratedImageCard";
import { parseGitDiffLines } from "../../lib/gitDiffModel";
import type { DetailLevel } from "../../lib/interactionModePolicy";
import { openLiveDiffSurface } from "../../lib/openWorkspaceSurface";
import { describeError } from "../../lib/describeError";
import {
  executeTurnUndo,
  planTurnUndo,
  undoBlockLabel,
  type DiffCardItem,
  type TurnUndoPresentation,
  type TurnUndoRun,
} from "../../lib/turnEditEvidence";
import { useCodeModeStoreForSurface } from "../../stores/codeModeContext";
import { useChatHistoryStoreForSurface } from "../../stores/chatHistoryContext";
import {
  TECHNICAL_TOOL_CONTEXT,
  presentGroupTitle,
  presentPrimaryEntry,
  presentTaskWorkLabel,
  presentToolTitle,
  technicalDetailsLabel,
  type ToolRenderContext,
} from "../../lib/toolTimelinePresentation";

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
  lost: {
    label: "outcome unknown",
    className: "border-[rgba(224,130,48,0.38)] bg-[rgba(224,130,48,0.1)] text-[var(--status-amber)]",
    Icon: AlertTriangle,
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
          className="grid min-w-0 grid-cols-[108px_minmax(0,1fr)] gap-2 text-meta leading-[1.45]"
        >
          <dt className="mono truncate text-[var(--text-muted)]">{entry.label}</dt>
          <dd className="m-0 min-w-0">
            {entry.pre ? (
              <pre
                className={`mono m-0 max-h-[140px] overflow-auto whitespace-pre-wrap break-words rounded-control border border-[var(--glass-border)] bg-[rgba(16,16,18,0.46)] px-2 py-1.5 text-meta leading-[1.5] ${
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
  // image-generation spec §5: the row title names the remote provider, so the
  // egress is visible even in a session driven by a local model.
  if (name === "create_image") return "Generate image (ChatGPT)";
  return name.replace(/_/g, " ");
}

/** Every row used the Terminal glyph regardless of what the tool did, so a file
 *  read was announced with a shell prompt. It also sat directly beside the
 *  disclosure chevron, and `>_` next to `⌄` reads as two arrows rather than as
 *  an icon and a control.
 *
 *  Pairing the icon with the tool means the chevron is the only arrow in the
 *  row, and the glyph now carries information instead of decoration. Terminal
 *  is kept for the one case it is actually true of. */
function toolIcon(name: string) {
  if (name === "run_command") return Terminal;
  if (name === "read_file" || name === "read_json") return FileText;
  if (name === "list_directory") return FolderOpen;
  if (name === "search_large_file") return Search;
  if (name === "write_file" || name === "write_file_chunked") return FilePlus;
  if (name === "edit_file") return FilePen;
  if (name === "create_image") return ImageIcon;
  return Wrench;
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

function scrollToToolCall(targetCallId: string | undefined) {
  if (!targetCallId) return;
  document
    .querySelector(`[data-tool-call-id="${targetCallId}"]`)
    ?.scrollIntoView({ behavior: "smooth", block: "center" });
}

function ToolRow({ tool: retainedTool, context }: { tool: ToolCall; context: ToolRenderContext }) {
  const [detail, setDetail] = useState<PrunedDetailState>({ phase: "idle" });
  const tool = detail.phase === "loaded" ? detail.tool : retainedTool;
  const commandInspection = tool.status === "success" && (
    tool.toolName === "read_command_job" || tool.toolName === "read_command_output" || tool.toolName === "stop_command_job"
  );
  const status = commandInspection
    ? { ...STATUS_META.pending, label: tool.toolName === "stop_command_job" ? "cancel requested" : "output read", Icon: FileText }
    : STATUS_META[tool.status];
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

  const primary = primaryEntries(tool)
    .map((entry) => {
      const presented = presentPrimaryEntry(entry, context);
      return presented ? { ...entry, ...presented } : null;
    })
    .filter((entry): entry is DetailEntry => entry !== null);
  const rawEntries = [
    ...toolTargetEntries(tool.target),
    ...toolOutputEntries(tool),
    ...permissionEntries(tool),
  ];
  const Chevron = open ? ChevronDown : ChevronRight;
  const ToolIcon = toolIcon(tool.toolName);
  // The backend summary is already the complete human-readable action label
  // (for example, "Edit iphone-home-screen.html"). Prefixing it with the
  // tool category produced noisy duplicates such as "Edit file · Edit ...".
  // Mode projection only rewords protocol rows (delegation); the canonical
  // summary stays under Technical details.
  const summary = presentToolTitle(tool, tool.target.summary || toolTitle(tool.toolName), context);
  const fileEdit = tool.semantics?.kind === "fileEdit" ? tool.semantics : undefined;
  const commandExecution = tool.semantics?.kind === "commandExecution" ? tool.semantics : undefined;

  return (
    <article
      data-tool-timeline-row="true"
      data-tool-call-id={tool.toolCallId}
      data-tool-name={tool.toolName}
      data-tool-status={tool.status}
      className="overflow-hidden rounded-panel border border-[var(--glass-border)] bg-[rgba(16,16,18,0.34)]"
    >
      <button
        type="button"
        onClick={() => setOpen((v) => !v)}
        className="flex min-w-0 w-full items-center gap-2 px-3 py-2 text-left transition hover:bg-[rgba(231,229,224,0.05)]"
      >
        <Chevron size={11} className="shrink-0 text-[var(--text-muted)]" />
        <ToolIcon size={12} className="shrink-0 text-[var(--mode-accent)]" />
        <span className="mono min-w-0 flex-1 truncate text-ui font-semibold text-[var(--text-primary)]">
          {summary}
        </span>
        {fileEdit && (
          <>
            <span data-tool-edit-added="true" className="mono shrink-0 text-meta text-[var(--status-green)]">
              +{fileEdit.added}
            </span>
            <span data-tool-edit-removed="true" className="mono shrink-0 text-meta text-[var(--status-red)]">
              -{fileEdit.removed}
            </span>
          </>
        )}
        {commandExecution && (
          <span className="mono shrink-0 text-meta text-[var(--text-muted)]">
            {commandExecution.commands.length} node{commandExecution.commands.length === 1 ? "" : "s"}
          </span>
        )}
        <span
          data-tool-status-label={tool.status}
          className={`mono inline-flex shrink-0 items-center gap-1 rounded-control border px-2 py-0.5 text-label font-semibold uppercase ${status.className}`}
        >
          <Icon size={10} className={tool.status === "running" ? "animate-spin" : undefined} />
          {status.label}
        </span>
      </button>
      {/* Repair linkage: the corrected call is a separate timeline row; without
          these links a REPAIRED badge showed only the failed call and left the
          user hunting for what actually ran. */}
      {tool.status === "repaired" && (
        <div
          data-tool-repaired-link="true"
          className="border-t border-[var(--glass-border)] px-3 py-2 text-meta text-[var(--text-secondary)]"
        >
          {tool.repairedByToolCallId ? (
            <button
              type="button"
              onClick={() => scrollToToolCall(tool.repairedByToolCallId)}
              className="mono font-semibold text-[var(--mode-accent)] hover:underline"
            >
              View the corrected call that replaced this ↓
            </button>
          ) : (
            <span>The model re-issued a corrected call; it appears as its own entry in this timeline.</span>
          )}
        </div>
      )}
      {tool.repairsToolCallId && (
        <div
          data-tool-repairs-link="true"
          className="border-t border-[var(--glass-border)] px-3 py-2 text-meta text-[var(--text-secondary)]"
        >
          Corrected retry of{" "}
          <button
            type="button"
            onClick={() => scrollToToolCall(tool.repairsToolCallId)}
            className="mono font-semibold text-[var(--mode-accent)] hover:underline"
          >
            a failed call above ↑
          </button>
        </div>
      )}
      {tool.status === "redirect" && tool.output?.useTool && (
        <div
          data-tool-redirect-guidance="true"
          className="border-t border-[var(--glass-border)] px-3 py-2 text-meta text-[var(--text-secondary)]"
        >
          <span className="mono font-semibold text-[var(--mode-accent)]">{tool.output.useTool}</span>
          {tool.output.instruction ? <span className="ml-2">{tool.output.instruction}</span> : null}
        </div>
      )}
      {open && (
        <div className="border-t border-[var(--glass-border)] px-3 py-2.5">
          {detail.phase === "loading" && (
            <div data-tool-detail-loading="true" className="mono mb-2 text-label text-[var(--text-muted)]">
              Loading full detail from the execution log…
            </div>
          )}
          {detail.phase === "missing" && (
            <div data-tool-detail-missing="true" className="mono mb-2 text-label text-[var(--text-muted)]">
              Full detail is no longer available (aged out of the execution logs). Summary shown.
            </div>
          )}
          {fileEdit?.diff && (
            <div
              data-tool-edit-diff="true"
              className="mb-2 max-h-[280px] overflow-auto rounded-control border border-[var(--glass-border)] bg-[rgba(16,16,18,0.3)]"
            >
              <GitDiffBody lines={parseGitDiffLines(fileEdit.diff)} />
              {fileEdit.truncated && (
                <div className="border-t border-[var(--glass-border)] px-2 py-1 text-label text-[var(--text-muted)]">
                  Diff truncated for display.
                </div>
              )}
            </div>
          )}
          {commandExecution && commandExecution.commands.length > 0 && (
            <div data-tool-command-evidence="true" className="mb-2 overflow-hidden rounded-control border border-[var(--glass-border)]">
              {commandExecution.commands.map((command) => (
                <div key={`${command.pipelineId}:${command.nodeId}`} className="border-b border-[var(--glass-border)] px-2 py-1.5 last:border-b-0">
                  <div className="mono flex items-center gap-2 text-label">
                    <span className={command.shellExitCode === 0 ? "text-[var(--status-green)]" : "text-[var(--status-red)]"}>exit {command.shellExitCode}</span>
                    <span className="text-[var(--text-primary)]">{command.command}</span>
                    <span className="text-[var(--text-muted)]">p{command.pipelineId}/n{command.nodeId} · {command.durationMs}ms · {command.stdoutBytes + command.stderrBytes}B</span>
                  </div>
                  <div className="mono mt-0.5 truncate text-label text-[var(--text-muted)]">{command.argv.join(" ")}</div>
                </div>
              ))}
            </div>
          )}
          <DetailList entries={primary} />
          <details
            data-tool-technical-details="true"
            className="mono mt-2 rounded-control border border-[var(--glass-border)] bg-[rgba(16,16,18,0.3)] px-2 py-1.5 text-label text-[var(--text-muted)]"
          >
            <summary>{technicalDetailsLabel(context)}</summary>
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
  context,
}: {
  item: { id: string; title: string; tools: ToolCall[] };
  streaming: boolean;
  context: ToolRenderContext;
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
    <div data-tool-timeline-group="true" className="flex w-full min-w-0 flex-col">
      <button
        type="button"
        onClick={toggle}
        className="mono inline-flex items-center gap-1.5 self-start text-meta font-semibold uppercase tracking-[1px] text-[var(--text-secondary)] transition-colors hover:text-[var(--text-primary)]"
      >
        <Chevron size={10} className="shrink-0" />
        {presentGroupTitle(tools, item.title, context)}
      </button>
      {open && (
        <div className="mt-2 flex flex-col gap-2">
          {tools.map((tool) => (
            <ToolRow key={tool.toolCallId} tool={tool} context={context} />
          ))}
        </div>
      )}
    </div>
  );
}

/**
 * One round's thinking, sitting where it happened — after the previous call's
 * result, before the narration and the call it led to.
 *
 * Italic and muted, behind a single thin rule. It needs no label: nothing else
 * in a turn is set this way, so the treatment says what it is, and a heading on
 * every round would shout louder than the thinking under it.
 */
function InlineReasoningRow({ content }: { content: string }) {
  return (
    <div
      data-tool-timeline-reasoning="true"
      // Pulled back out of the list's indent so the rule sits at the turn's left
      // edge, with the padding restored on this side of it. The text therefore
      // lines up with the narration and the calls it sits between.
      className="-ml-3 border-l border-[var(--glass-border)] py-0.5 pl-[11px]"
    >
      <div className="whitespace-pre-wrap text-body italic leading-[1.6] text-[var(--text-muted)]">
        {content}
      </div>
    </div>
  );
}

function ArtifactLinkRow({
  item,
}: {
  item: Extract<ToolTimelineItem, { kind: "artifactLink" }>;
}) {
  // Delegate to the generic renderer shared with workflow-plan milestones.
  const descriptor =
    item.artifactType === "workflow_plan" && item.workflowId && item.revisionId
      ? {
          artifactType: "workflow_plan" as const,
          label: item.label,
          workflowId: item.workflowId,
          revisionId: item.revisionId,
          status: item.status ?? "draft",
          phaseCount: item.phaseCount ?? 0,
          taskCount: item.taskCount ?? 0,
        }
      : { artifactType: "implementation_plan" as const, label: item.label, planId: item.planId };
  return <ChatArtifactLink descriptor={descriptor} />;
}

/** A periodic-synthesis anchor as a timeline row.
 *
 *  Replaces the raw synthesis JSON that used to stream into the message body.
 *  The record itself is not reader-facing — it is written for the anchor chain
 *  and kept in the execution log — so what belongs here is that it happened,
 *  what triggered it, and how much evidence it carries. */
function inlineEventPreview(value: string, maxLength = 180): string {
  const normalized = value.replace(/\s+/g, " ").trim();
  if (normalized.length <= maxLength) {
    return normalized;
  }
  return `${normalized.slice(0, maxLength - 1)}…`;
}

function AnchorRow({ anchor, streaming }: { anchor: SegmentAnchor; streaming: boolean }) {
  const running = anchor.status === "running" && streaming;
  const incomplete = anchor.status === "running" && !streaming;
  const rejected = anchor.status === "rejected";

  const metrics: string[] = [];
  if (typeof anchor.toolCallCount === "number") {
    metrics.push(`${anchor.toolCallCount} call${anchor.toolCallCount === 1 ? "" : "s"}`);
  }
  if (typeof anchor.evidenceRefCount === "number") {
    metrics.push(`${anchor.evidenceRefCount} ref${anchor.evidenceRefCount === 1 ? "" : "s"}`);
  }
  if (typeof anchor.contextPressureAtCreation === "number" && anchor.contextPressureAtCreation > 0) {
    metrics.push(`${anchor.contextPressureAtCreation}% context`);
  }
  if (anchor.toolCallCompaction === "replace") {
    metrics.push(`replaced ${anchor.replacedToolCallCount ?? 0} pair${anchor.replacedToolCallCount === 1 ? "" : "s"}`);
  }

  const rejectedReason =
    rejected && anchor.rejectedReason
      ? inlineEventPreview(anchor.rejectedReason, 180)
      : null;

  const tone = rejected
    ? "border-[rgba(var(--status-amber-rgb,220,160,80),0.28)] bg-[rgba(220,160,80,0.08)]"
    : "border-[rgba(95,168,220,0.28)] bg-[rgba(95,168,220,0.08)]";

  return (
    <div
      data-tool-timeline-anchor="true"
      data-anchor-status={incomplete ? "incomplete" : anchor.status}
      data-anchor-segment={anchor.segmentIndex}
      data-anchor-tool-call-compaction={anchor.toolCallCompaction ?? "append"}
      title={
        incomplete
          ? "The request ended before this synthesis was recorded."
          : rejected
          ? "The model's synthesis was rejected; a deterministic segment record was kept instead."
          : anchor.validationStatus === "deterministic_only"
            ? "A deterministic record of this work segment, carried forward as context so later turns do not repeat completed work."
            : "A periodic synthesis of the work segment, carried forward as context so later turns do not repeat completed work."
      }
      className={`flex min-w-0 items-center gap-2 rounded-md border px-3 py-2 text-body text-[var(--text-secondary)] ${tone}`}
    >
      {running ? (
        <LoaderCircle className="h-3.5 w-3.5 flex-none animate-spin text-[var(--mode-accent)]" aria-hidden="true" />
      ) : incomplete ? (
        <Clock className="h-3.5 w-3.5 flex-none text-[var(--text-muted)]" aria-hidden="true" />
      ) : rejected ? (
        <AlertTriangle className="h-3.5 w-3.5 flex-none text-[var(--status-amber)]" aria-hidden="true" />
      ) : (
        <CheckCircle2 className="h-3.5 w-3.5 flex-none text-[var(--mode-accent)]" aria-hidden="true" />
      )}
      <span className="min-w-0 flex-1 truncate">
        Synthesis anchor {anchor.segmentIndex || ""}
        {running ? " · recording" : incomplete ? " · incomplete" : rejected ? " · rejected" : ""}
      </span>
      {metrics.length > 0 && (
        <span className="shrink-0 tabular-nums text-[var(--text-muted)]">{metrics.join(" · ")}</span>
      )}
      {rejectedReason && (
        <span
          className="min-w-0 max-w-[45%] truncate text-[var(--text-muted)]"
          data-synthesis-rejection-reason
        >
          {rejectedReason}
        </span>
      )}
    </div>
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
      className="flex min-w-0 items-center gap-2 rounded-md border border-[rgba(95,168,220,0.28)] bg-[rgba(95,168,220,0.08)] px-3 py-2 text-body text-[var(--text-secondary)]"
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

function CompactionRequiredRow({ compaction }: { compaction: SessionCompactionRequired }) {
  const reclaimed = compaction.reclaimedPairs > 0
    ? `reclaimed ${compaction.reclaimedPairs} tool ${compaction.reclaimedPairs === 1 ? "pair" : "pairs"}`
    : "no transient tool pairs to reclaim";
  return (
    <div
      data-tool-timeline-compaction-required="true"
      className="flex min-w-0 items-start gap-2 rounded-md border border-[rgba(224,130,48,0.42)] bg-[rgba(224,130,48,0.1)] px-3 py-2 text-body text-[var(--text-secondary)]"
    >
      <AlertTriangle className="mt-0.5 h-3.5 w-3.5 flex-none text-[var(--status-amber)]" aria-hidden="true" />
      <span className="min-w-0 flex-1">
        <strong className="text-[var(--status-amber)]">Session compaction required.</strong>{" "}
        {compaction.message ?? "This session baseline is over its safe context threshold; compact or start a new session."}{" "}
        <span className="text-[var(--text-muted)]">
          {reclaimed}; baseline {compaction.committedBaselineTokens.toLocaleString()} / threshold {compaction.triggerThreshold.toLocaleString()}.
        </span>
      </span>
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
  context = TECHNICAL_TOOL_CONTEXT,
}: {
  timeline?: ToolTimeline;
  streaming?: boolean;
  answerStarted?: boolean;
  /** Mode-aware wording, injected once here rather than read by each row. */
  context?: ToolRenderContext;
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

  // Reasoning opens a timeline the moment a turn starts thinking, which for a
  // turn that goes on to call nothing means a timeline holding thinking alone.
  // There is no task work to head, so it renders bare: no header, no collapse,
  // just the thinking above the answer it produced.
  const headed = toolCount > 0;

  return (
    <div data-tool-timeline-block="true" className="mb-3 flex min-w-0 flex-col gap-2">
      {headed && (
        <button
          type="button"
          data-tool-timeline-task-work="true"
          onClick={() => setTaskOpen((value) => !value)}
          className="mono inline-flex items-center gap-1.5 self-start text-meta font-semibold uppercase tracking-[1px] text-[var(--text-secondary)] transition-colors hover:text-[var(--text-primary)]"
        >
          <TaskChevron size={10} className="shrink-0" />
          {presentTaskWorkLabel(toolCount, context)}
        </button>
      )}
      {(taskOpen || !headed) && (
        // No rule down the list. The only left rule in a turn marks reasoning,
        // so running one past the narration and the calls as well would make
        // the mark meaningless. The indent stays; the line does not.
        <div className="flex min-w-0 flex-col gap-2 pl-3">
      {hiddenCount > 0 && (
        <button
          type="button"
          data-tool-timeline-show-earlier="true"
          onClick={() => setExtraWindow((value) => value + RENDER_WINDOW)}
          className="mono self-start text-meta font-semibold text-[var(--text-muted)] transition-colors hover:text-[var(--text-primary)]"
        >
          … show {Math.min(hiddenCount, RENDER_WINDOW)} of {hiddenCount} earlier timeline {hiddenCount === 1 ? "item" : "items"}
        </button>
      )}
      {renderedItems.map((item) => {
        // Reasoning between tool rounds, rendered where it happened. The accent
        // rule marks the thinking lane. It used to sit on narration instead,
        // because both streams were written as the same `progress` item and the
        // renderer had no way to tell them apart.
        if (item.kind === "reasoning") {
          if (!/[^\s\x00]/.test(item.content)) return null;
          return <InlineReasoningRow key={item.id} content={item.content} />;
        }

        // Inter-round narration is ordinary model prose and now reads as such:
        // no rule, no lane, the same body text as the answer it precedes.
        if (item.kind === "progress") {
          if (!/[^\s\x00]/.test(item.content)) return null;
          return (
            <div
              key={item.id}
              data-tool-timeline-progress="true"
              className="py-1.5 text-body leading-[1.6] text-[var(--text-primary)]"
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

        if (item.kind === "compactionRequired") {
          return <CompactionRequiredRow key={item.id} compaction={item.compaction} />;
        }

        // A generated image is the subject of the turn, so it renders inline
        // where it happened rather than below the fold with the diff cards.
        if (item.kind === "imageCard") {
          return <GeneratedImageCard key={item.id} item={item} />;
        }

        // Diff cards render below the fold (always visible), not here.
        if (item.kind === "diffCard") return null;

        if (item.kind === "anchor") {
          return <AnchorRow key={item.id} anchor={item.anchor} streaming={streaming} />;
        }

        return <ToolGroup key={item.id} item={item} streaming={streaming} context={context} />;
      })}
        </div>
      )}
    </div>
  );
}

// Diff review cards for the turn. Rendered AFTER the answer summary (not inside
// the task-work block) so the human-readable summary reads first and the file
// list sits at the end. Collapsed to the first few files with a "Show N more"
// toggle so a large edit set doesn't dominate the transcript. Kept hidden while
// the turn streams — the cards churn per intermediate rewrite until it settles.
const DIFF_CARDS_VISIBLE = 3;

export function TurnDiffCards({
  timeline,
  streaming = false,
}: {
  timeline?: ToolTimeline;
  streaming?: boolean;
  /** Kept in the public shape while mode presentation is being reconsidered.
   *  The pre-mode diff presentation renders the same inspectable card in every
   *  mode. */
  detail?: DetailLevel;
}) {
  const [expanded, setExpanded] = useState(false);
  const [undoBusy, setUndoBusy] = useState(false);
  const [undoRun, setUndoRun] = useState<TurnUndoRun | null>(null);
  const [undoError, setUndoError] = useState<string | null>(null);
  const [undoBlockedAttempted, setUndoBlockedAttempted] = useState(false);
  const codeMode = useCodeModeStoreForSurface();
  const rejectDiff = codeMode((state) => state.rejectDiff);
  const chatStore = useChatHistoryStoreForSurface();
  const sessionId = chatStore((state) => state.sessionId);
  const diffCards = useMemo(
    () => (timeline?.items ?? []).filter((item): item is DiffCardItem => item.kind === "diffCard"),
    [timeline],
  );
  // The final change card is a net-change summary, not a mutation history.
  // Scratch files that were created and cleaned up during the turn can leave a
  // durable diff-card event with 0/0 counts; showing those as "Edited" files is
  // false and makes temporary validation artifacts look like deliverables.
  // Keep the full set for Undo safety below, but render/count only real net
  // changes.
  const visibleDiffCards = useMemo(
    () => diffCards.filter((item) => item.added !== 0 || item.removed !== 0),
    [diffCards],
  );
  // The plan is derived from the cards alone: which turn evidence exists, and
  // which cards were never bound to any. Live workspace state decides what a
  // card *can* do, never what a turn *is*.
  const plan = useMemo(() => planTurnUndo(diffCards), [diffCards]);
  if (streaming || visibleDiffCards.length === 0) return null;

  const totalAdded = visibleDiffCards.reduce((sum, item) => sum + item.added, 0);
  const totalRemoved = visibleDiffCards.reduce((sum, item) => sum + item.removed, 0);
  const hiddenCount = Math.max(0, visibleDiffCards.length - DIFF_CARDS_VISIBLE);
  const visible = expanded ? visibleDiffCards : visibleDiffCards.slice(0, DIFF_CARDS_VISIBLE);
  const ToggleChevron = expanded ? ChevronDown : ChevronRight;

  // One `codeModeUndoAssistantTurn` per tracked turn, not a loop of per-path
  // rolls back. The old per-path undo was not "undo this turn" — it rolled the
  // file back to whatever the ledger said, which is how a later edit to the
  // same file could be clobbered by an older turn's inverse.
  const undoCardChanges = async () => {
    if (undoBusy || !sessionId) return;
    setUndoError(null);
    setUndoRun(null);
    // "Undo" means the whole turn. If any part of the turn lacks an exact
    // inverse, do not silently undo the tracked subset and leave the rest in
    // place. The reason is user-facing only after they actually ask to Undo.
    if (plan.blocked.length > 0) {
      setUndoBlockedAttempted(true);
      return;
    }
    if (!plan.undoable) return;
    setUndoBlockedAttempted(false);
    setUndoBusy(true);
    try {
      const run = await executeTurnUndo(plan, {
        undoTurn: (evidenceId) => codeModeUndoAssistantTurn(evidenceId, sessionId),
        rejectStaged: (path) => rejectDiff(path),
        // Once, at the end, so Live Diff reflects what actually landed.
        refresh: () => codeMode.getState().refresh(),
      });
      setUndoRun(run);
    } catch (error) {
      setUndoRun(null);
      setUndoError(describeError(error));
    } finally {
      setUndoBusy(false);
    }
  };

  // A staged-only turn has no evidence, so there is no undo result to report.
  // It was still a real mutation, and saying so is better than silence.
  const stagedDiscarded = (undoRun?.rejects ?? 0) > 0 && undoRun?.presentation === null;

  const actions = sessionId ? (
    <div className="flex shrink-0 items-center gap-2">
      <button
        type="button"
        data-turn-diff-undo="true"
        disabled={undoBusy}
        onClick={() => void undoCardChanges()}
        className="inline-flex items-center gap-1.5 px-1.5 py-1 text-ui text-[var(--text-secondary)] transition hover:text-[var(--text-primary)] disabled:opacity-45"
      >
        Undo <RotateCcw size={13} />
      </button>
      <button
        type="button"
        data-turn-diff-review="true"
        onClick={() => openLiveDiffSurface(sessionId)}
        className="rounded-overlay border border-[var(--glass-border)] px-3 py-1.5 text-ui text-[var(--text-secondary)] transition hover:border-[var(--glass-border-hi)] hover:text-[var(--text-primary)]"
      >
        Review
      </button>
    </div>
  ) : null;

  return (
    <ChangeSummaryCard
      data-tool-timeline-diff-cards="true"
      className="mt-3"
      totalFiles={visibleDiffCards.length}
      added={totalAdded}
      removed={totalRemoved}
      actions={actions}
    >
      {undoBlockedAttempted && plan.blocked.length > 0 && (
        <div
          data-turn-diff-undo-blocked="true"
          className="flex flex-col gap-0.5 border-t border-[var(--glass-border)] px-3 py-2 text-meta text-[var(--text-muted)]"
        >
          {plan.blocked.map((entry) => (
            <span key={`${entry.path}:${entry.reason}`}>{undoBlockLabel(entry, entry.reason)}</span>
          ))}
        </div>
      )}
      {undoError !== null && (
        <div
          data-turn-undo-error="true"
          className="border-t border-[var(--glass-border)] px-3 py-2 text-meta text-[var(--status-red)]"
        >
          Undo did not complete: {undoError}
        </div>
      )}
      {undoRun?.presentation && <TurnUndoNotice presentation={undoRun.presentation} />}
      {stagedDiscarded && (
        <div
          data-turn-undo-tone="staged-discarded"
          className="border-t border-[var(--glass-border)] px-3 py-2 text-meta text-[var(--status-green)]"
        >
          Staged changes discarded — this turn was never applied, so there was nothing applied to undo.
        </div>
      )}
      <div className="border-t border-[var(--glass-border)]">
        {visible.map((item) => (
          <DiffTimelineCard key={item.id} item={item} turnId={timeline?.host?.messageId ?? null} />
        ))}
      </div>
      {(hiddenCount > 0 || expanded) && visibleDiffCards.length > DIFF_CARDS_VISIBLE && (
        <button
          type="button"
          data-turn-diff-cards-toggle="true"
          onClick={() => setExpanded((value) => !value)}
          className="change-summary-card-overflow flex w-full items-center gap-1 border-t border-[var(--glass-border)] px-3 py-2 text-left text-meta text-[var(--text-secondary)] transition hover:text-[var(--text-primary)]"
        >
          <ToggleChevron size={11} className="shrink-0" />
          {expanded ? "Show fewer files" : `Show ${hiddenCount} more ${hiddenCount === 1 ? "file" : "files"}`}
        </button>
      )}
    </ChangeSummaryCard>
  );
}

/**
 * What the Undo actually did, in the backend's own terms.
 *
 * A conflict and a partial undo are not "undone". The notice names the files
 * either way, and the partial case carries the recovery id the backend minted
 * for the half that did not go back.
 */
function TurnUndoNotice({ presentation }: { presentation: TurnUndoPresentation }) {
  const toneClass =
    presentation.tone === "success"
      ? "text-[var(--status-green)]"
      : presentation.tone === "conflict" || presentation.tone === "partial"
        ? "text-[var(--status-red)]"
        : "text-[var(--text-muted)]";
  return (
    <div
      data-turn-undo-tone={presentation.tone}
      data-turn-undo-status={presentation.status}
      className={`flex flex-col gap-0.5 border-t border-[var(--glass-border)] px-3 py-2 text-meta ${toneClass}`}
    >
      <span>{presentation.headline}</span>
      {presentation.details.map((detail) => (
        <span key={detail} className="mono text-[var(--text-muted)]">
          {detail}
        </span>
      ))}
    </div>
  );
}
