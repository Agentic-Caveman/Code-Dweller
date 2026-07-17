// ---------------------------------------------------------------------------
// taskBoardModel — pure presentation/control model for Task Board cards
// (TASKBOARD-POLISH-001). Maps every task state to a state-shaped icon, a
// label, a tone, and a full-card class so no state relies on color alone, and
// decides which typed controls a card exposes. No fake controls: every control
// listed here maps to an existing typed task-board API
// (taskBoardSetStatus / taskBoardVerifyTask / taskBoardRejectTask /
// taskBoardFailureDecision / taskBoardRemoveTask). Pause is intentionally
// absent — the backend has no pause command.
// ---------------------------------------------------------------------------

import {
  AlertTriangle,
  Ban,
  CircleCheck,
  CircleX,
  Clock,
  FileQuestion,
  KeyRound,
  Play,
  SearchCheck,
  UserCheck,
  type LucideIcon,
} from "lucide-react";
import type { AttemptLedgerEntry, TaskBoardTask, TaskStatus } from "../ipc/taskBoard";

export type TaskTone = "accent" | "blue" | "gold" | "green" | "red" | "amber" | "muted";

export interface TaskStatusMeta {
  label: string;
  tone: TaskTone;
  icon: LucideIcon;
  /** Full-card border/background classes — the whole card communicates state. */
  cardClass: string;
  /** Accent class for the state icon/label. */
  accentClass: string;
}

// Severe red is reserved for failed/blocking states; completed stays calm.
export const taskStatusMeta: Record<TaskStatus, TaskStatusMeta> = {
  queued: {
    label: "QUEUED",
    tone: "blue",
    icon: Clock,
    cardClass: "border-[var(--glass-border)] bg-[rgba(22,22,25,0.42)]",
    accentClass: "text-[var(--text-secondary)]",
  },
  active: {
    label: "ACTIVE",
    tone: "green",
    icon: Play,
    cardClass: "border-[rgba(79,157,217,0.38)] bg-[rgba(79,157,217,0.12)]",
    accentClass: "text-[var(--accent-blue)]",
  },
  interrupted: {
    label: "INTERRUPTED",
    tone: "red",
    icon: AlertTriangle,
    cardClass: "border-[rgba(217,144,58,0.34)] bg-[rgba(217,144,58,0.08)]",
    accentClass: "text-[var(--status-amber)]",
  },
  needs_planning_review: {
    label: "PLANNING REVIEW",
    tone: "gold",
    icon: FileQuestion,
    cardClass: "border-[rgba(201,168,76,0.32)] bg-[rgba(201,168,76,0.08)]",
    accentClass: "text-[var(--accent-gold)]",
  },
  pending_agent_review: {
    label: "AGENT REVIEW",
    tone: "gold",
    icon: SearchCheck,
    cardClass: "border-[rgba(201,168,76,0.3)] bg-[rgba(201,168,76,0.07)]",
    accentClass: "text-[var(--accent-gold)]",
  },
  // Spec I1/I2: `failed_pending_review` belongs to the automated failure lane
  // (it is triaging; no user action is possible yet), so it reads as activity,
  // not alarm. When the lane exhausts its options the task moves to
  // `awaiting_user_review` — the only failure state that asks the user anything.
  failed_pending_review: {
    label: "FAILURE TRIAGE",
    tone: "red",
    icon: AlertTriangle,
    cardClass: "border-[rgba(217,85,85,0.24)] bg-[rgba(217,85,85,0.05)]",
    accentClass: "text-[var(--status-red)]",
  },
  awaiting_user_review: {
    label: "INCOMPLETE · PENDING USER REVIEW",
    tone: "red",
    icon: AlertTriangle,
    cardClass: "border-[rgba(217,85,85,0.34)] bg-[rgba(217,85,85,0.08)]",
    accentClass: "text-[var(--status-red)]",
  },
  pending_user_review: {
    label: "COMPLETED · PENDING USER REVIEW",
    tone: "amber",
    icon: UserCheck,
    cardClass: "border-[rgba(217,144,58,0.34)] bg-[rgba(217,144,58,0.08)]",
    accentClass: "text-[var(--status-amber)]",
  },
  // WS5 — waiting for an external-read grant. Deliberately NOT red: this is a
  // waiting state, not a failure and not under review. Amber/gold "awaiting
  // approval", distinct from FAILURE REVIEW (red) and AGENT/USER REVIEW.
  blocked_pending_external_read_grant: {
    label: "AWAITING GRANT",
    tone: "amber",
    icon: KeyRound,
    cardClass: "border-[rgba(217,144,58,0.34)] bg-[rgba(217,144,58,0.08)]",
    accentClass: "text-[var(--status-amber)]",
  },
  completed: {
    label: "COMPLETED",
    tone: "green",
    icon: CircleCheck,
    cardClass: "border-[rgba(61,186,110,0.26)] bg-[rgba(61,186,110,0.05)]",
    accentClass: "text-[var(--status-green)]",
  },
  failed: {
    label: "FAILED",
    tone: "red",
    icon: CircleX,
    cardClass: "border-[rgba(217,85,85,0.38)] bg-[rgba(217,85,85,0.1)]",
    accentClass: "text-[var(--status-red)]",
  },
  cancelled: {
    label: "CANCELLED",
    tone: "muted",
    icon: Ban,
    cardClass: "border-[var(--glass-border)] bg-[rgba(16,16,18,0.3)] opacity-75",
    accentClass: "text-[var(--text-muted)]",
  },
};

export function taskDisplayTitle(
  task: Pick<TaskBoardTask, "description" | "agentic">,
): string {
  const authored = task.agentic?.title?.replace(/\s+/g, " ").trim();
  if (authored) return authored;
  const compact = task.description.replace(/\s+/g, " ").trim();
  const sentence = compact.split(/[.!?]/, 1)[0]?.trim() || compact;
  if (!sentence) return "Untitled task";
  if (sentence.length <= 72) return sentence;
  const clipped = sentence.slice(0, 72);
  const boundary = clipped.lastIndexOf(" ");
  return (boundary > 0 ? clipped.slice(0, boundary) : clipped).trim();
}

export function isTerminalTaskStatus(status: TaskStatus): boolean {
  return status === "completed" || status === "failed" || status === "cancelled";
}

/** A queued task whose blocker has persisted past the backend stall threshold.
 *  Projected into the board's STALLED section so it can't camouflage as
 *  patiently queued. Derived from persisted fields — no extra status. */
export function isStalledTask(task: { status: TaskStatus; agentic?: { stalled?: boolean | null } | null }): boolean {
  return task.status === "queued" && task.agentic?.stalled === true;
}

/** The subset of an `AgenticPlanResponse` a repair needs to decide card removal. */
export interface PlanningRepairOutcome {
  outcome: "created" | "review_required" | "needs_planning_review" | "blocked" | "parse_failed" | "inference_failed";
  parentTaskId: string | null;
}

/**
 * True if a fresh non-executable planning-review parent (id `parentTaskId`)
 * exists on the board and is distinct from the stale card being repaired. Match
 * is by id, never by description — two independent review cards with identical
 * request text must not cross-match.
 */
export function planningReviewReplacementExists(
  tasks: TaskBoardTask[],
  staleTaskId: string,
  parentTaskId: string | null,
): boolean {
  if (!parentTaskId || parentTaskId === staleTaskId) return false;
  return tasks.some(
    (candidate) => candidate.taskId === parentTaskId && candidate.status === "needs_planning_review",
  );
}

/**
 * A repair replaced the stale card if it either created a runnable plan, or
 * wrote a fresh planning-review parent (parse failure or validation failure)
 * whose id differs from the card we're repairing.
 */
export function repairReplacedStaleCard(
  tasks: TaskBoardTask[],
  staleTaskId: string,
  response: PlanningRepairOutcome,
): boolean {
  if (response.outcome === "created") return true;
  if (response.outcome === "parse_failed" || response.outcome === "needs_planning_review") {
    return planningReviewReplacementExists(tasks, staleTaskId, response.parentTaskId);
  }
  return false;
}

export function taskStatusOrder(status: TaskStatus): number {
  return [
    "active",
    "interrupted",
    "queued",
    "needs_planning_review",
    "pending_agent_review",
    "failed_pending_review",
    "awaiting_user_review",
    "pending_user_review",
    "blocked_pending_external_read_grant",
    "completed",
    "failed",
    "cancelled",
  ].indexOf(status);
}

/** Which controls a card exposes, all backed by typed task-board commands. */
export interface TaskCardControls {
  /** taskBoardStartTask — queued manual-activation work only. */
  start: boolean;
  /** taskBoardSetStatus(taskId, "cancelled") — live/queued work only. */
  cancel: boolean;
  /** Retry an attempt that was interrupted by application exit. */
  retryInterrupted: boolean;
  /** Submit a result recovered outside the app for normal review. */
  submitInterruptedResult: boolean;
  /** taskBoardVerifyTask — pending user review only. */
  verify: boolean;
  /** taskBoardRejectTask(reason) — pending user review only. */
  rejectWithNotes: boolean;
  /** taskBoardFailureDecision(...retry) — failed pending review only. */
  retryFailure: boolean;
  /** taskBoardFailureDecision(...accept_partial) — failed pending review only. */
  acceptPartialFailure: boolean;
  /** taskBoardFailureDecision(...abandon) — failed pending review only. */
  abandonFailure: boolean;
  /** taskBoardFailureDecision(...insert_prerequisite) — failed pending review only. */
  insertPrerequisite: boolean;
  /** agenticPlanIntake — planning-review repair context only. */
  repairPlan: boolean;
  /** taskBoardRemoveTask — safe archive for terminal/stalled review states. */
  archive: boolean;
  /** taskBoardGrantExternalRead — held external_read grant only (WS5). */
  grantExternalRead: boolean;
  /** taskBoardDenyExternalRead — held external_read grant only (WS5). */
  denyExternalRead: boolean;
  /** Activity/details modal — always available. */
  details: true;
}

export function taskCardControls(
  task: Pick<TaskBoardTask, "status"> & Partial<Pick<TaskBoardTask, "agentic" | "activationPolicy">>,
): TaskCardControls {
  const status = task.status;
  return {
    start: status === "queued" && task.activationPolicy === "manual",
    cancel: status === "queued" || status === "active" || status === "interrupted",
    retryInterrupted: status === "interrupted",
    submitInterruptedResult: status === "interrupted",
    verify: status === "pending_user_review",
    rejectWithNotes: status === "pending_user_review",
    // Spec I1: failure decisions surface ONLY when the automated lane is done
    // and the task is genuinely the user's to decide. While the lane is
    // triaging (`failed_pending_review`) the card shows state, not controls —
    // the old arrangement made the user race the lane for the same buttons.
    retryFailure: status === "awaiting_user_review",
    acceptPartialFailure: status === "awaiting_user_review",
    abandonFailure: status === "awaiting_user_review",
    insertPrerequisite: status === "awaiting_user_review",
    repairPlan: status === "needs_planning_review" && Boolean(task.agentic?.planningRepairContext),
    // Every status must expose either cancel or archive — no card may be
    // stuck without an exit. Live/queued work gets cancel; everything else
    // (terminal, review, triage, blocked) gets archive.
    archive: !(status === "queued" || status === "active" || status === "interrupted"),
    grantExternalRead: status === "blocked_pending_external_read_grant",
    denyExternalRead: status === "blocked_pending_external_read_grant",
    details: true,
  };
}

/** Review-detail fields available for the modal, with honest empty states. */
export interface TaskReviewDetails {
  completionCriteria: string | null;
  agentSummary: string | null;
  reviewerNotes: string | null;
  error: string | null;
  blockedReason: string | null;
  reviewVerdict: string | null;
  reviewFindings: string[];
  rejectionHistory: Array<{ rejectedAt: string; rejectedBy: string; reason: string }>;
  expectedDeliverables: Array<{ id: string; kind: string; path: string }>;
  evidenceChecks: Array<{ id: string; description: string; severity: string; satisfied: boolean }>;
  attemptLedger: AttemptLedgerEntry[];
  lastEvidenceFingerprint: string | null;
  soulId: string | null;
  phaseId: string | null;
  parentTaskId: string | null;
  planningRepairContext: {
    originalUserRequest: string;
    rawResponse: string;
    parseError: string;
    failedFieldPath: string | null;
    actionableSchemaCorrection: string;
  } | null;
}

function presentText(value: string | null | undefined): string | null {
  const trimmed = value?.trim();
  return trimmed ? trimmed : null;
}

export function taskReviewDetails(task: TaskBoardTask): TaskReviewDetails {
  const agentic = task.agentic ?? null;
  const verdict = agentic?.reviewerVerdict ?? null;
  return {
    completionCriteria: presentText(task.completionCriteria),
    agentSummary: presentText(task.agentSummary),
    reviewerNotes: presentText(task.reviewerNotes),
    error: presentText(task.error),
    blockedReason: presentText(agentic?.blockedReason),
    reviewVerdict: verdict ? `${verdict.decision}${verdict.summary ? ` — ${verdict.summary}` : ""}` : null,
    reviewFindings: verdict?.findings ?? [],
    rejectionHistory: (task.rejectionHistory ?? []).map((entry) => ({
      rejectedAt: entry.rejectedAt,
      rejectedBy: entry.rejectedBy,
      reason: entry.reason,
    })),
    expectedDeliverables: (agentic?.expectedDeliverables ?? []).map((entry) => ({
      id: entry.id,
      kind: entry.kind,
      path: entry.path,
    })),
    evidenceChecks: (agentic?.evidenceChecks ?? []).map((entry) => ({
      id: entry.id,
      description: entry.description,
      severity: entry.severity,
      satisfied: entry.satisfied,
    })),
    attemptLedger: agentic?.attemptLedger ?? [],
    lastEvidenceFingerprint: presentText(task.lastEvidenceFingerprint),
    soulId: presentText(agentic?.soulId),
    phaseId: presentText(agentic?.phaseId),
    parentTaskId: presentText(agentic?.parentTaskId),
    planningRepairContext: agentic?.planningRepairContext
      ? {
          originalUserRequest: agentic.planningRepairContext.originalUserRequest,
          rawResponse: agentic.planningRepairContext.rawResponse,
          parseError: agentic.planningRepairContext.parseError,
          failedFieldPath: presentText(agentic.planningRepairContext.failedFieldPath),
          actionableSchemaCorrection: agentic.planningRepairContext.actionableSchemaCorrection,
        }
      : null,
  };
}
