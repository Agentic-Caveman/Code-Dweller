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
// live store (toolTimelineStore) uses `requestId`/`taskId`/`toolCallId` only as
// lookup keys, never to infer the host.
// ---------------------------------------------------------------------------

import type { ExecutionEvent } from "../ipc/executionStream";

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
  | "cancelled";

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
]);

export function normalizeToolCallStatus(status: unknown): ToolCallStatus | null {
  if (status === "execution_failed") return "failed";
  return typeof status === "string" && TOOL_CALL_STATUSES.has(status as ToolCallStatus)
    ? (status as ToolCallStatus)
    : null;
}

export type ToolTimelineSource = "chat" | "agentic" | "code";

export interface ToolCorrelation {
  toolCallId: string;
  requestId?: string;
  taskId?: string;
  hostMessageId?: string;
}

export interface ToolTimelineHost {
  messageId: string;
  source: ToolTimelineSource;
  requestId?: string;
  taskId?: string;
}

export interface ToolTargetView {
  path?: string;
  cwd?: string;
  commandPreview?: string;
  url?: string;
  query?: string;
  summary: string;
  /** Model-stated intent, when supplied — detail row only, never the summary line. */
  agentIntent?: string;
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
// Viewport → Artifacts tab). Replaces dumping a full artifact blob (e.g. the
// accepted implementation plan markdown) into Task Work as progress prose.
export type ArtifactLinkType = "implementation_plan";

export type ToolTimelineItem =
  | { kind: "progress"; id: string; content: string }
  | { kind: "toolGroup"; id: string; title: string; tools: ToolCall[] }
  | { kind: "checkpoint"; id: string; checkpoint: ToolWorkspaceCheckpoint }
  | {
      kind: "artifactLink";
      id: string;
      artifactType: ArtifactLinkType;
      label: string;
      planId?: string;
    }
  | {
      kind: "diffCard";
      id: string;
      path: string;
      added: number;
      removed: number;
      lifecycle: DiffCardLifecycle;
    };

export interface ToolTimeline {
  schemaVersion: number;
  host: ToolTimelineHost;
  items: ToolTimelineItem[];
}

export function normalizeToolTimeline(timeline: unknown): ToolTimeline | undefined {
  if (!timeline || typeof timeline !== "object") return undefined;
  const candidate = timeline as ToolTimeline;
  if (!candidate.host || !Array.isArray(candidate.items)) return undefined;
  const items: ToolTimelineItem[] = [];
  for (const item of candidate.items as unknown[]) {
    if (!item || typeof item !== "object") continue;
    const entry = item as ToolTimelineItem;
    if (entry.kind === "progress" || entry.kind === "checkpoint") {
      items.push(entry);
      continue;
    }
    if (entry.kind === "artifactLink") {
      if (typeof entry.label === "string" && entry.label && entry.artifactType === "implementation_plan") {
        items.push(entry);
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

function toolVerb(toolName: string): string {
  if (toolName === "run_command") return "Ran";
  if (toolName === "read_file") return "Read";
  if (toolName === "search_files") return "Searched";
  if (toolName === "write_file") return "Wrote";
  if (toolName === "edit_file") return "Edited";
  if (toolName === "list_directory") return "Listed";
  return "Used";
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
  const remaining = Object.entries(counts)
    .filter(([name]) => !known.includes(name))
    .map(([name, count]) => `${toolVerb(name)} ${pluralize(count, "tool")}`);
  return [...parts, ...remaining].join(" / ");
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
type NormalizedToolLifecycleEvent = Exclude<NormalizedToolEvent, { kind: "checkpoint" }>;

function str(value: unknown): string | undefined {
  return typeof value === "string" && value.length > 0 ? value : undefined;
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
    taskId: str(event.taskId),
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
      const status = normalizeToolCallStatus(event.status) ?? (event.ok === true ? "success" : "failed");
      return withSeq({
        kind: "executed",
        toolCallId,
        toolName: str(event.toolName) ?? "tool",
        status,
        target: asTargetView(event.targetView),
        runtime: str(event.runtime),
        output: asOutputView(event.outputView),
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
  let content = prose.trim();
  if (!content) return timeline;
  if (content.length > TIMELINE_STRING_CAPS.progressChars) {
    content = `${content.slice(0, TIMELINE_STRING_CAPS.progressChars).trimEnd()} …`;
  }
  return {
    ...timeline,
    items: [...timeline.items, { kind: "progress", id: makeId("progress"), content }],
  };
}

/** Append a compact artifact-reference item (e.g. the accepted implementation
 *  plan) instead of persisting the full artifact blob as progress prose. */
export function appendArtifactLink(
  timeline: ToolTimeline,
  ref: { artifactType: ArtifactLinkType; label: string; planId?: string },
): ToolTimeline {
  return {
    ...timeline,
    items: [
      ...timeline.items,
      {
        kind: "artifactLink",
        id: makeId("artifact-link"),
        artifactType: ref.artifactType,
        label: ref.label,
        planId: ref.planId,
      },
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
  // Stale-event guard (TIMELINE-ORDER-001): a lower-seq event arriving after a
  // higher-seq one must not mutate the row. This protects a terminal state
  // (denied/cancelled/success/failed) from being overwritten by a late earlier
  // event — including a stale authoritative `toolExecuted`.
  if (event.seq !== undefined && row.lastEventSeq !== undefined && event.seq < row.lastEventSeq) {
    return row;
  }
  const candidate = statusForEvent(event);
  const status = nextStatus(row.status, candidate, event.kind === "executed");
  const lastEventSeq =
    event.seq !== undefined ? Math.max(row.lastEventSeq ?? 0, event.seq) : row.lastEventSeq;
  return capToolCallStrings({
    ...row,
    status,
    toolName: ("toolName" in event && event.toolName) || row.toolName,
    target: ("target" in event && event.target) || row.target,
    // PermissionDetail only ever comes from permissionRequested; the executed
    // event's bare permission string must not clobber the rich detail.
    permission: ("permission" in event && event.permission) || row.permission,
    origin: ("origin" in event && str((event as unknown as Record<string, unknown>).origin)) || row.origin,
    runtime: ("runtime" in event && event.runtime) || row.runtime,
    output: ("output" in event && event.output) || row.output,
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
    items.push({ kind: "toolGroup", id: makeId("group"), title: groupTitle([row]), tools: [row] });
  }
  return { ...timeline, items };
}

function mutateTool(
  timeline: ToolTimeline,
  toolCallId: string,
  updater: (row: ToolCall) => ToolCall,
): ToolTimeline {
  const items = timeline.items.map((item) => {
    if (item.kind !== "toolGroup") return item;
    if (!item.tools.some((tool) => tool.toolCallId === toolCallId)) return item;
    const tools = item.tools.map((tool) => (tool.toolCallId === toolCallId ? updater(tool) : tool));
    return { ...item, tools, title: groupTitle(tools) };
  });
  return { ...timeline, items };
}

/** Apply one normalized event to the timeline.
 *
 *  - New `toolCallId`: flush `pendingProse` into a progress item first
 *    (prose-flush ordering), then create exactly one keyed row.
 *  - Existing `toolCallId`: mutate that one row in place — never append, never
 *    flush prose (tool lifecycle, not narration).
 */
export function applyToolEvent(
  timeline: ToolTimeline,
  event: NormalizedToolEvent,
  pendingProse = "",
): ToolTimeline {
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
    hostMessageId: str(payload.hostMessageId) ?? str(payload.turnId),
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
      },
    ],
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
  /** Progress prose per item at ingestion. */
  progressChars: 20_000,
  /** Progress prose retained outside the full-retention window. */
  prunedProgressChars: 280,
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
    if (item.kind === "progress") {
      if (item.content.length <= TIMELINE_STRING_CAPS.prunedProgressChars) return item;
      changed = true;
      return { ...item, content: `${item.content.slice(0, TIMELINE_STRING_CAPS.prunedProgressChars).trimEnd()} …` };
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

export function progressItems(timeline: ToolTimeline): Array<{ id: string; content: string }> {
  return timeline.items.filter(
    (item): item is { kind: "progress"; id: string; content: string } => item.kind === "progress",
  );
}
