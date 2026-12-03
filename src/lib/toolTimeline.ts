// ---------------------------------------------------------------------------
// toolTimeline — frontend types + pure assembler for the mode-neutral tool
// timeline. Mirrors the Rust schema (src-tauri/src/tool_timeline.rs) field-for-
// field in camelCase. This module is intentionally free of any Tauri/runtime
// imports so the assembler is unit-testable in isolation.
//
// The assembler is a set of pure reducers over a single `ToolTimeline`:
//   - keyed upsert by `toolCallId` — lifecycle events mutate one existing row,
//     never append a duplicate row.
//   - prose-flush ordering — model-generated prose accumulated before a tool
//     call becomes a `progress` item *before* the tool row is created.
//   - tool input/output/permission/runtime/exitCode live only inside the keyed
//     tool row; they never become progress narration.
//
// Correlation to a host chat bubble is by backend-owned `hostMessageId`; the
// live store (toolTimelineStore) uses `requestId`/`toolCallId` only as
// lookup keys, never to infer the host.
// ---------------------------------------------------------------------------

import type { ExecutionEvent } from "../ipc/executionStream";
import type { PersistedSegmentAnchor } from "../ipc/segmentAnchors";

export const TOOL_TIMELINE_SCHEMA_VERSION = 1;

export type ToolCallStatus =
  | "pending"
  | "permission_required"
  | "running"
  | "success"
  | "failed"
  | "denied"
  // Hard boundary / containment refusal — never prompted (distinct from `denied`).
  | "blocked"
  | "repairing"
  | "repaired"
  // Handed to the typed persistence broker for user review.
  | "review"
  // Recoverable steering to a first-class native tool.
  | "redirect"
  | "cancelled"
  // The process disappeared before an authoritative outcome was recorded.
  | "lost";

const TOOL_CALL_STATUSES: ReadonlySet<ToolCallStatus> = new Set([
  "pending",
  "permission_required",
  "running",
  "success",
  "failed",
  "denied",
  "blocked",
  "repairing",
  "repaired",
  "review",
  "redirect",
  "cancelled",
  "lost",
]);

export function normalizeToolCallStatus(status: unknown): ToolCallStatus | null {
  if (status === "execution_failed") return "failed";
  return typeof status === "string" && TOOL_CALL_STATUSES.has(status as ToolCallStatus)
    ? (status as ToolCallStatus)
    : null;
}

function backgroundSnapshotToolStatus(event: ExecutionEvent): ToolCallStatus | null {
  if (event.toolName === "read_command_job" || event.toolName === "read_command_output" || event.toolName === "stop_command_job") return null;
  if (event.background !== true || !event.output || typeof event.output !== "object") return null;
  const status = (event.output as Record<string, unknown>).status;
  switch (status) {
    case "starting":
    case "running":
      return "running";
    case "completed":
      return "success";
    case "failed":
      return "failed";
    case "cancelled":
      return "cancelled";
    case "lost":
      return "lost";
    default:
      return null;
  }
}

export type ToolTimelineSource = "chat" | "agentic" | "code";

export interface ToolCorrelation {
  toolCallId: string;
  requestId?: string;
  hostMessageId?: string;
}

export interface ToolTimelineHost {
  messageId: string;
  source: ToolTimelineSource;
  requestId?: string;
}

export interface ToolTargetView {
  path?: string;
  affectedPaths?: string[];
  changeSummary?: string;
  cwd?: string;
  commandPreview?: string;
  url?: string;
  query?: string;
  summary: string;
  activityTitle?: string;
  /** Model-stated intent, when supplied — detail row only, never the summary line. */
  agentIntent?: string;
  /** Backend-owned display context for verified host-managed language-server launches. */
  presentation?: PermissionPromptPresentation;
}

export interface PermissionPromptTechnicalDetail {
  label: string;
  value: string;
  pre?: boolean;
}

export interface PermissionPromptPresentation {
  languageServer: string;
  purpose: string;
  project: string;
  operation: string;
  permissionScope: string;
  technicalDetails?: PermissionPromptTechnicalDetail[];
}

export interface PermissionDetail {
  actionClass: string;
  actionType?: string;
  decision?: string;
  scope?: string;
  userFacingTitle?: string;
  userFacingRisk?: string;
  reason?: string;
}

export interface ToolOutputView {
  stdout?: string;
  stderr?: string;
  exitCode?: number;
  matchCount?: number;
  entryCount?: number;
  text?: string;
  useTool?: string;
  instruction?: string;
}

/** Semantic evidence for one applied file edit — the backend computes counts
 *  and a bounded, sanitized unified-diff body at the operation source. */
export interface ToolFileEditView {
  kind: "fileEdit";
  path: string;
  op: "created" | "modified";
  added: number;
  removed: number;
  diff?: string;
  truncated?: boolean;
}

export interface ToolCommandNodeView {
  nodeId: number;
  pipelineId: number;
  command: string;
  argv: string[];
  shellExitCode: number;
  nativeExitCode?: number;
  durationMs: number;
  stdoutBytes: number;
  stderrBytes: number;
  gateDecision: string;
  capability: string;
}

export interface ToolCommandExecutionView {
  kind: "commandExecution";
  runtime: "flint" | string;
  commands: ToolCommandNodeView[];
}

/** Kind-tagged per-operation semantic evidence. Today only file edits; Flint's
 *  per-command evidence (argv, exit codes, AST node/pipeline IDs) joins as new
 *  variants without a schema break. */
export type ToolSemanticsView = ToolFileEditView | ToolCommandExecutionView;

export interface ToolCall {
  toolCallId: string;
  toolName: string;
  status: ToolCallStatus;
  target: ToolTargetView;
  correlation: ToolCorrelation;
  runtime?: string;
  output?: ToolOutputView;
  /** Backend-owned managed command handle. Output and cancellation remain
   * scoped to the owning session/request, not to whichever pane is focused. */
  backgroundHandle?: string;
  semantics?: ToolSemanticsView;
  error?: string;
  permission?: PermissionDetail;
  origin?: string;
  /** Heavy payloads (stdout/stderr/diff bodies) were dropped from frontend
   *  state under the retention bound. The full record survives in the backend
   *  execution log, addressable by `toolCallId` — the UI re-fetches it on
   *  expand via `execution_tool_call_detail`. */
  detailPruned?: boolean;
  repairGroupId?: string;
  repairsToolCallId?: string;
  repairedByToolCallId?: string;
  startedAt?: string;
  updatedAt?: string;
  // Highest backend per-run seq applied to this row (TIMELINE-ORDER-001). Used
  // to reject stale lifecycle events. Transient: not part of the persisted Rust
  // schema (ignored on the Rust load boundary) and stripped on round-trip.
  lastEventSeq?: number;
}

/** A WS8 periodic-synthesis anchor, as a timeline row.
 *
 *  The anchor's own content is a JSON record the model writes for the anchor
 *  chain, not prose for the reader — it reached the transcript only because a
 *  synthesis pass streams like any other pass. The backend already emits a full
 *  lifecycle for it (`synthesisGateFired` → `segmentAnchorCreated` /
 *  `synthesisTurnRejected`), so the row reports what happened and the record
 *  stays where it belongs: in context for the model and in the execution log. */
export interface SegmentAnchor {
  segmentIndex: number;
  status: "running" | "recorded" | "rejected";
  anchorId?: string;
  /** Why the gate fired — call count or context pressure. */
  triggerReason?: string;
  toolCallCount?: number;
  evidenceRefCount?: number;
  validationStatus?: string;
  contextPressureAtCreation?: number;
  toolCallCompaction?: "append" | "replace";
  replacedToolCallCount?: number;
  /** Set only on rejection, so a failed synthesis is legible rather than silent. */
  rejectedReason?: string;
  rejectedPhase?: string;
}

export interface ToolWorkspaceCheckpoint {
  checkpointId: string;
  supersededCheckpointId?: string;
  collapsedPairs: number;
  retainedPairs: number;
  toolWorkspaceTokensBefore?: number;
  toolWorkspaceTokensAfter?: number;
  targetToolWorkspaceTokens?: number;
  projectedTokensBefore?: number;
  projectedTokensAfter?: number;
  serializationChannel?: string;
  fallbackUsed?: boolean;
  serializationReason?: string;
  checkpointReason?: string;
  checkpointTrigger?: string;
  compactedPromptFootprint?: number;
  cumulativeInferredUsageContribution?: number;
  internal?: boolean;
}

/** A local turn whose committed baseline is already over the safe input
 * threshold. Transient tool pairs may have been reclaimed once, but the
 * session still needs compaction at the next turn boundary. */
export interface SessionCompactionRequired {
  sessionId?: string;
  requestId?: string;
  committedBaselineTokens: number;
  liveWorkspaceTokens: number;
  projectedTokens: number;
  triggerThreshold: number;
  reclaimedPairs: number;
  projectedTokensAfterReclaim: number;
  message?: string;
}

// Lifecycle of an inline diff card, driven by the backend code-mode events
// (codeModePendingDiff / codeModeDiffApplied / codeModeDiffUndone /
// codeModeDiffRejected). The card component derives its live actions from the
// Code Mode store; this lifecycle is the terminal-state fallback shown once the
// store no longer holds the path (after undo/reject).
export type DiffCardLifecycle = "pending" | "applied" | "undone" | "rejected";

const DIFF_CARD_LIFECYCLES: ReadonlySet<DiffCardLifecycle> = new Set([
  "pending",
  "applied",
  "undone",
  "rejected",
]);

// A compact, clickable reference to an artifact rendered elsewhere (the
// Viewport → Artifacts tab, or the workflow DAG review surface). Replaces
// dumping a full artifact blob (e.g. the accepted implementation plan
// markdown) into Task Work as progress prose.
export type ArtifactLinkType = "implementation_plan" | "workflow_plan";

// Generic inline-chat artifact descriptor shared by slash-plan and agentic
// workflow plans. The two systems share chat placement and interaction only:
// their stores, formats, and destination views stay separate.
export type ArtifactLinkDescriptor =
  | { artifactType: "implementation_plan"; label: string; planId?: string }
  | {
      artifactType: "workflow_plan";
      label: string;
      workflowId: string;
      revisionId: string;
      status: string;
      phaseCount: number;
      taskCount: number;
    };

export type ArtifactTarget =
  | { kind: "implementation_plan"; planId?: string }
  | { kind: "workflow_plan"; workflowId: string; revisionId: string };

/** Pure routing: which destination a chat artifact opens. */
export function artifactTarget(descriptor: ArtifactLinkDescriptor): ArtifactTarget {
  if (descriptor.artifactType === "workflow_plan") {
    return {
      kind: "workflow_plan",
      workflowId: descriptor.workflowId,
      revisionId: descriptor.revisionId,
    };
  }
  return { kind: "implementation_plan", planId: descriptor.planId };
}

export interface RetrievalNudgeTrigger {
  toolCallId: string;
  toolName: string;
  ranges: { path: string; startLine?: number; endLine?: number; startByte?: number; endByte?: number }[];
}

export type ToolTimelineItem =
  | { kind: "progress"; id: string; content: string }
  /** Captured browser pixels are a durable session asset, not generated prose.
   * Never store the screenshot bytes in the session transcript. */
  | { kind: "browserCapture"; id: string; sessionId: string; assetId: string; sha256: string; width: number; height: number; capturedAt: string; toolName?: string; url?: string }
  /** Runtime-authored interventions are not assistant prose and must survive
   * session persistence/reopen independently of the tool result they describe. */
  | { kind: "runtimeIntervention"; id: string; category: "nudge" | "reasoning" | "stop"; title: string; message: string; reason?: string; toolNames?: string[]; triggers?: RetrievalNudgeTrigger[] }
  /** Reasoning emitted between tool rounds. Structurally identical to
   *  `progress` and deliberately a separate kind: both used to be `progress`,
   *  so the renderer could not tell the model's narration from its thinking and
   *  gave both the reasoning lane's accent rule — the loudest treatment in the
   *  turn applied to the most ordinary text in it. */
  | { kind: "reasoning"; id: string; content: string }
  | { kind: "toolGroup"; id: string; title: string; tools: ToolCall[] }
  | { kind: "checkpoint"; id: string; checkpoint: ToolWorkspaceCheckpoint }
  | { kind: "compactionRequired"; id: string; compaction: SessionCompactionRequired }
  | { kind: "anchor"; id: string; anchor: SegmentAnchor }
  | {
      kind: "artifactLink";
      id: string;
      artifactType: ArtifactLinkType;
      label: string;
      planId?: string;
      workflowId?: string;
      revisionId?: string;
      status?: string;
      phaseCount?: number;
      taskCount?: number;
    }
  | {
      kind: "diffCard";
      id: string;
      path: string;
      added: number;
      removed: number;
      lifecycle: DiffCardLifecycle;
      /** Durable turn-edit evidence reference; absent on legacy v1 cards. */
      evidenceId?: string;
      coverage?: "tracked" | "untracked_mutation" | "unsupported";
    }
  | ImageCardItem;

/** A generated image, from placeholder to result (image-generation spec §6.3,
 *  §6.4). `imageBase64` is live display transport only — it is stripped before
 *  the timeline is persisted, and rehydrated from `path` on reopen, so a
 *  session file never carries megabytes of image per turn. */
export interface ImageCardItem {
  kind: "imageCard";
  id: string;
  status: ImageCardStatus;
  providerId: string;
  prompt?: string;
  path?: string;
  mimeType?: string;
  width?: number;
  height?: number;
  byteLength?: number;
  modelId?: string;
  imageBase64?: string;
  /** True while `imageBase64` holds a progressive frame rather than the result. */
  partial?: boolean;
  error?: string;
  classification?: string;
}

export type ImageCardStatus = "generating" | "ready" | "failed";

const IMAGE_CARD_STATUSES: ReadonlySet<string> = new Set([
  "generating",
  "ready",
  "failed",
]);

export interface ToolTimeline {
  schemaVersion: number;
  host: ToolTimelineHost;
  items: ToolTimelineItem[];
}

/** The timeline as shown with reasoning suppressed: every reasoning row goes,
 *  and narration, tool calls and everything else stay exactly where they were.
 *  Presentation only — the stored timeline keeps its reasoning. */
export function withoutReasoning(timeline: ToolTimeline): ToolTimeline {
  if (!timeline.items.some((item) => item.kind === "reasoning")) return timeline;
  return { ...timeline, items: timeline.items.filter((item) => item.kind !== "reasoning") };
}

export function normalizeToolTimeline(timeline: unknown): ToolTimeline | undefined {
  if (!timeline || typeof timeline !== "object") return undefined;
  const candidate = timeline as ToolTimeline;
  if (!candidate.host || !Array.isArray(candidate.items)) return undefined;
  const items: ToolTimelineItem[] = [];
  for (const item of candidate.items as unknown[]) {
    if (!item || typeof item !== "object") continue;
    const entry = item as ToolTimelineItem;
    if (
      entry.kind === "progress" ||
      entry.kind === "reasoning" ||
      (entry.kind === "anchor" && typeof entry.id === "string" && entry.id.length > 0 &&
        Number.isInteger(entry.anchor?.segmentIndex) && entry.anchor.segmentIndex > 0 &&
        ["running", "recorded", "rejected"].includes(entry.anchor.status)) ||
      (entry.kind === "browserCapture" && typeof entry.id === "string" && typeof entry.sessionId === "string" && typeof entry.assetId === "string" && typeof entry.sha256 === "string") ||
      (entry.kind === "runtimeIntervention" && typeof entry.id === "string" && typeof entry.title === "string" && typeof entry.message === "string" && ["nudge", "reasoning", "stop"].includes(entry.category)) ||
      entry.kind === "checkpoint" ||
      entry.kind === "compactionRequired"
    ) {
      items.push(entry);
      continue;
    }
    if (entry.kind === "artifactLink") {
      const validLabel = typeof entry.label === "string" && entry.label;
      if (validLabel && entry.artifactType === "implementation_plan") {
        items.push(entry);
      } else if (
        validLabel &&
        entry.artifactType === "workflow_plan" &&
        typeof entry.workflowId === "string" && entry.workflowId &&
        typeof entry.revisionId === "string" && entry.revisionId
      ) {
        items.push(entry);
      }
      continue;
    }
    if (entry.kind === "imageCard") {
      // A restored card keeps its identity and its path; the bytes come back
      // from disk, never from the session file.
      if (typeof entry.id === "string" && entry.id && IMAGE_CARD_STATUSES.has(entry.status)) {
        const { imageBase64: _dropped, ...rest } = entry;
        items.push({ ...rest, partial: false });
      }
      continue;
    }
    if (entry.kind === "diffCard") {
      if (typeof entry.path === "string" && entry.path && DIFF_CARD_LIFECYCLES.has(entry.lifecycle)) {
        items.push(entry);
      }
      continue;
    }
    if (entry.kind !== "toolGroup" || !Array.isArray(entry.tools)) continue;
    const tools = entry.tools
      .map((tool) => {
        const status = normalizeToolCallStatus((tool as ToolCall).status);
        return status ? { ...tool, status } : null;
      })
      .filter((tool): tool is ToolCall => tool !== null);
    if (tools.length > 0) items.push({ ...entry, tools });
  }
  return {
    ...candidate,
    schemaVersion: candidate.schemaVersion || TOOL_TIMELINE_SCHEMA_VERSION,
    items,
  };
}

const TERMINAL_STATUSES: ReadonlySet<ToolCallStatus> = new Set([
  "success",
  "failed",
  "denied",
  "blocked",
  "repaired",
  "review",
  "redirect",
  "cancelled",
  "lost",
]);

export function isTerminalStatus(status: ToolCallStatus): boolean {
  return TERMINAL_STATUSES.has(status);
}

// ---------------------------------------------------------------------------
// Group titling (ported from the Electron reference, framework-free)
// ---------------------------------------------------------------------------

function pluralize(count: number, singular: string, plural = `${singular}s`): string {
  return `${count} ${count === 1 ? singular : plural}`;
}

export function groupTitle(tools: ToolCall[]): string {
  if (tools.length === 0) return "Tool work";
  const counts = tools.reduce<Record<string, number>>((acc, tool) => {
    acc[tool.toolName] = (acc[tool.toolName] ?? 0) + 1;
    return acc;
  }, {});
  const known = ["run_command", "read_file", "search_files", "write_file", "edit_file", "list_directory"];
  const parts: string[] = [];
  if (counts.run_command) parts.push(`Ran ${pluralize(counts.run_command, "command")}`);
  if (counts.read_file) parts.push(`Read ${pluralize(counts.read_file, "file")}`);
  if (counts.search_files) parts.push(`Searched ${pluralize(counts.search_files, "location")}`);
  if (counts.write_file) parts.push(`Wrote ${pluralize(counts.write_file, "file")}`);
  if (counts.edit_file) parts.push(`Edited ${pluralize(counts.edit_file, "file")}`);
  if (counts.list_directory) parts.push(`Listed ${pluralize(counts.list_directory, "folder")}`);
  // A model may use dozens of distinct extension/MCP tools in one round.
  // Their individual names are visible on the tool rows, so don't produce
  // an unbounded `Used 1 tool / Used 1 tool / ...` group heading.
  const otherActions = Object.entries(counts)
    .filter(([name]) => !known.includes(name))
    .reduce((total, [, count]) => total + count, 0);
  if (otherActions > 0) parts.push(pluralize(otherActions, "other action"));
  return parts.join(" / ");
}

// ---------------------------------------------------------------------------
// Id generation (opaque; tests assert structure, not ids)
// ---------------------------------------------------------------------------

function makeId(prefix: string): string {
  const random =
    globalThis.crypto?.randomUUID?.() ??
    `${Date.now().toString(36)}-${Math.random().toString(36).slice(2)}`;
  return `${prefix}-${random}`;
}

// ---------------------------------------------------------------------------
// Normalized events — the assembler consumes these, decoded from the raw
// backend execution-stream payloads (Step 2).
// ---------------------------------------------------------------------------

type NormalizedToolEventBody =
  | {
      kind: "checkpoint";
      checkpoint: ToolWorkspaceCheckpoint;
      correlation: ToolCorrelation;
      timestamp?: string;
    }
  | {
      kind: "compactionRequired";
      compaction: SessionCompactionRequired;
      correlation: ToolCorrelation;
      timestamp?: string;
    }
  | {
      kind: "anchor";
      anchor: SegmentAnchor;
      correlation: ToolCorrelation;
      timestamp?: string;
    }
  | {
      kind: "started";
      toolCallId: string;
      toolName: string;
      status: "pending" | "running";
      target?: ToolTargetView;
      correlation: ToolCorrelation;
      timestamp?: string;
    }
  | {
      kind: "permissionRequested";
      toolCallId: string;
      toolName?: string;
      permission: PermissionDetail;
      target?: ToolTargetView;
      correlation: ToolCorrelation;
      timestamp?: string;
    }
  | { kind: "resumed"; toolCallId: string; correlation: ToolCorrelation; timestamp?: string }
  | {
      kind: "permissionResolved";
      toolCallId: string;
      allowed: boolean;
      decision?: string;
      correlation: ToolCorrelation;
      timestamp?: string;
    }
  | { kind: "denied"; toolCallId: string; correlation: ToolCorrelation; timestamp?: string }
  | { kind: "timedOut"; toolCallId: string; correlation: ToolCorrelation; timestamp?: string }
  | {
      kind: "executed";
      toolCallId: string;
      toolName: string;
      status: ToolCallStatus;
      target?: ToolTargetView;
      runtime?: string;
      output?: ToolOutputView;
      backgroundHandle?: string;
      semantics?: ToolSemanticsView;
      error?: string;
      repairGroupId?: string;
      repairsToolCallId?: string;
      repairedByToolCallId?: string;
      correlation: ToolCorrelation;
      timestamp?: string;
    };

// Every normalized event carries the backend per-run `seq` (TIMELINE-ORDER-001).
export type NormalizedToolEvent = NormalizedToolEventBody & { seq?: number };
/** Events that address a tool row by `toolCallId`. Checkpoints and anchors are
 *  standalone rows with no tool call behind them, so they are excluded here and
 *  handled before this type is ever reached. */
type NormalizedToolLifecycleEvent = Exclude<
  NormalizedToolEvent,
  { kind: "checkpoint" } | { kind: "compactionRequired" } | { kind: "anchor" }
>;

function str(value: unknown): string | undefined {
  return typeof value === "string" && value.length > 0 ? value : undefined;
}

export function capTimelineText(value: string | undefined, maxLength = 500): string | undefined {
  if (!value) return undefined;
  if (value.length <= maxLength) {
    return value;
  }
  return `${value.slice(0, maxLength - 1)}…`;
}

export function eventSequence(event: Pick<ExecutionEvent, "seq" | "sequence">): number | undefined {
  if (typeof event.seq === "number") return event.seq;
  if (typeof event.sequence === "number") return event.sequence;
  return undefined;
}

function asTargetView(value: unknown): ToolTargetView | undefined {
  if (!value || typeof value !== "object") return undefined;
  const record = value as Record<string, unknown>;
  const summary = str(record.summary);
  if (!summary) return undefined;
  return {
    summary,
    path: str(record.path),
    cwd: str(record.cwd),
    commandPreview: str(record.commandPreview),
    url: str(record.url),
    query: str(record.query),
    agentIntent: str(record.agentIntent),
    activityTitle: str(record.activityTitle),
  };
}

function asOutputView(value: unknown): ToolOutputView | undefined {
  if (!value || typeof value !== "object") return undefined;
  const record = value as Record<string, unknown>;
  const view: ToolOutputView = {
    stdout: str(record.stdout),
    stderr: str(record.stderr),
    text: str(record.text),
    exitCode: typeof record.exitCode === "number" ? record.exitCode : undefined,
    matchCount: typeof record.matchCount === "number" ? record.matchCount : undefined,
    entryCount: typeof record.entryCount === "number" ? record.entryCount : undefined,
    useTool: str(record.useTool),
    instruction: str(record.instruction),
  };
  const hasAny = Object.values(view).some((entry) => entry !== undefined);
  return hasAny ? view : undefined;
}

function asSemanticsView(value: unknown): ToolSemanticsView | undefined {
  if (!value || typeof value !== "object") return undefined;
  const record = value as Record<string, unknown>;
  if (record.kind === "commandExecution") {
    const commands = Array.isArray(record.commands)
      ? record.commands.flatMap((value) => {
          if (!value || typeof value !== "object") return [];
          const command = value as Record<string, unknown>;
          if (typeof command.nodeId !== "number" || typeof command.pipelineId !== "number") return [];
          return [{
            nodeId: command.nodeId,
            pipelineId: command.pipelineId,
            command: str(command.command) || "command",
            argv: Array.isArray(command.argv) ? command.argv.filter((arg): arg is string => typeof arg === "string") : [],
            shellExitCode: typeof command.shellExitCode === "number" ? command.shellExitCode : 1,
            nativeExitCode: typeof command.nativeExitCode === "number" ? command.nativeExitCode : undefined,
            durationMs: typeof command.durationMs === "number" ? command.durationMs : 0,
            stdoutBytes: typeof command.stdoutBytes === "number" ? command.stdoutBytes : 0,
            stderrBytes: typeof command.stderrBytes === "number" ? command.stderrBytes : 0,
            gateDecision: str(command.gateDecision) || "unknown",
            capability: str(command.capability) || "unknown",
          }];
        })
      : [];
    return { kind: "commandExecution", runtime: str(record.runtime) || "flint", commands };
  }
  if (record.kind !== "fileEdit") return undefined;
  const path = str(record.path);
  const op = record.op === "created" || record.op === "modified" ? record.op : undefined;
  if (!path || !op) return undefined;
  return {
    kind: "fileEdit",
    path,
    op,
    added: typeof record.added === "number" ? record.added : 0,
    removed: typeof record.removed === "number" ? record.removed : 0,
    diff: str(record.diff),
    truncated: record.truncated === true,
  };
}

function correlationFrom(event: ExecutionEvent, toolCallId: string): ToolCorrelation {
  return {
    toolCallId,
    requestId: str(event.hostRequestId) ?? str(event.requestId),
    hostMessageId: str(event.hostMessageId),
  };
}

/** Decode a raw execution-stream event into a normalized tool event, or null
 *  if the event is not part of the tool lifecycle. */
export function normalizeExecutionEvent(event: ExecutionEvent): NormalizedToolEvent | null {
  const type = str(event.type);
  if (!type) return null;
  const seq = eventSequence(event);
  const withSeq = (body: NormalizedToolEventBody): NormalizedToolEvent => ({ ...body, seq });
  const timestamp = str(event.timestamp);
  // WS8 anchor lifecycle. Three events, one row: the gate firing opens it, and
  // either outcome closes it. Without this the only trace a user had was the
  // synthesis JSON landing in the message body.
  if (type === "synthesisGateFired") {
    const segmentIndex = typeof event.segmentIndex === "number" ? event.segmentIndex : 0;
    if (!segmentIndex) return null;
    return withSeq({
      kind: "anchor",
      anchor: {
        segmentIndex,
        status: "running",
        triggerReason: str(event.triggerReason),
        toolCallCount: typeof event.toolCallsExecuted === "number" ? event.toolCallsExecuted : undefined,
      },
      correlation: correlationFrom(event, `anchor-${segmentIndex}`),
      timestamp,
    });
  }
  if (type === "segmentAnchorCreated") {
    const segmentIndex = typeof event.segmentIndex === "number" ? event.segmentIndex : 0;
    if (!segmentIndex) return null;
    return withSeq({
      kind: "anchor",
      anchor: {
        segmentIndex,
        status: "recorded",
        anchorId: str(event.anchorId),
        triggerReason: str(event.triggerReason),
        toolCallCount: typeof event.toolCallCount === "number" ? event.toolCallCount : undefined,
        evidenceRefCount: typeof event.evidenceRefCount === "number" ? event.evidenceRefCount : undefined,
        validationStatus: str(event.validationStatus),
        contextPressureAtCreation:
          typeof event.contextPressureAtCreation === "number" ? event.contextPressureAtCreation : undefined,
        toolCallCompaction:
          event.toolCallCompaction === "replace" || event.toolCallCompaction === "append"
            ? event.toolCallCompaction
            : undefined,
        replacedToolCallCount:
          typeof event.replacedToolCallCount === "number" ? event.replacedToolCallCount : undefined,
      },
      correlation: correlationFrom(event, `anchor-${segmentIndex}`),
      timestamp,
    });
  }
  if (type === "synthesisTurnRejected") {
    const segmentIndex = typeof event.segmentIndex === "number" ? event.segmentIndex : 0;
    return withSeq({
      kind: "anchor",
      anchor: {
        // New backend events carry the segment so a rejection can settle the
        // correct row even when another session has a live anchor at the same
        // time. Keep the zero-index fallback for legacy traces only.
        segmentIndex,
        status: "rejected",
        rejectedReason: capTimelineText(str(event.reason), 500),
        rejectedPhase: str(event.phase),
      },
      correlation: correlationFrom(event, segmentIndex ? `anchor-${segmentIndex}` : "anchor-rejected"),
      timestamp,
    });
  }
  if (type === "toolWorkspaceCheckpointed") {
    const checkpointId = str(event.checkpointId);
    if (!checkpointId) return null;
    return withSeq({
      kind: "checkpoint",
      checkpoint: {
        checkpointId,
        supersededCheckpointId: str(event.supersededCheckpointId),
        collapsedPairs: typeof event.collapsedPairs === "number" ? event.collapsedPairs : 0,
        retainedPairs: typeof event.retainedPairs === "number" ? event.retainedPairs : 0,
        toolWorkspaceTokensBefore: typeof event.toolWorkspaceTokensBefore === "number" ? event.toolWorkspaceTokensBefore : undefined,
        toolWorkspaceTokensAfter: typeof event.toolWorkspaceTokensAfter === "number" ? event.toolWorkspaceTokensAfter : undefined,
        targetToolWorkspaceTokens: typeof event.targetToolWorkspaceTokens === "number" ? event.targetToolWorkspaceTokens : undefined,
        projectedTokensBefore: typeof event.projectedTokensBefore === "number" ? event.projectedTokensBefore : undefined,
        projectedTokensAfter: typeof event.projectedTokensAfter === "number" ? event.projectedTokensAfter : undefined,
        serializationChannel: str(event.serializationChannel),
        fallbackUsed: event.fallbackUsed === true,
        serializationReason: str(event.serializationReason),
        checkpointReason: str(event.checkpointReason),
        checkpointTrigger: str(event.checkpointTrigger),
        compactedPromptFootprint: typeof event.compactedPromptFootprint === "number" ? event.compactedPromptFootprint : undefined,
        cumulativeInferredUsageContribution: typeof event.cumulativeInferredUsageContribution === "number" ? event.cumulativeInferredUsageContribution : undefined,
        internal: event.internal === true,
      },
      correlation: correlationFrom(event, checkpointId),
      timestamp,
    });
  }
  if (type === "sessionCompactionRequired") {
    const committedBaselineTokens =
      typeof event.committedBaselineTokens === "number" ? event.committedBaselineTokens : 0;
    const liveWorkspaceTokens =
      typeof event.liveWorkspaceTokens === "number" ? event.liveWorkspaceTokens : 0;
    const projectedTokens = typeof event.projectedTokens === "number" ? event.projectedTokens : 0;
    const triggerThreshold =
      typeof event.triggerThreshold === "number" ? event.triggerThreshold : 0;
    const reclaimedPairs = typeof event.reclaimedPairs === "number" ? event.reclaimedPairs : 0;
    const projectedTokensAfterReclaim =
      typeof event.projectedTokensAfterReclaim === "number"
        ? event.projectedTokensAfterReclaim
        : projectedTokens;
    if (triggerThreshold <= 0) return null;
    return withSeq({
      kind: "compactionRequired",
      compaction: {
        sessionId: str(event.sessionId),
        requestId: str(event.requestId),
        committedBaselineTokens,
        liveWorkspaceTokens,
        projectedTokens,
        triggerThreshold,
        reclaimedPairs,
        projectedTokensAfterReclaim,
        message: capTimelineText(str(event.message), 500),
      },
      correlation: correlationFrom(event, "session-compaction-required"),
      timestamp,
    });
  }
  const toolCallId = str(event.toolCallId);
  if (!toolCallId) return null;
  const correlation = correlationFrom(event, toolCallId);

  switch (type) {
    case "toolCallStarted": {
      const status = event.status === "running" ? "running" : "pending";
      return withSeq({
        kind: "started",
        toolCallId,
        toolName: str(event.toolName) ?? "tool",
        status,
        target: asTargetView(event.targetView),
        correlation,
        timestamp,
      });
    }
    case "permissionRequested": {
      const permission: PermissionDetail = {
        actionClass: str(event.actionClass) ?? str(event.actionType) ?? "",
        actionType: str(event.actionType),
        userFacingTitle: str(event.userFacingTitle),
        userFacingRisk: str(event.userFacingRisk),
        reason: str(event.reason),
      };
      return withSeq({
        kind: "permissionRequested",
        toolCallId,
        toolName: str(event.toolName),
        permission,
        target: asTargetView(event.targetView),
        correlation,
        timestamp,
      });
    }
    case "toolExecutionResumed":
      return withSeq({ kind: "resumed", toolCallId, correlation, timestamp });
    // A session/standing grant clears the call without ever prompting, so it
    // emits neither permissionRequested nor permissionResolved. Treat it as the
    // resume it is — otherwise the row sits at `pending` until it finishes and
    // the badge reports permission history instead of run state.
    case "permissionGranted":
      return withSeq({ kind: "resumed", toolCallId, correlation, timestamp });
    case "permissionResolved":
      return withSeq({
        kind: "permissionResolved",
        toolCallId,
        allowed: event.allowed === true,
        decision: str(event.decision),
        correlation,
        timestamp,
      });
    case "toolExecutionDenied":
      return withSeq({ kind: "denied", toolCallId, correlation, timestamp });
    case "permissionTimedOut":
      return withSeq({ kind: "timedOut", toolCallId, correlation, timestamp });
    case "toolExecuted": {
      const backgroundHandle = event.background === true && event.output && typeof event.output === "object"
        ? str((event.output as Record<string, unknown>).handle)
        : undefined;
      const status = backgroundSnapshotToolStatus(event)
        ?? normalizeToolCallStatus(event.status)
        ?? (event.ok === true ? "success" : "failed");
      return withSeq({
        kind: "executed",
        toolCallId,
        toolName: str(event.toolName) ?? "tool",
        status,
        target: asTargetView(event.targetView),
        runtime: str(event.runtime),
        output: asOutputView(event.outputView),
        backgroundHandle,
        semantics: asSemanticsView(event.semanticsView),
        error: str(event.error),
        repairGroupId: str(event.repairGroupId),
        repairsToolCallId: str(event.repairsToolCallId),
        repairedByToolCallId: str(event.repairedByToolCallId),
        correlation,
        timestamp,
      });
    }
    default:
      return null;
  }
}

// ---------------------------------------------------------------------------
// Reducer
// ---------------------------------------------------------------------------

export function createTimeline(host: ToolTimelineHost): ToolTimeline {
  return { schemaVersion: TOOL_TIMELINE_SCHEMA_VERSION, host, items: [] };
}

export function ensureTimeline(
  existing: ToolTimeline | undefined,
  host: ToolTimelineHost,
): ToolTimeline {
  return existing ?? createTimeline(host);
}

function findToolIndex(
  timeline: ToolTimeline,
  toolCallId: string,
): { groupIndex: number; toolIndex: number } | null {
  for (let groupIndex = 0; groupIndex < timeline.items.length; groupIndex += 1) {
    const item = timeline.items[groupIndex];
    if (item.kind !== "toolGroup") continue;
    const toolIndex = item.tools.findIndex((tool) => tool.toolCallId === toolCallId);
    if (toolIndex >= 0) return { groupIndex, toolIndex };
  }
  return null;
}

/** Append a non-empty prose segment as a `progress` item. Tool I/O is never
 *  routed here — only model-generated prose. */
export function flushProgress(timeline: ToolTimeline, prose: string): ToolTimeline {
  return appendProse(timeline, prose, "progress");
}

/** The same, for reasoning emitted between tool rounds. Separate from
 *  `flushProgress` only so the renderer can tell thinking from narration. */
export function flushReasoning(timeline: ToolTimeline, reasoning: string): ToolTimeline {
  return appendProse(timeline, reasoning, "reasoning");
}

function appendProse(
  timeline: ToolTimeline,
  prose: string,
  kind: "progress" | "reasoning",
): ToolTimeline {
  // Ordinary output keeps its exact source: trimming can destroy indented
  // code, and truncating can leave a code fence or diagram unterminated.
  const content = kind === "progress" ? prose : prose.trim();
  if (!content.trim()) return timeline;
  return {
    ...timeline,
    items: [...timeline.items, { kind, id: makeId(kind), content }],
  };
}

/** Remove prose items by their exact inserted ids (mid-stream transport
 *  recovery rollback). The ids are the identity the live reasoning-progress
 *  subscriber reported when the abandoned pass's rows were created, so only
 *  those rows are removed — a previously committed row with identical text is
 *  never touched. Both prose kinds are candidates: the subscriber that reports
 *  these ids writes `reasoning` rows, so matching `progress` alone would leave
 *  an abandoned pass's thinking on screen. Tool groups, checkpoints and cards
 *  are never touched. */
export function removeProgressItemsById(timeline: ToolTimeline, ids: string[]): ToolTimeline {
  const dropped = new Set(ids.filter(Boolean));
  if (dropped.size === 0) return timeline;
  const items = timeline.items.filter(
    (item) => !((item.kind === "progress" || item.kind === "reasoning") && dropped.has(item.id)),
  );
  if (items.length === timeline.items.length) return timeline;
  return { ...timeline, items };
}

/** Append a compact artifact-reference item (e.g. the accepted implementation
 *  plan) instead of persisting the full artifact blob as progress prose. */
export function appendArtifactLink(
  timeline: ToolTimeline,
  ref: ArtifactLinkDescriptor,
): ToolTimeline {
  return {
    ...timeline,
    items: [
      ...timeline.items,
      { kind: "artifactLink", id: makeId("artifact-link"), ...ref },
    ],
  };
}

/** Whitespace-normalized comparison used to decide whether a chunk of flushed
 *  prose IS an artifact that already lives elsewhere (so it can be replaced by a
 *  compact link rather than dumped verbatim). Tolerant of streaming whitespace
 *  drift: matches when either side contains the other's normalized body. */
export function proseMatchesArtifact(prose: string, artifact: string): boolean {
  const normalize = (value: string) => value.replace(/\s+/g, " ").trim();
  const a = normalize(prose);
  const b = normalize(artifact);
  if (!a || !b || b.length < 40) return false;
  return a === b || a.includes(b) || b.includes(a);
}

function statusForEvent(event: NormalizedToolLifecycleEvent): ToolCallStatus {
  switch (event.kind) {
    case "started":
      return event.status;
    case "permissionRequested":
      return "permission_required";
    case "resumed":
      return "running";
    case "permissionResolved":
      if (event.allowed) return "running";
      return event.decision === "timeout" || event.decision === "cancelled" ? "cancelled" : "denied";
    case "denied":
      return "denied";
    case "timedOut":
      return "cancelled";
    case "executed":
      return event.status;
  }
}

/** Resolve the next status with the terminal-precedence guard: a terminal row
 *  is only changed by the authoritative `toolExecuted` event, and a row is
 *  never downgraded from a later phase back to `pending`. */
function nextStatus(
  current: ToolCallStatus,
  candidate: ToolCallStatus,
  authoritative: boolean,
): ToolCallStatus {
  if (isTerminalStatus(current)) return authoritative ? candidate : current;
  if (candidate === "pending" && current !== "pending") return current;
  return candidate;
}

function createRowFromEvent(event: NormalizedToolLifecycleEvent): ToolCall {
  const toolName =
    "toolName" in event && event.toolName ? event.toolName : "tool";
  const target =
    "target" in event && event.target ? event.target : { summary: toolName };
  return capToolCallStrings({
    toolCallId: event.toolCallId,
    toolName,
    status: statusForEvent(event),
    target,
    correlation: event.correlation,
    runtime: "runtime" in event ? event.runtime : undefined,
    output: "output" in event ? event.output : undefined,
    backgroundHandle: "backgroundHandle" in event ? event.backgroundHandle : undefined,
    semantics: "semantics" in event ? event.semantics : undefined,
    error: "error" in event ? event.error : undefined,
    permission: "permission" in event ? event.permission : undefined,
    origin: "origin" in event ? str((event as unknown as Record<string, unknown>).origin) : undefined,
    repairGroupId: "repairGroupId" in event ? event.repairGroupId : undefined,
    repairsToolCallId: "repairsToolCallId" in event ? event.repairsToolCallId : undefined,
    repairedByToolCallId: "repairedByToolCallId" in event ? event.repairedByToolCallId : undefined,
    startedAt: event.timestamp,
    updatedAt: event.timestamp,
    lastEventSeq: event.seq,
  });
}

function mergeRow(row: ToolCall, event: NormalizedToolLifecycleEvent): ToolCall {
  // Stale-event guard (TIMELINE-ORDER-001): a lower/equal-seq event arriving
  // after a higher-seq one (or a duplicate at the same sequence) must not
  // mutate the row. This protects a terminal state
  // (denied/cancelled/success/failed) from being overwritten by a late earlier
  // event — including a stale authoritative `toolExecuted`.
  if (event.seq !== undefined && row.lastEventSeq !== undefined && event.seq <= row.lastEventSeq) {
    return row;
  }
  const candidate = statusForEvent(event);
  const status = nextStatus(row.status, candidate, event.kind === "executed");
  const lastEventSeq =
    event.seq !== undefined ? Math.max(row.lastEventSeq ?? 0, event.seq) : row.lastEventSeq;
  const target = ("target" in event && event.target) || row.target;
  return capToolCallStrings({
    ...row,
    status,
    toolName: ("toolName" in event && event.toolName) || row.toolName,
    target: row.target.activityTitle && target.activityTitle !== row.target.activityTitle
      ? { ...target, activityTitle: row.target.activityTitle }
      : target,
    // PermissionDetail only ever comes from permissionRequested; the executed
    // event's bare permission string must not clobber the rich detail.
    permission: ("permission" in event && event.permission) || row.permission,
    origin: ("origin" in event && str((event as unknown as Record<string, unknown>).origin)) || row.origin,
    runtime: ("runtime" in event && event.runtime) || row.runtime,
    output: ("output" in event && event.output) || row.output,
    backgroundHandle: ("backgroundHandle" in event && event.backgroundHandle) || row.backgroundHandle,
    semantics: ("semantics" in event && event.semantics) || row.semantics,
    error: ("error" in event && event.error) || row.error,
    repairGroupId: ("repairGroupId" in event && event.repairGroupId) || row.repairGroupId,
    repairsToolCallId: ("repairsToolCallId" in event && event.repairsToolCallId) || row.repairsToolCallId,
    repairedByToolCallId: ("repairedByToolCallId" in event && event.repairedByToolCallId) || row.repairedByToolCallId,
    updatedAt: event.timestamp ?? row.updatedAt,
    lastEventSeq,
  });
}

function appendToolRow(timeline: ToolTimeline, row: ToolCall): ToolTimeline {
  const items = [...timeline.items];
  const last = items[items.length - 1];
  if (last && last.kind === "toolGroup") {
    const tools = [...last.tools, row];
    items[items.length - 1] = { ...last, tools, title: groupTitle(tools) };
  } else {
    items.push({ kind: "toolGroup", id: `group-${row.toolCallId}`, title: groupTitle([row]), tools: [row] });
  }
  return { ...timeline, items };
}

function mutateTool(
  timeline: ToolTimeline,
  toolCallId: string,
  updater: (row: ToolCall) => ToolCall,
): ToolTimeline {
  let changed = false;
  const items = timeline.items.map((item) => {
    if (item.kind !== "toolGroup") return item;
    if (!item.tools.some((tool) => tool.toolCallId === toolCallId)) return item;
    const tools = item.tools.map((tool) => {
      if (tool.toolCallId !== toolCallId) return tool;
      const next = updater(tool);
      if (next !== tool) changed = true;
      return next;
    });
    if (!changed) return item;
    return { ...item, tools, title: groupTitle(tools) };
  });
  return changed ? { ...timeline, items } : timeline;
}

/** Apply one normalized event to the timeline.
 *
 *  - New `toolCallId`: flush `pendingProse` into a progress item first
 *    (prose-flush ordering), then create exactly one keyed row.
 *  - Existing `toolCallId`: mutate that one row in place — never append, never
 *    flush prose (tool lifecycle, not narration).
 */
/**
 * Write the round's thinking into its row as it streams.
 *
 * The row is opened by the first reasoning token and rewritten in place on
 * every one after it, so the thinking appears where it will stay rather than
 * being staged somewhere else and moved once the round ends. `content` is
 * always the whole of the current round's reasoning, which is what makes this
 * safe to call repeatedly — and what lets a transport rewind shorten or remove
 * the row simply by passing less.
 */
export function upsertOpenReasoning(
  timeline: ToolTimeline,
  rowId: string,
  content: string,
): ToolTimeline {
  const trimmed = content.trim();
  const index = timeline.items.findIndex((item) => item.id === rowId);
  if (!trimmed) {
    if (index === -1) return timeline;
    const items = [...timeline.items];
    items.splice(index, 1);
    return { ...timeline, items };
  }
  if (index === -1) {
    return { ...timeline, items: [...timeline.items, { kind: "reasoning", id: rowId, content: trimmed }] };
  }
  const existing = timeline.items[index];
  if (existing.kind !== "reasoning" || existing.content === trimmed) return timeline;
  const items = [...timeline.items];
  items[index] = { kind: "reasoning", id: rowId, content: trimmed };
  return { ...timeline, items };
}

export function applyToolEvent(
  timeline: ToolTimeline,
  event: NormalizedToolEvent,
  pendingProse = "",
): ToolTimeline {
  if (event.kind === "compactionRequired") {
    const flushed = flushProgress(timeline, pendingProse);
    return {
      ...flushed,
      items: [
        ...flushed.items,
        {
          kind: "compactionRequired",
          id: makeId("session-compaction-required"),
          compaction: event.compaction,
        },
      ],
    };
  }
  if (event.kind === "checkpoint") {
    const flushed = flushProgress(timeline, pendingProse);
    return {
      ...flushed,
      items: [
        ...flushed.items,
        { kind: "checkpoint", id: makeId("checkpoint"), checkpoint: event.checkpoint },
      ],
    };
  }
  if (event.kind === "anchor") {
    const flushed = flushProgress(timeline, pendingProse);
    // One row per anchor across its whole lifecycle: the gate opens it as
    // `running` and the outcome settles it in place. Persisted records and
    // late live events also upsert by stable anchor id/segment, so hydration
    // can safely replay a record that was already rendered before navigation.
    const anchorIndex = [...flushed.items]
      .map((item, index) => ({ item, index }))
      .reverse()
      .find(
        ({ item }) =>
          item.kind === "anchor" &&
          ((Boolean(event.anchor.anchorId) && item.anchor.anchorId === event.anchor.anchorId) ||
            (event.anchor.segmentIndex > 0 && item.anchor.segmentIndex === event.anchor.segmentIndex) ||
            (event.anchor.segmentIndex === 0 && item.anchor.status === "running")),
      )?.index;

    if (anchorIndex !== undefined) {
      const existing = flushed.items[anchorIndex];
      const merged: SegmentAnchor =
        existing.kind === "anchor"
          ? {
              ...existing.anchor,
              ...event.anchor,
              // The opening event knows the segment; a legacy rejection does
              // not. A terminal recorded event always wins over an earlier
              // rejection/repair row, never the other way around.
              segmentIndex: event.anchor.segmentIndex || existing.anchor.segmentIndex,
              status:
                existing.anchor.status === "recorded" && event.anchor.status !== "recorded"
                  ? "recorded"
                  : event.anchor.status,
              ...(event.anchor.status === "recorded"
                ? { rejectedReason: undefined, rejectedPhase: undefined }
                : {}),
            }
          : event.anchor;
      const items = [...flushed.items];
      items[anchorIndex] = { kind: "anchor", id: items[anchorIndex].id, anchor: merged };
      return { ...flushed, items };
    }
    const stableId = event.anchor.anchorId
      ? `anchor-${event.anchor.anchorId}`
      : makeId("anchor");
    return {
      ...flushed,
      items: [...flushed.items, { kind: "anchor", id: stableId, anchor: event.anchor }],
    };
  }
  const located = findToolIndex(timeline, event.toolCallId);
  if (!located) {
    const flushed = flushProgress(timeline, pendingProse);
    return appendToolRow(flushed, createRowFromEvent(event));
  }
  return mutateTool(timeline, event.toolCallId, (row) => mergeRow(row, event));
}

/** Convenience for callers/tests holding a raw execution-stream event. */
export function applyRawEvent(
  timeline: ToolTimeline,
  event: ExecutionEvent,
  pendingProse = "",
): ToolTimeline {
  const normalized = normalizeExecutionEvent(event);
  if (!normalized) return timeline;
  return applyToolEvent(timeline, normalized, pendingProse);
}

/** Convert one durable Rust anchor into the same normalized lifecycle shape as
 * the live `segmentAnchorCreated` event. Keeping this conversion pure lets
 * session reopen/restart hydrate through the normal reducer, which is what
 * gives live + persisted delivery one dedupe rule. */
export function persistedAnchorToEvent(
  record: PersistedSegmentAnchor,
): NormalizedToolEvent | null {
  if (
    !record.sessionId ||
    !record.anchorId ||
    !record.requestId ||
    // Older backend summaries omit runId/route; neither field is necessary
    // to identify an anchor (session + request + anchorId is authoritative).
    !record.createdAt ||
    !Number.isFinite(record.segmentIndex) ||
    record.segmentIndex <= 0
  ) {
    return null;
  }
  return {
    kind: "anchor",
    anchor: {
      segmentIndex: record.segmentIndex,
      status: "recorded",
      anchorId: record.anchorId,
      triggerReason: record.triggerReason || undefined,
      toolCallCount: typeof record.toolCallCount === "number" ? record.toolCallCount : undefined,
      evidenceRefCount:
        typeof record.evidenceRefCount === "number" ? record.evidenceRefCount : undefined,
      validationStatus: record.validationStatus || undefined,
      contextPressureAtCreation:
        typeof record.contextPressureAtCreation === "number"
          ? record.contextPressureAtCreation
          : undefined,
    },
    correlation: {
      toolCallId: `anchor-${record.segmentIndex}`,
      requestId: record.requestId,
    },
    timestamp: record.createdAt,
  };
}

/** Merge durable anchors for one session into a message timeline. Records
 * from another session are ignored even if a caller accidentally supplies
 * them; the owner boundary is checked again at this pure layer. */
export function hydratePersistedAnchors(
  timeline: ToolTimeline,
  records: readonly PersistedSegmentAnchor[],
  sessionId: string,
): ToolTimeline {
  return records
    .filter((record) => record.sessionId === sessionId)
    .sort((left, right) =>
      left.segmentIndex - right.segmentIndex ||
      left.createdAt.localeCompare(right.createdAt) ||
      left.anchorId.localeCompare(right.anchorId),
    )
    .reduce((next, record) => {
      const event = persistedAnchorToEvent(record);
      return event ? applyToolEvent(next, event) : next;
    }, timeline);
}

/** Look up a single tool row by id (helper for callers/tests). */
export function findToolCall(timeline: ToolTimeline, toolCallId: string): ToolCall | undefined {
  for (const item of timeline.items) {
    if (item.kind !== "toolGroup") continue;
    const found = item.tools.find((tool) => tool.toolCallId === toolCallId);
    if (found) return found;
  }
  return undefined;
}

/** Count rows for a tool id across the whole timeline — must be exactly 1. */
export function countToolRows(timeline: ToolTimeline, toolCallId: string): number {
  let count = 0;
  for (const item of timeline.items) {
    if (item.kind !== "toolGroup") continue;
    count += item.tools.filter((tool) => tool.toolCallId === toolCallId).length;
  }
  return count;
}

// ---------------------------------------------------------------------------
// Inline diff cards — fed by the backend code-mode diff lifecycle events. These
// arrive as `codeWritten` execution events (never part of the tool lifecycle),
// so they have a dedicated decoder + reducer keyed by file path.
// ---------------------------------------------------------------------------

export interface DiffCardEvent {
  path: string;
  lifecycle: DiffCardLifecycle;
  added?: number;
  removed?: number;
  // Backend-owned correlation to the assistant turn that produced the edit.
  // Present once the backend threads turn provenance; the store prefers it over
  // the active-message fallback.
  hostMessageId?: string;
  evidenceId?: string;
  coverage?: "tracked" | "untracked_mutation" | "unsupported";
}

const CODE_MODE_DIFF_LIFECYCLE: Record<string, DiffCardLifecycle> = {
  codeModePendingDiff: "pending",
  codeModeDiffApplied: "applied",
  codeModeDiffUndone: "undone",
  codeModeDiffRejected: "rejected",
};

function num(value: unknown): number | undefined {
  return typeof value === "number" && Number.isFinite(value) ? value : undefined;
}

/** Decode a raw execution event into a diff-card event, or null if it is not a
 *  code-mode diff lifecycle event. `codeModeDiffAccepted` is intentionally
 *  ignored — the authoritative `codeModeDiffApplied` fires alongside it. */
export function normalizeDiffCardEvent(event: ExecutionEvent): DiffCardEvent | null {
  const type = str(event.type);
  if (type !== "codeWritten") return null;
  const codeModeEvent = str(event.codeModeEvent);
  if (!codeModeEvent) return null;
  const lifecycle = CODE_MODE_DIFF_LIFECYCLE[codeModeEvent];
  if (!lifecycle) return null;
  const payload =
    event.payload && typeof event.payload === "object" && !Array.isArray(event.payload)
      ? (event.payload as Record<string, unknown>)
      : {};
  const path = str(payload.path);
  if (!path) return null;
  return {
    path,
    lifecycle,
    added: num(payload.added),
    removed: num(payload.removed),
    // Correlation belongs to the execution-event envelope. Some older/code-mode
    // emitters duplicated it into payload, but requiring that duplication made
    // a successfully applied edit visible in Live Diff while silently dropping
    // its transcript card. Prefer the authoritative envelope and retain the
    // nested fields only for legacy records.
    hostMessageId:
      str(event.hostMessageId) ??
      str(payload.hostMessageId) ??
      str(payload.turnId),
    evidenceId: str(event.evidenceId) ?? str(payload.evidenceId),
    coverage: payload.coverage === "tracked" ||
      payload.coverage === "untracked_mutation" ||
      payload.coverage === "unsupported"
      ? payload.coverage
      : undefined,
  };
}

/** Upsert a diff card keyed by file path: a repeated event for the same path
 *  mutates the existing card in place (never appends a duplicate). */
export function applyDiffCardEvent(timeline: ToolTimeline, event: DiffCardEvent): ToolTimeline {
  const index = timeline.items.findIndex(
    (item) => item.kind === "diffCard" && item.path === event.path,
  );
  if (index >= 0) {
    const existing = timeline.items[index];
    if (existing.kind !== "diffCard") return timeline;
    const items = timeline.items.slice();
    items[index] = {
      ...existing,
      lifecycle: event.lifecycle,
      added: event.added ?? existing.added,
      removed: event.removed ?? existing.removed,
      evidenceId: event.evidenceId ?? existing.evidenceId,
      coverage: event.coverage ?? existing.coverage,
    };
    return { ...timeline, items };
  }
  return {
    ...timeline,
    items: [
      ...timeline.items,
      {
        kind: "diffCard",
        id: makeId("diff-card"),
        path: event.path,
        added: event.added ?? 0,
        removed: event.removed ?? 0,
        lifecycle: event.lifecycle,
        evidenceId: event.evidenceId,
        coverage: event.coverage,
      },
    ],
  };
}

// ---------------------------------------------------------------------------
// Generated-image cards — fed by the backend image-generation lifecycle
// (image-generation spec §6.4). Four events, one card, keyed by `imageId`:
// started (placeholder at the final footprint), progressed (a partial frame),
// completed (the result), failed. Like diff cards these are not part of the
// tool lifecycle, so they get their own decoder and reducer.
// ---------------------------------------------------------------------------

export interface ImageCardEvent {
  imageId: string;
  status: ImageCardStatus;
  providerId: string;
  hostMessageId?: string;
  prompt?: string;
  path?: string;
  mimeType?: string;
  width?: number;
  height?: number;
  byteLength?: number;
  modelId?: string;
  imageBase64?: string;
  partial?: boolean;
  error?: string;
  classification?: string;
}

const IMAGE_EVENT_STATUS: Record<string, ImageCardStatus> = {
  imageGenerationStarted: "generating",
  imageGenerationProgressed: "generating",
  imageGenerationCompleted: "ready",
  imageGenerationFailed: "failed",
};

export function normalizeImageCardEvent(event: ExecutionEvent): ImageCardEvent | null {
  const type = str(event.type);
  if (!type) return null;
  const status = IMAGE_EVENT_STATUS[type];
  if (!status) return null;
  const imageId = str(event.imageId);
  if (!imageId) return null;
  return {
    imageId,
    status,
    providerId: str(event.providerId) ?? "chatgpt",
    hostMessageId: str(event.hostMessageId),
    prompt: str(event.prompt),
    path: str(event.path),
    mimeType: str(event.mimeType),
    width: num(event.width),
    height: num(event.height),
    byteLength: num(event.byteLength),
    modelId: str(event.modelId),
    imageBase64: str(event.imageBase64),
    partial: type === "imageGenerationProgressed",
    error: str(event.providerMessage),
    classification: str(event.classification),
  };
}

/** Upsert one image card keyed by `imageId`. A late progressive frame can never
 *  overwrite a completed image — the backend stream enforces final-over-partial
 *  precedence, and so does this reducer, because the two are ordered by
 *  different clocks. */
export function applyImageCardEvent(
  timeline: ToolTimeline,
  event: ImageCardEvent,
): ToolTimeline {
  const index = timeline.items.findIndex(
    (item) => item.kind === "imageCard" && item.id === event.imageId,
  );
  const incoming: Partial<ImageCardItem> = {
    status: event.status,
    providerId: event.providerId,
    prompt: event.prompt,
    path: event.path,
    mimeType: event.mimeType,
    width: event.width,
    height: event.height,
    byteLength: event.byteLength,
    modelId: event.modelId,
    imageBase64: event.imageBase64,
    partial: event.partial,
    error: event.error,
    classification: event.classification,
  };
  // Drop undefined so a later event never erases a field an earlier one set
  // (the completed event carries no `classification`, the partial frames carry
  // no `path`).
  for (const key of Object.keys(incoming) as (keyof ImageCardItem)[]) {
    if (incoming[key] === undefined) delete incoming[key];
  }
  if (index >= 0) {
    const existing = timeline.items[index];
    if (existing.kind !== "imageCard") return timeline;
    if (existing.status === "ready" && event.partial) return timeline;
    const items = timeline.items.slice();
    items[index] = { ...existing, ...incoming } as ImageCardItem;
    return { ...timeline, items };
  }
  return {
    ...timeline,
    items: [
      ...timeline.items,
      { kind: "imageCard", id: event.imageId, status: event.status, providerId: event.providerId, ...incoming } as ImageCardItem,
    ],
  };
}

/** Strip live image frames before persistence. The durable record of a
 *  generated image is the file on disk plus the path on the card; carrying the
 *  base64 into the session file would multiply its size by the image. */
export function stripTimelineImageFrames(timeline?: ToolTimeline): ToolTimeline | undefined {
  if (!timeline) return timeline;
  if (!timeline.items.some((item) => item.kind === "imageCard" && item.imageBase64)) {
    return timeline;
  }
  return {
    ...timeline,
    items: timeline.items.map((item) => {
      if (item.kind !== "imageCard" || !item.imageBase64) return item;
      const { imageBase64: _dropped, ...rest } = item;
      return { ...rest, partial: false };
    }),
  };
}

// ---------------------------------------------------------------------------
// Retention bounds (heap-growth guard)
//
// A multi-thousand-tool session must not grow the webview heap without bound.
// Two mechanisms, both pure reducers applied by the store:
//   1. String caps at ingestion — no single tool row may retain an unbounded
//      stdout/stderr/diff body in JavaScript memory, even inside the recent
//      window.
//   2. Window pruning — only the most recent `TIMELINE_FULL_RETENTION_WINDOW`
//      items keep their full payloads. Older terminal records are replaced by
//      lightweight summaries (ids, status, tool name, timestamps, summary
//      line); their heavy payloads remain recoverable from the backend
//      execution log via `toolCallId` (see `detailPruned`).
// ---------------------------------------------------------------------------

/** Items (newest-first count) whose full payloads stay in frontend state.
 *  Matches the render window in ToolTimelineBlock. */
export const TIMELINE_FULL_RETENTION_WINDOW = 120;

export const TIMELINE_STRING_CAPS = {
  /** stdout / stderr / text bodies per tool row. */
  outputChars: 10_000,
  /** Unified-diff body per file edit (backend already bounds at source). */
  diffChars: 20_000,
  /** Command previews and error strings. */
  commandChars: 2_000,
  errorChars: 4_000,
} as const;

function capString(value: string | undefined, max: number): string | undefined {
  if (value === undefined || value.length <= max) return value;
  return `${value.slice(0, max).trimEnd()}\n… truncated (${value.length - max} more characters)`;
}

/** Bound every large string retained on a tool row. Identity-preserving: the
 *  same object is returned when nothing exceeds a cap. */
export function capToolCallStrings(row: ToolCall): ToolCall {
  const caps = TIMELINE_STRING_CAPS;
  let changed = false;
  let output = row.output;
  if (output) {
    const stdout = capString(output.stdout, caps.outputChars);
    const stderr = capString(output.stderr, caps.outputChars);
    const text = capString(output.text, caps.outputChars);
    if (stdout !== output.stdout || stderr !== output.stderr || text !== output.text) {
      output = { ...output, stdout, stderr, text };
      changed = true;
    }
  }
  let semantics = row.semantics;
  if (semantics?.kind === "fileEdit" && semantics.diff && semantics.diff.length > caps.diffChars) {
    semantics = { ...semantics, diff: capString(semantics.diff, caps.diffChars), truncated: true };
    changed = true;
  }
  let target = row.target;
  if (target.commandPreview && target.commandPreview.length > caps.commandChars) {
    target = { ...target, commandPreview: capString(target.commandPreview, caps.commandChars) };
    changed = true;
  }
  const error = capString(row.error, caps.errorChars);
  if (error !== row.error) changed = true;
  return changed ? { ...row, output, semantics, target, error } : row;
}

/** Replace a terminal tool row's heavy payloads with a lightweight summary:
 *  ids, status, tool name, timestamps, the one-line target summary, and small
 *  scalar outputs stay; stdout/stderr/text/diff/error bodies and permission
 *  detail are dropped. `detailPruned` marks the row as backend-recoverable. */
export function summarizeToolCallDetail(row: ToolCall): ToolCall {
  if (row.detailPruned || !isTerminalStatus(row.status)) return row;
  const hasHeavyPayload =
    row.output?.stdout !== undefined ||
    row.output?.stderr !== undefined ||
    row.output?.text !== undefined ||
    (row.semantics?.kind === "fileEdit" && row.semantics.diff !== undefined) ||
    (row.semantics?.kind === "commandExecution" && row.semantics.commands.length > 0) ||
    row.error !== undefined ||
    row.permission !== undefined;
  if (!hasHeavyPayload) return row;
  const output: ToolOutputView | undefined = row.output
    ? {
        exitCode: row.output.exitCode,
        matchCount: row.output.matchCount,
        entryCount: row.output.entryCount,
        useTool: row.output.useTool,
        instruction: row.output.instruction,
      }
    : undefined;
  const semantics: ToolSemanticsView | undefined =
    row.semantics?.kind === "fileEdit"
      ? { ...row.semantics, diff: undefined, truncated: row.semantics.truncated || row.semantics.diff !== undefined }
      : row.semantics?.kind === "commandExecution"
        ? { ...row.semantics, commands: [] }
        : undefined;
  return {
    toolCallId: row.toolCallId,
    toolName: row.toolName,
    status: row.status,
    target: {
      summary: row.target.summary,
      path: row.target.path,
    },
    correlation: row.correlation,
    runtime: row.runtime,
    output,
    semantics,
    error: row.error !== undefined ? capString(row.error, 200) : undefined,
    repairGroupId: row.repairGroupId,
    repairsToolCallId: row.repairsToolCallId,
    repairedByToolCallId: row.repairedByToolCallId,
    startedAt: row.startedAt,
    updatedAt: row.updatedAt,
    lastEventSeq: row.lastEventSeq,
    detailPruned: true,
  };
}

/** Bound retained frontend timeline data: the last `window` items keep full
 *  payloads; older items are rewritten to lightweight summaries. Live
 *  (non-terminal) tool rows are never pruned regardless of position.
 *  Identity-preserving when nothing needs pruning. */
export function pruneTimelineForRetention(
  timeline: ToolTimeline,
  window = TIMELINE_FULL_RETENTION_WINDOW,
): ToolTimeline {
  if (timeline.items.length <= window) return timeline;
  const boundary = timeline.items.length - window;
  let changed = false;
  const items = timeline.items.map((item, index) => {
    if (index >= boundary) return item;
    if (item.kind === "reasoning" || item.kind === "progress") {
      return item;
    }
    // A generated image outside the recent window drops its frame: half a
    // megabyte of base64 per image is exactly the unbounded retention this
    // window exists to prevent, and the card rehydrates from `path` on demand.
    if (item.kind === "imageCard") {
      if (!item.imageBase64) return item;
      changed = true;
      const { imageBase64: _dropped, ...rest } = item;
      return { ...rest, partial: false };
    }
    if (item.kind !== "toolGroup") return item;
    let toolsChanged = false;
    const tools = item.tools.map((tool) => {
      const summarized = summarizeToolCallDetail(tool);
      if (summarized !== tool) toolsChanged = true;
      return summarized;
    });
    if (!toolsChanged) return item;
    changed = true;
    return { ...item, tools };
  });
  return changed ? { ...timeline, items } : timeline;
}

/** A detached live chat can have newer local narration than its session JSON,
 * while Rust's session load can have recovered missing terminal tool calls
 * from the execution log. Keep the live presentation but merge the durable
 * rows by toolCallId; never replace live tool work with an older checkpoint. */
export function mergeDurableToolTimeline(
  held: ToolTimeline | undefined,
  recovered: ToolTimeline | undefined,
): ToolTimeline | undefined {
  if (!recovered) return held;
  if (!held) return recovered;
  if (held.host.messageId !== recovered.host.messageId ||
      (held.host.requestId && recovered.host.requestId && held.host.requestId !== recovered.host.requestId)) {
    return held;
  }
  let items = held.items;
  let changed = false;
  const terminal = new Set<ToolCallStatus>(["success", "failed", "lost", "denied", "blocked", "review", "redirect", "cancelled", "repaired"]);
  const durableRows = new Map<string, ToolCall>();
  for (const group of recovered.items) {
    if (group.kind !== "toolGroup") continue;
    for (const row of group.tools) durableRows.set(row.toolCallId, row);
  }
  items = items.map((item) => {
    if (item.kind !== "toolGroup") return item;
    let updated = false;
    const tools = item.tools.map((row) => {
      const durable = durableRows.get(row.toolCallId);
      if (!durable || terminal.has(row.status) || !terminal.has(durable.status)) return row;
      updated = true;
      return { ...row, status: durable.status, updatedAt: durable.updatedAt,
        output: row.output ?? durable.output };
    });
    if (!updated) return item;
    changed = true;
    return { ...item, tools };
  });
  const seen = new Set(items.flatMap((item) => item.kind === "toolGroup" ? item.tools.map((tool) => tool.toolCallId) : []));
  for (const [index, group] of recovered.items.entries()) {
    if (group.kind !== "toolGroup") continue;
    const missing = group.tools.filter((row) => !seen.has(row.toolCallId));
    if (!missing.length) continue;
    for (const row of missing) seen.add(row.toolCallId);
    const existingGroupIndex = items.findIndex((item) => item.kind === "toolGroup" && item.id === group.id);
    if (existingGroupIndex !== -1) {
      items = items.map((item, i) => i === existingGroupIndex && item.kind === "toolGroup"
        ? { ...item, tools: [...item.tools, ...missing] } : item);
    } else {
      const followingToolIds = new Set(recovered.items.slice(index + 1).flatMap((item) =>
        item.kind === "toolGroup" ? item.tools.map((tool) => tool.toolCallId) : []));
      const followingIndex = items.findIndex((item) => item.kind === "toolGroup" &&
        item.tools.some((tool) => followingToolIds.has(tool.toolCallId)));
      const lastGroupIndex = items.reduce((last, item, itemIndex) =>
        item.kind === "toolGroup" ? itemIndex : last, -1);
      const insertAt = followingIndex >= 0 ? followingIndex
        : lastGroupIndex < 0 ? items.length : lastGroupIndex + 1;
      items = [...items.slice(0, insertAt), { ...group, tools: missing }, ...items.slice(insertAt)];
    }
    changed = true;
  }
  // Rust's durable worker checkpoint now saves ordered reasoning rows too.
  // The live renderer gives these rows different IDs, so compare their actual
  // content before inserting; otherwise a background reconcile duplicates
  // every reasoning update in an active chat.
  for (const [index, row] of recovered.items.entries()) {
    if (row.kind !== "reasoning" || !row.content.trim()) continue;
    if (items.some((item) => item.kind === "reasoning"
      && (item.id === row.id || item.content === row.content
        || item.content.startsWith(row.content)))) continue;
    const followingToolIds = new Set(recovered.items.slice(index + 1).flatMap((item) =>
      item.kind === "toolGroup" ? item.tools.map((tool) => tool.toolCallId) : []));
    const nextGroup = items.findIndex((item) => item.kind === "toolGroup"
      && item.tools.some((tool) => followingToolIds.has(tool.toolCallId)));
    const insertAt = nextGroup < 0 ? items.length : nextGroup;
    items = [...items.slice(0, insertAt), row, ...items.slice(insertAt)];
    changed = true;
  }
  return changed ? pruneTimelineForRetention({ ...held, items }) : held;
}

export function progressItems(timeline: ToolTimeline): Array<{ id: string; content: string }> {
  return timeline.items.filter(
    (item): item is { kind: "progress"; id: string; content: string } => item.kind === "progress",
  );
}
