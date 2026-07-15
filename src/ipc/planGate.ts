import { invoke } from "../diagnostics/transitionInstrumentation";

/// PLAN-GATE-001: Accept/Reject/Cancel a pending plan from the Artifacts tab.
/// This is NOT a permission prompt — it resolves the plan-gate oneshot that the
/// backend tool loop is parked on.

export const PLAN_GATE_COMMANDS = {
  respond: "plan_respond",
  pending: "plan_pending",
} as const;

export type PlanGateDecision = "accept" | "reject" | "cancel";

export interface PlanRespondInput {
  planId: string;
  decision: PlanGateDecision;
  note?: string | null;
}

export interface PlanTask {
  id: string;
  label: string;
  status: "pending" | "in_progress" | "done";
}

/** Resolve a pending plan decision. Returns false when the plan is stale
 * (already resolved / unknown), which the store treats as a no-op. */
export async function planRespond(input: PlanRespondInput): Promise<boolean> {
  return invoke<boolean>(PLAN_GATE_COMMANDS.respond, {
    planId: input.planId,
    decision: input.decision,
    note: input.note ?? null,
  });
}

export interface PendingPlanSnapshot {
  planId: string;
  requestId: string | null;
  revision: number;
  createdAt: string;
  markdown: string;
}

/** The plan (if any) currently parked at the acceptance gate. Used to hydrate
 * the plan artifact store when the renderer subscribed after the
 * planArtifactCreated event already fired. */
export async function planPending(): Promise<PendingPlanSnapshot | null> {
  return invoke<PendingPlanSnapshot | null>(PLAN_GATE_COMMANDS.pending);
}
