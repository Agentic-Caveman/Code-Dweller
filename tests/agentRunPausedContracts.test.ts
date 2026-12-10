import { describe, expect, test } from "bun:test";
import {
  canStopRun,
  canTakeoverRun,
  isActivelyRunningRun,
  isPausedRun,
  isTerminalRun,
} from "../src/ipc/agentRuns";

describe("paused AgentRun semantics", () => {
  test("paused is unresolved but not actively working", () => {
    expect(isPausedRun("stopped")).toBe(true);
    expect(isTerminalRun("stopped")).toBe(false);
    expect(isActivelyRunningRun("stopped")).toBe(false);
    expect(canStopRun("stopped")).toBe(false);
    expect(canTakeoverRun("stopped")).toBe(true);
  });

  test("ready for review is inactive and cannot be redundantly stopped", () => {
    expect(isActivelyRunningRun("ready_for_review")).toBe(false);
    expect(canStopRun("ready_for_review")).toBe(false);
    expect(canTakeoverRun("ready_for_review")).toBe(true);
  });

  test("working and correcting stay live while final states stay final", () => {
    for (const status of ["waiting_capacity", "working", "correcting"] as const) {
      expect(isActivelyRunningRun(status)).toBe(true);
      expect(canStopRun(status)).toBe(true);
    }
    expect(isActivelyRunningRun("waiting_for_parent")).toBe(false);
    expect(canStopRun("waiting_for_parent")).toBe(true);
    for (const status of ["completed", "failed", "taken_over"] as const) {
      expect(isActivelyRunningRun(status)).toBe(false);
      expect(isTerminalRun(status)).toBe(true);
    }
    expect(canTakeoverRun("failed")).toBe(true);
    expect(canTakeoverRun("completed")).toBe(false);
    expect(canTakeoverRun("taken_over")).toBe(false);
  });
});
