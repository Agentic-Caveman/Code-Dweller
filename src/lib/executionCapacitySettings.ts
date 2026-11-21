import type { ExecutionCapacityRecommendation, ExecutionCapacityStatus } from "../ipc/executionCapacity";

/** User-facing command limits, not agent/model concurrency. */
export function describeExecutionCapacityLimits(perHost: number, perProject: number): string {
  const plural = (count: number) => count === 1 ? "command" : "commands";
  return `Up to ${perHost} ${plural(perHost)} at once across Code Dweller; up to ${perProject} from any one project.`;
}

export type ValidatedExecutionCapacityCustom =
  | { ok: true; perHost: number; perProject: number }
  | { ok: false; error: string };

export function validateExecutionCapacityCustom(
  perHostText: string,
  perProjectText: string,
): ValidatedExecutionCapacityCustom {
  const perHost = Number(perHostText);
  const perProject = Number(perProjectText);
  if (!Number.isInteger(perHost) || perHost < 1 || !Number.isInteger(perProject) || perProject < 1) {
    return { ok: false, error: "Enter a whole number of 1 or higher for both limits." };
  }
  if (perProject > perHost) {
    return { ok: false, error: "The per-project limit cannot be higher than the total limit." };
  }
  return { ok: true, perHost, perProject };
}

export function executionCapacityRecommendationIsApplied(
  status: ExecutionCapacityStatus | null,
  recommendation: ExecutionCapacityRecommendation | null,
): boolean {
  return Boolean(
    status
      && recommendation
      && status.mode === "auto"
      && status.effectivePerHost === recommendation.perHost
      && status.effectivePerProject === recommendation.perProject,
  );
}
