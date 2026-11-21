import { describe, expect, test } from "bun:test";
import type { Pulse, PulseRun } from "../src/ipc/pulse";
import { failedPulseRunsForSession, pulseFailureSummary } from "../src/lib/pulseFailureTimeline";

const pulses = [
  { id: "pulse-a", sessionId: "sess-a" },
  { id: "pulse-b", sessionId: "sess-b" },
] as Pulse[];

const failed = {
  id: "run-1", pulseId: "pulse-a", status: "failed",
  scheduledAt: "2026-11-08T22:45:00-05:00", finishedAt: "2026-11-08T22:45:01-05:00",
  initialModelId: "grok-4.7", completedModelId: null, error: "raw untrusted provider body",
} as PulseRun;

describe("Pulse failed execution in the dedicated session", () => {
  test("shows past failed runs even when no model generated an assistant reply", () => {
    const visible = failedPulseRunsForSession(pulses, [
      { ...failed, id: "other", pulseId: "pulse-b" },
      { ...failed, id: "successful", status: "completed" },
      failed,
    ], "sess-a");
    expect(visible.map((run) => run.id)).toEqual(["run-1"]);
    expect(failedPulseRunsForSession(pulses, [failed], "sess-b")).toEqual([]);
    expect(failedPulseRunsForSession(pulses, [failed], null)).toEqual([]);
  });

  test("never leaks raw provider error bodies into a timeline failure notice", () => {
    expect(pulseFailureSummary(failed)).toBe("Execution failed before completion");
    expect(pulseFailureSummary({ ...failed, failureCode: "provider_quota_exhausted", httpStatus: 402 }))
      .toBe("provider quota exhausted · HTTP 402");
    expect(pulseFailureSummary({ ...failed, error: "secret token: xyz" })).not.toContain("secret");
  });

});
