import { describe, expect, it } from "vitest";
import {
  executionCapacityRecommendationIsApplied,
  validateExecutionCapacityCustom,
} from "./executionCapacitySettings";
import type { ExecutionCapacityRecommendation, ExecutionCapacityStatus } from "../ipc/executionCapacity";

describe("execution capacity settings", () => {
  it("accepts positive custom values and allows perHost above the machine default", () => {
    expect(validateExecutionCapacityCustom("32", "24")).toEqual({
      ok: true,
      perHost: 32,
      perProject: 24,
    });
  });

  it("rejects invalid custom values before sending them to the backend", () => {
    expect(validateExecutionCapacityCustom("0", "1")).toEqual({
      ok: false,
      error: "perHost and perProject must both be positive whole numbers.",
    });
    expect(validateExecutionCapacityCustom("8", "9")).toEqual({
      ok: false,
      error: "perProject cannot exceed perHost.",
    });
    expect(validateExecutionCapacityCustom("8.5", "4")).toEqual({
      ok: false,
      error: "perHost and perProject must both be positive whole numbers.",
    });
  });

  it("only calls an Auto recommendation applied after the backend reports Auto with matching limits", () => {
    const recommendation: ExecutionCapacityRecommendation = {
      perHost: 8,
      perProject: 8,
      calibration: {
        logicalProcessors: 16,
        processorIdentifier: "test",
        totalMemoryBytes: 32,
        measuredAt: "2026-09-21T16:00:00-04:00",
      },
      measurements: [],
    };
    const status: ExecutionCapacityStatus = {
      mode: "default",
      effectivePerHost: 8,
      effectivePerProject: 8,
      defaultPerHost: 8,
      defaultPerProject: 8,
      logicalProcessors: 16,
      hardwareChanged: false,
      pendingRecommendation: recommendation,
    };
    expect(executionCapacityRecommendationIsApplied(status, recommendation)).toBe(false);
    expect(
      executionCapacityRecommendationIsApplied({ ...status, mode: "auto" }, recommendation),
    ).toBe(true);
  });
});
