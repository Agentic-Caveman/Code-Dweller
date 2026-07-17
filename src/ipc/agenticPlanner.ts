import { invoke } from "../diagnostics/transitionInstrumentation";

export const AGENTIC_PLANNER_COMMANDS = {
  planRequest: "agentic_plan_request",
  planIntake: "agentic_plan_intake",
} as const;

/** Mirrors `agentic_planner::AgenticPlanOutcome` on the Rust side. */
export type AgenticPlanOutcomeKind =
  | "created"
  | "review_required"
  | "needs_planning_review"
  | "blocked"
  | "parse_failed"
  | "inference_failed";

export interface AgenticPlanRequest {
  /** The user's original work request (the planner plans for this verbatim). */
  userRequest: string;
  /** Optional user-facing request to use if planning fails and a review card is created. */
  displayUserRequest?: string;
  /** Backend-owned chat bubble id so plan/worker events correlate to chat. */
  hostMessageId: string;
  /** Source chat mode so the backend can choose the matching primary soul. */
  mode?: "agentic" | "code";
  /** Session authority used by the backend to resolve the persisted project root. */
  sessionId?: string;
  /** Repair lineage: the failed planning-review task this request repairs. */
  repairedFromTaskId?: string;
}

export interface AgenticPlanResponse {
  outcome: AgenticPlanOutcomeKind;
  taskCount: number;
  phaseCount: number;
  /** Human-readable failure reason. Never contains raw task ids. */
  reason: string | null;
  validationCodes: string[];
  repairAttempted: boolean;
  repairCount: number;
  repairSucceeded: boolean;
  originalPlanChecksum: string | null;
  repairedPlanChecksum: string | null;
  /** The `needs_planning_review` parent task id created/updated for a `parse_failed` outcome. */
  parentTaskId: string | null;
  workflowId: string | null;
  revisionId: string | null;
}

export function agenticPlanRequest(request: AgenticPlanRequest): Promise<AgenticPlanResponse> {
  return invoke<AgenticPlanResponse>(AGENTIC_PLANNER_COMMANDS.planRequest, { request });
}

export interface AgenticPlanIntakeRequest {
  /** Raw text from between the `%%PLAN_START%%` / `%%PLAN_END%%` delimiters. */
  rawResponse: string;
  /** The user's original work request (the plan is intaken for this verbatim). */
  userRequest: string;
  /** Backend-owned chat bubble id so plan/worker events correlate to chat. */
  hostMessageId: string;
  /** Source chat mode so repair uses the matching primary soul. */
  mode?: "agentic" | "code";
  /** Session authority used by the backend to resolve the persisted project root. */
  sessionId?: string;
}

/**
 * Intake a plan that the normal streamed turn already produced (promote-on-
 * signal path). No fresh planning inference runs; the backend extracts,
 * normalizes, repairs, and intakes the provided raw plan text.
 */
export function agenticPlanIntake(request: AgenticPlanIntakeRequest): Promise<AgenticPlanResponse> {
  return invoke<AgenticPlanResponse>(AGENTIC_PLANNER_COMMANDS.planIntake, { request });
}

/** Clean, user-facing summary for a planner result. No task ids, no soul files. */
export function describePlanResponse(response: AgenticPlanResponse): string {
  if (response.outcome === "created") {
    const tasks = `${response.taskCount} task${response.taskCount === 1 ? "" : "s"}`;
    const phases = `${response.phaseCount} phase${response.phaseCount === 1 ? "" : "s"}`;
    return `Created an agentic plan with ${tasks} across ${phases}. Work is queued on the Task Board.`;
  }
  if (response.outcome === "review_required") {
    const tasks = `${response.taskCount} task${response.taskCount === 1 ? "" : "s"}`;
    const phases = `${response.phaseCount} phase${response.phaseCount === 1 ? "" : "s"}`;
    return `Prepared ${tasks} across ${phases}. Review the plan before execution.`;
  }
  const reason = response.reason?.trim() ? `: ${response.reason.trim()}` : ".";
  if (response.outcome === "needs_planning_review") {
    return `Planning failed validation${reason} A non-executable planning review item was added to the Task Board.`;
  }
  if (response.outcome === "blocked") {
    return `Planning was blocked before any work was created${reason}`;
  }
  if (response.outcome === "parse_failed") {
    return `I couldn't structure that into a runnable plan${reason} A non-executable planning review item was added to the Task Board.`;
  }
  return `Planning failed${reason}`;
}
