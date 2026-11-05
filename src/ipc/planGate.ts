import { invoke } from "../diagnostics/transitionInstrumentation";

/// PLAN-GATE-001: Accept/Reject/Cancel a pending plan from the Artifacts tab.
/// This is NOT a permission prompt — it resolves the plan-gate oneshot that the
/// backend tool loop is parked on.

export const PLAN_GATE_COMMANDS = {
  respond: "plan_respond",
  pending: "plan_pending",
  forSession: "plans_for_session",
} as const;

export type PlanGateDecision = "accept" | "reject" | "cancel";

export interface PlanRespondInput {
  planId: string;
  decision: PlanGateDecision;
  sessionId: string;
  expectedRevision?: number;
  note?: string | null;
}

export type PlanTaskStatus =
  | "pending"
  | "in_progress"
  | "done"
  | "blocked"
  | "error"
  | (string & {});

export interface PlanTask {
  id: string;
  label: string;
  status: PlanTaskStatus;
}

/** Resolve a pending plan decision. Returns false when the plan is stale
 * (already resolved / unknown), which the store treats as a no-op. */
export async function planRespond(input: PlanRespondInput): Promise<boolean> {
  return invoke<boolean>(PLAN_GATE_COMMANDS.respond, {
    planId: input.planId,
    decision: input.decision,
    sessionId: input.sessionId,
    expectedRevision: input.expectedRevision ?? null,
    note: input.note ?? null,
  });
}

export interface PendingPlanSnapshot {
  planId: string;
  sessionId: string | null;
  requestId: string | null;
  revision: number;
  createdAt: string;
  markdown: string;
}

/** The plan (if any) currently parked at the acceptance gate. Used to hydrate
 * the plan artifact store when the renderer subscribed after the
 * planArtifactCreated event already fired. */
export async function planPending(sessionId: string): Promise<PendingPlanSnapshot | null> {
  return invoke<PendingPlanSnapshot | null>(PLAN_GATE_COMMANDS.pending, { sessionId });
}

export interface PlanTransition {
  at: string;
  event: string;
  revision: number;
  note?: string | null;
}

export interface PlanInterruptionSnapshot {
  checkpointId: string;
  state: "ready" | "checkpoint_failed" | string;
  createdAt: string;
  runId: string;
  failureClass: string;
  failureMessage: string;
  planRevision: number;
}

/** A plan restored from disk, with its checklist position and audit trail. */
export interface PlanRecordSnapshot {
  planId: string;
  title: string;
  artifactPath: string;
  sessionId: string | null;
  requestId: string | null;
  revision: number;
  status: string;
  createdAt: string;
  updatedAt: string;
  markdown: string;
  tasks: PlanTask[];
  currentTaskId: string | null;
  transitions: PlanTransition[];
  lastEventSeq: number;
  interruption: PlanInterruptionSnapshot | null;
  /** Unfinished on disk and not live in this process — i.e. a restart ate it. */
  interrupted: boolean;
}

/** This session's durable plans, newest first. Unlike `planPending`, which only
 * sees in-memory state, this survives a restart. */
export async function plansForSession(sessionId: string): Promise<PlanRecordSnapshot[]> {
  return invoke<PlanRecordSnapshot[]>(PLAN_GATE_COMMANDS.forSession, { sessionId });
}
