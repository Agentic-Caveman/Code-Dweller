import type { ExecutionCapacityRecommendation, ExecutionCapacityStatus } from "../ipc/executionCapacity";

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
    return { ok: false, error: "perHost and perProject must both be positive whole numbers." };
  }
  if (perProject > perHost) {
    return { ok: false, error: "perProject cannot exceed perHost." };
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
