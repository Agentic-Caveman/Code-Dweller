import { create } from "zustand";
import { listenExecutionEvents, type ExecutionEvent } from "../ipc/executionStream";
import {
  planPending,
  planRespond,
  plansForSession,
  type PlanInterruptionSnapshot,
  type PlanRecordSnapshot,
  type PlanTask,
} from "../ipc/planGate";
import {
  absoluteArtifactPath,
  createdDeliverablesLinkedInAnswer,
  deliverableFromPath,
  isDisplayableDeliverable,
  isDocumentDeliverable,
  parseDeliverables,
  pathIdentity,
  type DeliverableArtifact,
} from "../lib/deliverableArtifacts";
import type { ToolTimeline } from "../lib/toolTimeline";
import type { ArtifactArrival } from "../lib/interactionModePolicy";
import { stripSpokenBlocks } from "../lib/spokenSentinel";

/// PLAN-GATE-001: state for the Artifacts tab and the Plan Tasks panel.
/// Reduces plan lifecycle execution events (planArtifactCreated, planAccepted,
/// planRejected, planTaskListCreated, planTaskUpdated,
/// implementationSummaryCreated) into the current plan + live task checklist.

export type PlanArtifactStatus =
  | "awaiting_acceptance"
  | "accepted"
  | "auto_accepted"
  | "verifying_resume"
  | "implementing"
  | "interrupted"
  | "complete"
  | "rejected"
  | "cancelled";

/** Map a durable record's status onto the display status without hiding the
 *  lifecycle state that controls whether the plan can be resumed. */
export function restoredStatus(status: string): PlanArtifactStatus {
  switch (status) {
    case "awaiting_acceptance":
      return "awaiting_acceptance";
    case "auto_accepted":
      return "auto_accepted";
    case "verifying_resume":
      return "verifying_resume";
    case "implementing":
      return "implementing";
    case "interrupted":
      return "interrupted";
    case "complete":
      return "complete";
    case "rejected":
      return "rejected";
    case "cancelled":
    case "timed_out":
      return "cancelled";
    default:
      return "accepted";
  }
}

export interface PlanArtifact {
  sessionId: string | null;
  planId: string;
  title: string;
  artifactPath: string;
  requestId: string | null;
  revision: number;
  eventSeq?: number;
  currentTaskId: string | null;
  updatedAt?: string;
  markdown: string;
  status: PlanArtifactStatus;
  rejectionNote: string | null;
  /** Restored from disk, unfinished, and not live in this process — the app
   *  died mid-plan. The original run's acceptance future is gone, so this plan
   *  can only be resumed as a new run, never continued in place. */
  interrupted?: boolean;
  interruption?: PlanInterruptionSnapshot | null;
}

export interface PlanProjection extends PlanArtifactSlice {}

export interface PlanArtifactSlice {
  current: PlanArtifact | null;
  tasks: PlanTask[];
  summary: string | null;
  /** File artifacts the run produced, parsed from the work summary (bug 7). */
  deliverables: DeliverableArtifact[];
  /** Bumped to ask the Artifacts surface to focus the current plan artifact. */
  artifactFocusNonce: number;
  /**
   * Files this session's agent created, from the tool events rather than from
   * anything it said. Edits are not here: a file that already existed is being
   * changed, not produced. Naming one of these in an answer is what opens the
   * panel; every other path is listed, and waits to be clicked.
   */
  createdPaths: string[];
  /** Artifact tab keys the user has closed in this session's Artifacts panel;
   *  reopenable. Keys: "plan", "summary", or "file:<path>". */
  closedArtifactKeys: string[];
  /** The artifact tab this session last selected, or null for the first open. */
  activeArtifactKey: string | null;
}

export interface CompletedArtifactMessage {
  role: string;
  status?: string;
  content: string;
  /** Small, durable, trusted write-evidence manifest for compacted timelines. */
  producedArtifactPaths?: readonly string[];
  toolTimeline?: ToolTimeline;
}

interface PlanArtifactStore {
  /** Every durable plan projection, keyed by session/plan/revision. Read one
   * with `planProjectionForSession`; there is no "current" projection. */
  projections: Record<string, PlanProjection>;
  activeProjectionBySession: Record<string, string>;
  subscribed: boolean;
  /** Record created-file evidence for one owning session. Production execution
   * events and regression tests both use this exact path. */
  recordWriteEvent: (sessionId: string | null, event: ExecutionEvent) => void;
  /** Reconcile trusted completed tool evidence before recognizing the final
   * answer. WebView reattachment may miss write events emitted pre-reload. */
  recordCompletedWriteEvidence: (sessionId: string | null, messages: readonly CompletedArtifactMessage[]) => void;
  /** Backend-verified shell output, never inferred from model prose alone. */
  recordVerifiedDocumentPaths: (sessionId: string | null, paths: readonly string[]) => void;
  ensureSubscribed: (sessionId: string | null) => void;
  /** Restore this session's most recent durable plan from disk. Called on
   *  session load — the only path that survives a restart. */
  hydrateSession: (sessionId: string) => Promise<void>;
  /** Rebuild the file tabs from durable message write evidence, without
   *  treating a session reload as a new artifact arrival. */
  restoreCompletedDeliverables: (
    sessionId: string,
    messages: readonly CompletedArtifactMessage[],
    arrival: ArtifactArrival,
  ) => void;
  /** Change the visible session without deleting any other session's plan. */
  /** Select one durable plan projection within the active session. */
  selectPlan: (sessionId: string | null, planId: string, revision?: number) => void;
  /** Drop all projections belonging to a deleted session. */
  forgetSession: (sessionId: string) => void;
  accept: (sessionId: string | null) => Promise<boolean>;
  reject: (sessionId: string | null, note: string) => Promise<boolean>;
  cancel: (sessionId: string | null) => Promise<boolean>;
  /** Request the Artifacts surface pull the current implementation plan into focus. */
  focusArtifact: (sessionId: string | null) => void;
  /** Select an artifact tab. */
  setActiveArtifact: (sessionId: string | null, key: string) => void;
  /** Close an artifact tab (keeps it reopenable). */
  closeArtifact: (sessionId: string | null, key: string) => void;
  /** Reopen a previously closed artifact tab and select it. */
  reopenArtifact: (sessionId: string | null, key: string) => void;
  /** Recognize deliverables named in a plain (non-agentic) answer and surface
   *  them in the Artifacts tab. Additive/deduped so it never clobbers an
   *  agentic run's summary-driven deliverables. `arrival` is the owning
   *  session's mode policy for when a created file brings the panel in. */
  recognizeAnswerDeliverables: (
    sessionId: string | null,
    markdown: string | null | undefined,
    arrival?: ArtifactArrival,
  ) => void;
  clear: () => void;
}

/** Tools whose success means a file now exists that did not before. */
const WRITE_TOOLS = new Set(["write_file", "write_file_chunked", "edit_file", "apply_patch"]);

/** What a completed write tool reports: the path, and whether it is new. */
function provenCreatedFile(
  toolName: unknown,
  ok: unknown,
  output: unknown,
  targetPath: unknown,
): string | null {
  if (!WRITE_TOOLS.has(String(toolName ?? "")) || ok === false) return null;
  if (!output || typeof output !== "object" || Array.isArray(output)) return null;
  const record = output as Record<string, unknown>;
  if (record.created !== true && record.existed !== false) return null;
  const reported = record.path;
  if (typeof reported !== "string" || reported.length === 0) return null;
  // The execution result may use a workspace-relative path, while its target
  // view records the resolved path used by the tool. They must match exactly
  // (allowing a path-segment suffix); never resolve against the *current*
  // project, which could have changed since this write.
  if (typeof targetPath === "string" && absoluteArtifactPath(targetPath)) {
    const resolved = pathIdentity(targetPath);
    const expected = pathIdentity(reported);
    if (resolved === expected || (!absoluteArtifactPath(reported) && resolved.endsWith(`/${expected}`))) {
      return targetPath;
    }
    // Older secret scanning vaulted ordinary relative paths in successful
    // write_file results. That destroyed their identity even while the tool's
    // independently resolved absolute target remained available. Recover only
    // this exact vault-handle shape from a successful created-file write, and
    // require the surviving extension to match the trusted target.
    const vaulted = reported.match(/^\{\{secret:ref-[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}\}\}(\.[A-Za-z0-9_-]+)?$/i);
    if (vaulted && (!vaulted[1] || targetPath.toLowerCase().endsWith(vaulted[1].toLowerCase()))) {
      return targetPath;
    }
  }
  return absoluteArtifactPath(reported) ? reported : null;
}

function writtenFile(event: ExecutionEvent): { path: string; created: boolean } | null {
  const type = String(event.type ?? "");
  if (type !== "toolExecuted" && type !== "tool_executed") return null;
  const target = event.targetView;
  const resolved = target && typeof target === "object" && !Array.isArray(target)
    ? (target as Record<string, unknown>).path : undefined;
  const path = provenCreatedFile(event.toolName, event.ok, event.output, resolved);
  return path ? { path, created: true } : null;
}

function str(event: ExecutionEvent, key: string): string | null {
  const value = event[key];
  return typeof value === "string" && value.length > 0 ? value : null;
}

function num(event: ExecutionEvent, key: string): number {
  const value = event[key];
  return typeof value === "number" && Number.isFinite(value) ? value : 0;
}

const PLAN_STATUSES: PlanArtifactStatus[] = [
  "awaiting_acceptance",
  "accepted",
  "auto_accepted",
  "verifying_resume",
  "implementing",
  "interrupted",
  "complete",
  "rejected",
  "cancelled",
];

const UNBOUND_SESSION = "__unbound__";

function projectionKey(sessionId: string | null | undefined, planId: string, revision: number): string {
  return `${sessionId || UNBOUND_SESSION}:${planId}:r${revision}`;
}

const EMPTY_PROJECTION: PlanProjection = {
  current: null,
  tasks: [],
  summary: null,
  deliverables: [],
  artifactFocusNonce: 0,
  createdPaths: [],
  closedArtifactKeys: [],
  activeArtifactKey: null,
};

/**
 * The plan projection owned by this session.
 *
 * Replaces the flat visible fields, which were the projection for whichever
 * session the cursor named. Two surfaces sharing one visible projection meant
 * the second one to open a plan replaced the first one's tasks panel.
 *
 * The empty result is a stable identity so a session with no plan does not
 * resubscribe every render.
 */
export function planProjectionForSession(
  state: { projections: Record<string, PlanProjection>; activeProjectionBySession: Record<string, string> },
  sessionId: string | null,
): PlanProjection {
  if (!sessionId) return EMPTY_PROJECTION;
  const key = state.activeProjectionBySession[sessionId];
  return (key ? state.projections[key] : undefined) ?? EMPTY_PROJECTION;
}

function emptyProjection(): PlanProjection {
  return {
    current: null,
    tasks: [],
    summary: null,
    deliverables: [],
    artifactFocusNonce: 0,
    createdPaths: [],
    closedArtifactKeys: [],
    activeArtifactKey: null,
  };
}

function sessionForEvent(event: ExecutionEvent): string | null {
  return str(event, "sessionId");
}

function recoveryFromEvent(event: ExecutionEvent): PlanArtifact["interruption"] {
  const checkpointId = str(event, "checkpointId");
  const checkpointState = str(event, "checkpointState");
  if (!checkpointId && !checkpointState && event.type !== "planInterrupted") return undefined;
  return {
    checkpointId: checkpointId ?? "",
    state: checkpointState === "checkpoint_failed" ? "checkpoint_failed" : "ready",
    createdAt: str(event, "interruptedAt") ?? new Date().toISOString(),
    runId: str(event, "runId") ?? "",
    failureClass: str(event, "failureClass") ?? "",
    failureMessage: str(event, "failureMessage") ?? "",
    planRevision: num(event, "revision"),
  };
}

function lifecycleStatus(event: ExecutionEvent): PlanArtifactStatus | null {
  const value = str(event, "lifecycleStatus");
  return value && PLAN_STATUSES.includes(value as PlanArtifactStatus)
    ? (value as PlanArtifactStatus)
    : null;
}

function eventIsForCurrentPlan(
  state: PlanArtifactSlice,
  event: ExecutionEvent,
  allowNewerRevision = false,
): boolean {
  const current = state.current;
  if (!current) return true;
  const planId = str(event, "planId");
  if (planId && planId !== current.planId) return false;
  const sessionId = str(event, "sessionId");
  if (sessionId && current.sessionId && sessionId !== current.sessionId) return false;
  const revision = num(event, "revision");
  if (
    revision > 0 &&
    revision !== current.revision &&
    !(allowNewerRevision && revision > current.revision)
  ) return false;
  const eventSeq = num(event, "eventSeq");
  // Event sequences are plan-local revisions. Do not compare a newly created
  // revision's sequence with the previous revision's sequence.
  const sameRevision = revision <= 0 || revision === current.revision;
  if (sameRevision && eventSeq > 0 && (current.eventSeq ?? 0) >= eventSeq) return false;
  return true;
}

function currentWithEventStatus(
  current: PlanArtifact,
  event: ExecutionEvent,
): PlanArtifact {
  let status = lifecycleStatus(event);
  // Lifecycle events are authoritative, but stale acceptance events must not
  // relabel work that has already entered implementation or completion.
  if (
    status &&
    (stateStatusIsTerminalOrActive(current.status)) &&
    (status === "accepted" || status === "auto_accepted")
  ) {
    status = current.status;
  }
  if (current.status === "complete" && status && status !== "complete") {
    status = current.status;
  }
  const eventSeq = num(event, "eventSeq");
  const currentTaskId = Object.prototype.hasOwnProperty.call(event, "currentTaskId")
    ? (typeof event.currentTaskId === "string" ? event.currentTaskId : null)
    : current.currentTaskId;
  const emittedAt = str(event, "emittedAt");
  return {
    ...current,
    ...(status ? { status } : {}),
    ...(eventSeq > 0 ? { eventSeq } : {}),
    currentTaskId,
    ...(emittedAt ? { updatedAt: emittedAt } : {}),
  };
}

function stateStatusIsTerminalOrActive(status: PlanArtifactStatus): boolean {
  return status === "verifying_resume" || status === "implementing" || status === "interrupted" || status === "complete";
}

function planTitle(markdown: string, fallback = "Implementation plan"): string {
  const heading = markdown
    .split(/\r?\n/)
    .map((line) => line.match(/^#\s+(.+?)\s*$/)?.[1]?.trim())
    .find((value): value is string => Boolean(value));
  return heading || fallback;
}

/** Pure reduction of one plan lifecycle event onto the current slice.
 *  Returns the partial update to apply, or null when the event is not ours. */
export function reducePlanEvent(
  state: PlanArtifactSlice,
  event: ExecutionEvent,
): Partial<PlanArtifactSlice> | null {
  const type = String(event.type ?? "");
  if (type === "planArtifactCreated") {
    if (!eventIsForCurrentPlan(state, event, true)) return null;
    const planId = str(event, "planId") ?? "";
    const revision = num(event, "revision") || 1;
    const samePlanRevision =
      state.current?.planId === planId && state.current.revision === revision;
    // The execution-event bridge normalizes legacy events and current backend
    // events carry the authoritative lifecycle envelope. Do not derive this
    // from `requiresAcceptance` here: that field describes the gate, not the
    // current execution state.
    const status = lifecycleStatus(event) ?? state.current?.status ?? "awaiting_acceptance";
    // A plan identity/revision is stable for the life of the plan. Duplicate
    // creation events (including older events that lack eventSeq) must merge
    // into the existing projection; only a genuinely newer revision replaces
    // the checklist and summary.
    if (samePlanRevision) {
      return {
        current: currentWithEventStatus(
          {
            ...state.current!,
            requestId: str(event, "requestId") ?? state.current!.requestId,
            title: str(event, "title") ?? planTitle(str(event, "markdown") ?? state.current!.markdown, state.current!.title),
            artifactPath: str(event, "artifactPath") ?? state.current!.artifactPath,
            markdown: stripSpokenBlocks(str(event, "markdown") ?? state.current!.markdown),
            sessionId: str(event, "sessionId") ?? state.current!.sessionId,
          },
          event,
        ),
      };
    }
    return {
      current: {
        sessionId: str(event, "sessionId"),
        planId,
        title: str(event, "title") ?? planTitle(str(event, "markdown") ?? ""),
        artifactPath: str(event, "artifactPath") ?? `plans/${planId}.md`,
        requestId: str(event, "requestId"),
        revision,
        ...(num(event, "eventSeq") > 0 ? { eventSeq: num(event, "eventSeq") } : {}),
        currentTaskId: typeof event.currentTaskId === "string" ? event.currentTaskId : null,
        ...(str(event, "emittedAt") ? { updatedAt: str(event, "emittedAt")! } : {}),
        // Strip any ⟦SPOKEN⟧ block the model prepended when read-aloud is on —
        // it belongs to the voice path, never the visible plan/summary markdown.
        markdown: stripSpokenBlocks(str(event, "markdown") ?? ""),
        status,
        rejectionNote: null,
        interrupted: false,
        interruption: null,
      },
      // A new plan (or revision) supersedes the previous run's artifacts.
      tasks: [],
      summary: null,
      deliverables: [],
    };
  }
  if (type === "planAccepted") {
    if (!state.current || !eventIsForCurrentPlan(state, event)) return null;
    if (stateStatusIsTerminalOrActive(state.current.status)) return null;
    return {
      current: {
        ...state.current,
        status: event.auto === true ? "auto_accepted" : "accepted",
        ...(num(event, "eventSeq") > 0 ? { eventSeq: num(event, "eventSeq") } : {}),
      },
    };
  }
  if (type === "planRejected") {
    if (!state.current || !eventIsForCurrentPlan(state, event)) return null;
    return {
      current: {
        ...state.current,
        status: "rejected",
        rejectionNote: str(event, "note"),
        ...(num(event, "eventSeq") > 0 ? { eventSeq: num(event, "eventSeq") } : {}),
      },
    };
  }
  if (type === "planTaskListCreated") {
    const tasks = Array.isArray(event.tasks) ? (event.tasks as PlanTask[]) : [];
    // Resume can publish the durable checklist before the artifact metadata
    // arrives. Keep that authoritative checklist instead of dropping it and
    // letting the later artifact-created event initialize an empty panel.
    if (!state.current) {
      const planId = str(event, "planId");
      if (!planId) return null;
      const revision = num(event, "revision") || 1;
      return {
        current: {
          sessionId: str(event, "sessionId"),
          planId,
          title: str(event, "title") ?? "Implementation plan",
          artifactPath: str(event, "artifactPath") ?? `plans/${planId}.md`,
          requestId: str(event, "requestId"),
          revision,
          ...(num(event, "eventSeq") > 0 ? { eventSeq: num(event, "eventSeq") } : {}),
          markdown: "",
          status: lifecycleStatus(event) ?? "implementing",
          rejectionNote: null,
          currentTaskId: typeof event.currentTaskId === "string" ? event.currentTaskId : null,
          ...(str(event, "emittedAt") ? { updatedAt: str(event, "emittedAt")! } : {}),
          interrupted: false,
          interruption: null,
        },
        tasks,
      };
    }
    if (!eventIsForCurrentPlan(state, event)) return null;
    return {
      current: currentWithEventStatus(state.current, event),
      tasks,
    };
  }
  if (type === "planTaskUpdated") {
    if (!state.current || !eventIsForCurrentPlan(state, event)) return null;
    const taskId = str(event, "taskId");
    const status = str(event, "status");
    if (!taskId || !status || !["in_progress", "done", "blocked", "error"].includes(status)) return null;
    const normalizedStatus = status as PlanTask["status"];
    const fullTasks = Array.isArray(event.tasks) ? (event.tasks as PlanTask[]) : null;
    return {
      current: currentWithEventStatus(state.current, event),
      tasks: fullTasks ?? state.tasks.map((task) =>
        task.id === taskId ? { ...task, status: normalizedStatus } : task,
      ),
    };
  }
  if (type === "planInterrupted") {
    if (!state.current || !eventIsForCurrentPlan(state, event)) return null;
    const recovery = recoveryFromEvent(event);
    return {
      current: {
        ...currentWithEventStatus(state.current, event),
        status: "interrupted",
        interrupted:
          lifecycleStatus(event) === "interrupted" &&
          event.resumable === true &&
          str(event, "checkpointState") === "ready",
        interruption: recovery ?? state.current.interruption,
      },
    };
  }
  if (type === "planCancelled") {
    if (!state.current || !eventIsForCurrentPlan(state, event)) return null;
    return {
      current: {
        ...currentWithEventStatus(state.current, event),
        status: "cancelled",
        interrupted: false,
        interruption: null,
      },
    };
  }
  if (type === "planResumed") {
    if (!state.current || !eventIsForCurrentPlan(state, event)) return null;
    const tasks = Array.isArray(event.tasks) ? (event.tasks as PlanTask[]) : state.tasks;
    return {
      current: {
        ...currentWithEventStatus(state.current, event),
        status: lifecycleStatus(event) ?? "implementing",
        interrupted: false,
        interruption: null,
      },
      tasks,
    };
  }
  if (type === "planResumeValidated") {
    if (!state.current || !eventIsForCurrentPlan(state, event)) return null;
    return {
      current: {
        ...currentWithEventStatus(state.current, event),
        status: "implementing",
        interrupted: false,
        interruption: null,
      },
    };
  }
  if (type === "planCompleted") {
    if (!state.current || !eventIsForCurrentPlan(state, event)) return null;
    const tasks = Array.isArray(event.tasks) ? (event.tasks as PlanTask[]) : state.tasks;
    return {
      current: {
        ...currentWithEventStatus(state.current, event),
        status: "complete",
        interrupted: false,
        interruption: null,
      },
      tasks,
    };
  }
  if (type === "implementationSummaryCreated") {
    if (!eventIsForCurrentPlan(state, event)) return null;
    // Strip the ⟦SPOKEN⟧ block before display; parse deliverables from the
    // cleaned text so a path inside the spoken prose can't sneak in either.
    const markdown = stripSpokenBlocks(str(event, "markdown") ?? "") || null;
    return { summary: markdown, deliverables: parseDeliverables(markdown) };
  }
  return null;
}

function projectionFromRecord(record: PlanRecordSnapshot): PlanProjection {
  return {
    current: {
      sessionId: record.sessionId,
      planId: record.planId,
      title: record.title || "Implementation plan",
      artifactPath: record.artifactPath || `plans/${record.planId}.md`,
      requestId: record.requestId,
      revision: record.revision,
      eventSeq: record.lastEventSeq,
      currentTaskId: record.currentTaskId,
      updatedAt: record.updatedAt,
      markdown: stripSpokenBlocks(record.markdown),
      status: restoredStatus(record.status),
      rejectionNote: null,
      interrupted: record.interrupted,
      interruption: record.interruption,
    },
    tasks: record.tasks,
    summary: null,
    deliverables: [],
    artifactFocusNonce: 0,
    createdPaths: [],
    closedArtifactKeys: [],
    activeArtifactKey: null,
  };
}

/** Bumped on every hydration so a stale in-flight read can identify itself. */
/**
 * Bumped per session so a stale in-flight read can identify itself.
 *
 * One module-level counter meant hydrating B invalidated an in-flight
 * hydration of A, even though the projections it writes are keyed by session.
 */
const hydrationTokens = new Map<string, number>();

/**
 * What a write event does: it remembers, and nothing else.
 *
 * A write is evidence, not an announcement. The agent creates scratch files,
 * fixtures and half the implementation on its way to the thing it was asked
 * for, and a panel that slid in for each one would be dismissed on reflex
 * within a day — taking the one that mattered with it.
 *
 * So this only records which files the tools say the agent *created*, and the
 * panel arrives later, in `recognizeAnswerDeliverables`, for a created file the
 * agent then hands over by name. An edit is not recorded at all: changing a
 * file that already existed is work, not a deliverable.
 */
export interface ArtifactWriteState {
  createdPaths: string[];
}

export function applyWriteEvent(
  state: ArtifactWriteState,
  event: ExecutionEvent,
): Partial<ArtifactWriteState> | null {
  const written = writtenFile(event);
  if (!written?.created) return null;
  const identity = pathIdentity(written.path);
  if (state.createdPaths.some((path) => pathIdentity(path) === identity)) return null;
  return { createdPaths: [...state.createdPaths, written.path].slice(-64) };
}

/** A stored assistant timeline is durable execution evidence, not model prose.
 * Earlier sessions have no manifest; their successful tool rows may still
 * retain the `existed:false` output. Newer sessions also store the bounded
 * created-file list on completed assistant messages so pruning cannot lose it. */
export function createdPathsFromCompletedMessages(messages: readonly CompletedArtifactMessage[]): string[] {
  const paths = new Map<string, string>();
  const include = (path: string | null) => {
    if (path && absoluteArtifactPath(path)) paths.set(pathIdentity(path), path);
  };
  for (const message of messages) {
    if (message.role !== "assistant") continue;
    for (const item of message.toolTimeline?.items ?? []) {
      if (item.kind !== "toolGroup") continue;
      for (const tool of item.tools) {
        if (tool.status !== "success") continue;
        let output: unknown;
        if (tool.output?.text?.startsWith("{")) {
          try { output = JSON.parse(tool.output.text); } catch { /* compacted legacy row */ }
        }
        include(provenCreatedFile(tool.toolName, true, output, tool.target.path));
        // After timeline detail pruning, the small file-edit semantic record
        // remains and still proves that this tool actually created a file.
        if (tool.semantics?.kind === "fileEdit" && tool.semantics.op === "created") {
          include(provenCreatedFile(tool.toolName, true,
            { path: tool.semantics.path, created: true }, tool.target.path));
        }
      }
    }
    if (message.status === "ready") {
      for (const path of message.producedArtifactPaths ?? []) include(path);
    }
  }
  return [...paths.values()].slice(-64);
}

/** Merge a change into one session's projection, creating it if absent. */
function updateSessionProjection(
  state: PlanArtifactStore,
  sessionId: string | null,
  update: Partial<PlanProjection>,
): Partial<PlanArtifactStore> | null {
  if (!sessionId) return null;
  const existingKey = state.activeProjectionBySession[sessionId];
  const key = existingKey ?? projectionKey(sessionId, "__session_artifacts__", 0);
  const base = state.projections[key] ?? emptyProjection();
  return {
    projections: { ...state.projections, [key]: { ...base, ...update } },
    ...(existingKey
      ? {}
      : { activeProjectionBySession: { ...state.activeProjectionBySession, [sessionId]: key } }),
  };
}

export const usePlanArtifactStore = create<PlanArtifactStore>((set, get) => ({
  projections: {},
  activeProjectionBySession: {},
  subscribed: false,
  recordWriteEvent: (sessionId, event) => {
    const state = get();
    const fromWrite = applyWriteEvent(planProjectionForSession(state, sessionId), event);
    if (!fromWrite) return;
    const update = updateSessionProjection(state, sessionId, fromWrite);
    if (update) set(update);
  },
  recordCompletedWriteEvidence: (sessionId, messages) => {
    if (!sessionId) return;
    const observed = createdPathsFromCompletedMessages(messages);
    if (!observed.length) return;
    const state = get();
    const projection = planProjectionForSession(state, sessionId);
    const created = new Map(projection.createdPaths.map((path) => [pathIdentity(path), path]));
    for (const path of observed) created.set(pathIdentity(path), path);
    if (created.size === projection.createdPaths.length) return;
    const update = updateSessionProjection(state, sessionId, { createdPaths: [...created.values()].slice(-64) });
    if (update) set(update);
  },
  recordVerifiedDocumentPaths: (sessionId, paths) => {
    if (!sessionId || !paths.length) return;
    const state = get();
    const projection = planProjectionForSession(state, sessionId);
    const created = new Map(projection.createdPaths.map((path) => [pathIdentity(path), path]));
    for (const path of paths) {
      if (absoluteArtifactPath(path)) created.set(pathIdentity(path), path);
    }
    if (created.size === projection.createdPaths.length) return;
    const update = updateSessionProjection(state, sessionId, {
      createdPaths: [...created.values()].slice(-64),
    });
    if (update) set(update);
  },
  ensureSubscribed: (sessionId) => {
    if (get().subscribed) return;
    set({ subscribed: true });
    void listenExecutionEvents((event) => {
      // A new plan supersedes the previous run's tabs — clear closed/active so
      // the fresh artifacts all open. (reducePlanEvent already resets the data.)
      const sessionId = sessionForEvent(event);
      get().recordWriteEvent(sessionId, event);
      // Plan events must identify their owning session; an omitted owner is
      // legacy/malformed and must never paint the currently visible chat.
      if (!sessionId) return;
      const state = get();
      const planId = str(event, "planId");
      const revision = num(event, "revision");
      const currentKey = sessionId && state.activeProjectionBySession[sessionId];
      const key = planId
        ? projectionKey(sessionId, planId, revision || 1)
        : currentKey;
      const base = key ? state.projections[key] ?? emptyProjection() : emptyProjection();
      const update = reducePlanEvent(base, event);
      if (update && key) {
        const projection: PlanProjection = { ...base, ...update };
        set({
          projections: { ...state.projections, [key]: projection },
          activeProjectionBySession: sessionId
            ? { ...state.activeProjectionBySession, [sessionId]: key }
            : state.activeProjectionBySession,
        });
      }
    }).catch(() => {
      set({ subscribed: false });
    });
    // Recover a plan whose planArtifactCreated event fired before this
    // subscription existed (Artifacts closed during planning, app reload). The
    // backend keeps the gate parked for up to 30 minutes; without this the run
    // waits on an acceptance UI that never renders. Live events win: if a
    // current plan is already present by the time this resolves, keep it.
    // Recovery targets the session that asked for this subscription.
    const recoverySessionId = sessionId ?? null;
    if (!recoverySessionId) return;
    void planPending(recoverySessionId)
      .then((pending) => {
        if (!pending || !pending.markdown) return;
        const state = get();
        if (recoverySessionId !== pending.sessionId) return;
        const key = projectionKey(pending.sessionId, pending.planId, pending.revision);
        const projection: PlanProjection = {
          ...emptyProjection(),
          current: {
            sessionId: pending.sessionId,
            planId: pending.planId,
            title: planTitle(pending.markdown),
            artifactPath: `plans/${pending.planId}.md`,
            requestId: pending.requestId,
            revision: pending.revision,
            currentTaskId: null,
            updatedAt: pending.createdAt,
            markdown: pending.markdown,
            status: "awaiting_acceptance",
            rejectionNote: null,
            interrupted: false,
            interruption: null,
          },
        };
        set({
          projections: { ...state.projections, [key]: projection },
          activeProjectionBySession: {
            ...state.activeProjectionBySession,
            ...(pending.sessionId ? { [pending.sessionId]: key } : {}),
          },
        });
      })
      .catch(() => undefined);
  },
  hydrateSession: async (sessionId: string) => {
    if (!sessionId) return;
    // Own the staleness check rather than reading the chat store: importing it
    // here would close an import cycle (it already imports this store).
    const token = (hydrationTokens.get(sessionId) ?? 0) + 1;
    hydrationTokens.set(sessionId, token);
    const records = await plansForSession(sessionId).catch((error) => {
      console.error("[planArtifact] session plan hydration failed:", error);
      return [];
    });
    // A slow read for session A must never paint session B's panel.
    if (token !== hydrationTokens.get(sessionId)) return;
    const state = get();
    const projections = { ...state.projections };
    const activeProjectionBySession = { ...state.activeProjectionBySession };
    for (const record of records) {
      if (!record.markdown || !record.sessionId) continue;
      const key = projectionKey(record.sessionId, record.planId, record.revision);
      if (!projections[key]?.current) projections[key] = projectionFromRecord(record);
    }
    const newest = records.find((record) => record.markdown && record.sessionId);
    if (newest?.sessionId) {
      activeProjectionBySession[newest.sessionId] = projectionKey(
        newest.sessionId,
        newest.planId,
        newest.revision,
      );
    }
    // A live plan already in the store came from real events — it always wins
    // over a disk read, which is by definition the older picture.
    set({ projections, activeProjectionBySession });
  },
  restoreCompletedDeliverables: (sessionId, messages, arrival) => {
    if (!sessionId) return;
    const state = get();
    const projection = planProjectionForSession(state, sessionId);
    const paths = createdPathsFromCompletedMessages(messages);
    // Reopened sessions may have backend-verified shell output receipts
    // collected just before this call. Those files have no write_file rows in
    // their original timeline, but their paths are already trusted here.
    if (paths.length === 0 && projection.createdPaths.length === 0) return;
    const created = new Map(projection.createdPaths.filter(absoluteArtifactPath).map((p) => [pathIdentity(p), p]));
    for (const path of paths) created.set(pathIdentity(path), path);
    const createdPaths = [...created.values()].slice(-64);
    const deliverables = new Map(projection.deliverables.map((a) => [pathIdentity(a.path), a]));
    for (const message of messages) {
      if (message.role !== "assistant" || message.status !== "ready") continue;
      const named = [
        ...parseDeliverables(message.content).filter((a) => created.has(pathIdentity(a.path))),
        ...createdDeliverablesLinkedInAnswer(message.content, createdPaths),
      ];
      for (const artifact of named) {
        if (arrival === "presented_created_documents" && !isDocumentDeliverable(artifact)) continue;
        deliverables.set(pathIdentity(artifact.path), artifact);
      }
    }
    if (arrival === "created_documents") {
      for (const path of createdPaths) {
        const artifact = deliverableFromPath(path);
        if (artifact && isDocumentDeliverable(artifact)) deliverables.set(pathIdentity(path), artifact);
      }
    }
    const restored = [...deliverables.values()].slice(-6);
    const update = updateSessionProjection(state, sessionId, {
      createdPaths,
      deliverables: restored,
      // A reload must never auto-open a previously dismissed workspace pane.
      artifactFocusNonce: projection.artifactFocusNonce,
      activeArtifactKey: projection.activeArtifactKey ?? (restored.length ? `file:${restored[restored.length - 1].path}` : null),
    });
    if (update) set(update);
  },
  selectPlan: (sessionId, planId, revision) => {
    const state = get();
    if (!sessionId) return;
    const match = Object.entries(state.projections).find(([, projection]) =>
      projection.current?.sessionId === sessionId &&
      projection.current.planId === planId &&
      (revision === undefined || projection.current.revision === revision),
    );
    if (!match) return;
    const [key] = match;
    set({
      activeProjectionBySession: { ...state.activeProjectionBySession, [sessionId]: key },
      ...(updateSessionProjection(
        { ...state, activeProjectionBySession: { ...state.activeProjectionBySession, [sessionId]: key } },
        sessionId,
        { closedArtifactKeys: [], activeArtifactKey: null },
      ) ?? {}),
    });
  },
  forgetSession: (sessionId) => {
    const state = get();
    const projections = Object.fromEntries(
      Object.entries(state.projections).filter(([key]) => !key.startsWith(`${sessionId}:`)),
    );
    const activeProjectionBySession = { ...state.activeProjectionBySession };
    delete activeProjectionBySession[sessionId];
    hydrationTokens.delete(sessionId);
    set({ projections, activeProjectionBySession });
  },
  accept: async (sessionId) => {
    const current = planProjectionForSession(get(), sessionId).current;
    if (!current || current.status !== "awaiting_acceptance") return false;
    // An interrupted plan has no parked gate to resolve — the future died with
    // the process that owned it. Resuming is a new run (resumePlan), not an
    // accept, and offering accept here would just fail silently.
    if (current.interrupted) return false;
    if (!current.sessionId) return false;
    const accepted = await planRespond({ planId: current.planId, sessionId: current.sessionId, expectedRevision: current.revision, decision: "accept" });
    // Status flips via the planAccepted event; nothing optimistic needed.
    return accepted;
  },
  reject: async (sessionId, note) => {
    const current = planProjectionForSession(get(), sessionId).current;
    if (!current || current.status !== "awaiting_acceptance") return false;
    if (!current.sessionId) return false;
    return planRespond({ planId: current.planId, sessionId: current.sessionId, expectedRevision: current.revision, decision: "reject", note });
  },
  cancel: async (sessionId) => {
    const current = planProjectionForSession(get(), sessionId).current;
    if (!current || current.status !== "awaiting_acceptance") return false;
    if (!current.sessionId) return false;
    return planRespond({ planId: current.planId, sessionId: current.sessionId, expectedRevision: current.revision, decision: "cancel" });
  },
  focusArtifact: (sessionId) => set((state) => updateSessionProjection(state, sessionId, {
    artifactFocusNonce: planProjectionForSession(state, sessionId).artifactFocusNonce + 1,
  }) ?? {}),
  setActiveArtifact: (sessionId, key) =>
    set((state) => updateSessionProjection(state, sessionId, { activeArtifactKey: key }) ?? {}),
  closeArtifact: (sessionId, key) =>
    set((state) => {
      const projection = planProjectionForSession(state, sessionId);
      return updateSessionProjection(state, sessionId, {
        closedArtifactKeys: projection.closedArtifactKeys.includes(key)
          ? projection.closedArtifactKeys
          : [...projection.closedArtifactKeys, key],
        // Drop the selection if the closed tab was active; the panel falls back
        // to the first still-open tab.
        activeArtifactKey: projection.activeArtifactKey === key ? null : projection.activeArtifactKey,
      }) ?? {};
    }),
  reopenArtifact: (sessionId, key) =>
    set((state) => {
      const projection = planProjectionForSession(state, sessionId);
      return updateSessionProjection(state, sessionId, {
        closedArtifactKeys: projection.closedArtifactKeys.filter((closed) => closed !== key),
        activeArtifactKey: key,
      }) ?? {};
    }),
  recognizeAnswerDeliverables: (sessionId, markdown, arrival = "presented_created") => {
    // The interface took a session while the implementation still took only
    // markdown, so production passed the session id in as the text: every
    // answer parsed zero deliverables and no panel ever arrived.
    const state = get();
    const projection = planProjectionForSession(state, sessionId);
    const parsed = [
      ...parseDeliverables(markdown),
      ...createdDeliverablesLinkedInAnswer(markdown, projection.createdPaths),
    ].filter((artifact, index, all) => all.findIndex((candidate) => pathIdentity(candidate.path) === pathIdentity(artifact.path)) === index);
    const seen = new Set(projection.deliverables.map((artifact) => pathIdentity(artifact.path)));
    const added = parsed.filter((artifact) => !seen.has(pathIdentity(artifact.path)));
    const closed = (artifact: DeliverableArtifact) => projection.closedArtifactKeys.includes(`file:${artifact.path}`);
    const addedIdentities = new Set(added.map((artifact) => pathIdentity(artifact.path)));
    // Caveman only: a document the tools say the agent created is a result
    // even when the answer forgets to repeat its name. The write evidence is
    // authoritative; prose paths never are. Every such document is listed at
    // once, so one that did not take focus cannot surface in a later turn.
    const unnamed = arrival === "created_documents"
      ? projection.createdPaths
        .map(deliverableFromPath)
        .filter((artifact): artifact is DeliverableArtifact =>
          artifact !== null &&
          isDocumentDeliverable(artifact) &&
          !seen.has(pathIdentity(artifact.path)) &&
          !addedIdentities.has(pathIdentity(artifact.path)) &&
          !closed(artifact))
      : [];
    if (added.length === 0 && unnamed.length === 0) return;
    // Displayable-first order, capped, matching parseDeliverables' own contract.
    const merged = [...projection.deliverables, ...added, ...unnamed]
      .sort((a, b) => Number(isDisplayableDeliverable(b)) - Number(isDisplayableDeliverable(a)))
      .slice(0, 6);
    const withDeliverables = updateSessionProjection(state, sessionId, { deliverables: merged });
    if (!withDeliverables) return;
    set(withDeliverables);

    // Arrival is the intersection of the two things, and neither alone.
    //
    // Prose says the agent means to hand this file over; the write events say
    // it really made the file. A path it only mentions may be one it read, and
    // a file it created without telling you is part of the work. Both together
    // is a deliverable being presented — that, and only that, opens the panel.
    //
    // Everything in the list is clickable regardless, so missing one here costs
    // a click, not the file. That is the right way to be wrong.
    const created = new Set(projection.createdPaths.map(pathIdentity));
    // Multiple files can be handed over in one answer. The last newly
    // created document is typically the requested combined/final deliverable
    // rather than one of the intermediate source notes listed before it.
    const named = [...added].reverse().find(
      (artifact) =>
        isDisplayableDeliverable(artifact) &&
        created.has(pathIdentity(artifact.path)) &&
        // During code work a new source file is implementation, not a
        // deliverable, even when the answer names it.
        (arrival !== "presented_created_documents" || isDocumentDeliverable(artifact)) &&
        // Only if it survived the cap, and only if the user hasn't already
        // closed this tab — reopening what someone dismissed is not an arrival.
        merged.includes(artifact) &&
        !closed(artifact),
    );
    // The newest created document, when nothing was handed over by name.
    const arrived = named ?? [...unnamed].reverse().find(
      (artifact) => isDisplayableDeliverable(artifact) && merged.includes(artifact),
    );
    if (!arrived) return;
    // `added` is first-appearance only, so a file named again in a later answer
    // never reaches here: one arrival per artifact, however often it comes up.
    set((current) => updateSessionProjection(current, sessionId, {
      activeArtifactKey: `file:${arrived.path}`,
      artifactFocusNonce: planProjectionForSession(current, sessionId).artifactFocusNonce + 1,
    }) ?? {});
  },
  /** Drop every session's plan state. Used by delete-all and tests. */
  clear: () => set({ projections: {}, activeProjectionBySession: {} }),
}));
