import { describe, expect, test } from "bun:test";
import {
  formatGoalElapsed, goalElapsedMs, isLegacyGoalNotice,
  restoreGoalTimer, setGoalPaused, startGoalTimer,
} from "./sessionGoalTimer";

describe("session goal active timer", () => {
  test("runs, freezes while paused, and resumes without counting paused wall time", () => {
    const started = startGoalTimer(1000);
    expect(goalElapsedMs(started, 61_000)).toBe(60_000);
    const paused = setGoalPaused(started, true, 61_000);
    expect(paused.paused).toBe(true);
    expect(goalElapsedMs(paused, 5_000_000)).toBe(60_000);
    const restored = restoreGoalTimer("keep working", paused, 7_000_000)!;
    expect(goalElapsedMs(restored, 8_000_000)).toBe(60_000);
    const resumed = setGoalPaused(restored, false, 8_000_000);
    expect(goalElapsedMs(resumed, 8_005_000)).toBe(65_000);
    expect(formatGoalElapsed(goalElapsedMs(resumed, 8_005_000))).toBe("1:05");
    expect(formatGoalElapsed(3_665_000)).toBe("1:01:05");
  });

  test("a running persisted timer continues across a reload; legacy goals start at zero", () => {
    const original = startGoalTimer(10_000);
    expect(goalElapsedMs(restoreGoalTimer("goal", original, 30_000)!, 36_000)).toBe(26_000);
    expect(goalElapsedMs(restoreGoalTimer("old goal", undefined, 36_000)!, 36_000)).toBe(0);
    expect(restoreGoalTimer(null, original, 36_000)).toBeNull();
    expect(goalElapsedMs(setGoalPaused(original, false, 70_000), 70_000)).toBe(60_000);
  });

  test("only obsolete generated goal notices are hidden, not real user messages", () => {
    const notice = {
      role: "assistant", status: "notice",
      content: "**Session goal set**\n\nfinish the task\n\nEvery response stays aligned with this until you change it or run `/goal clear`.",
    };
    expect(isLegacyGoalNotice(notice)).toBe(true);
    expect(isLegacyGoalNotice({ ...notice, role: "user" })).toBe(false);
    expect(isLegacyGoalNotice({ ...notice, status: "ready" })).toBe(false);
    expect(isLegacyGoalNotice({ role: "assistant", status: "notice", content: "Session goal cleared." })).toBe(true);
  });
});
