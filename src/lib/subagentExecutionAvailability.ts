// ---------------------------------------------------------------------------
// Sub-agent execution availability (shared FE rule).
//
// Agentic planning / multi-agent execution needs a route that can actually
// serve sub-agents. That is true when:
//   * modelRole is "both" (one loaded model serves caveman + sub-agents), OR
//   * a complete separate sub-agent route is present: non-empty subagentModelId
//     AND non-empty subagentRoute.
//
// subagentModelId alone is NOT availability — without a route the backend has
// no transport for the sub-agent. Incomplete separate-route status is denied.
// ---------------------------------------------------------------------------

import type { InferenceStatus } from "../ipc/inference";

/** Exact notice shown (and persisted) when /agentic-planning is denied. */
export const SUBAGENT_EXECUTION_UNAVAILABLE_NOTICE =
  "Sub-agent execution is not available. Load a model with role “both”, or configure a complete separate sub-agent model and route, then try /agentic-planning again.";

/** Exact typed failure code for user-direct create rejected pre-write. */
export const SUBAGENT_EXECUTION_UNAVAILABLE_CODE = "SUBAGENT_EXECUTION_UNAVAILABLE";

/** Exact typed failure message for user-direct create rejected pre-write. */
export const SUBAGENT_EXECUTION_UNAVAILABLE_MESSAGE =
  "Sub-agent execution is not available. Load a model with role “both”, or configure a complete separate sub-agent model and route before adding a user-direct task.";

export type SubagentExecutionAvailabilityInput = {
  modelRole?: string | null;
  subagentModelId?: string | null;
  subagentRoute?: string | null;
};

/**
 * Named availability helper: role-both OR complete separate sub-agent route.
 * Does not treat subagentModelId alone as available.
 */
export function isSubagentExecutionAvailable(
  status: SubagentExecutionAvailabilityInput | null | undefined,
): boolean {
  if (!status) return false;
  if (status.modelRole === "both") return true;
  const modelId = typeof status.subagentModelId === "string" ? status.subagentModelId.trim() : "";
  const route = typeof status.subagentRoute === "string" ? status.subagentRoute.trim() : "";
  return modelId.length > 0 && route.length > 0;
}

export function isSubagentExecutionAvailableFromInferenceStatus(
  status: Pick<InferenceStatus, "modelRole" | "subagentModelId" | "subagentRoute"> | null | undefined,
): boolean {
  return isSubagentExecutionAvailable(status);
}
