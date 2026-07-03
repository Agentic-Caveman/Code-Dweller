import { afterEach, describe, expect, test } from "bun:test";
import {
  flushTimelineRun,
  resetTimelineSequencer,
  submitOrdered,
} from "../src/lib/timelineSequencer";

const tick = () => new Promise((resolve) => setTimeout(resolve, 0));

afterEach(() => resetTimelineSequencer());

describe("pre-WS8 timeline sequencer regressions", () => {
  test("renders live events when earlier sequence numbers are omitted", async () => {
    const seen: string[] = [];
    submitOrdered("run-1", 5, () => seen.push("tool-started"));

    expect(seen).toEqual([]);
    await tick();
    expect(seen).toEqual(["tool-started"]);
  });

  test("keeps stable ordering when contiguous events arrive", () => {
    const seen: string[] = [];
    submitOrdered("run-1", 2, () => seen.push("second"));
    submitOrdered("run-1", 1, () => seen.push("first"));

    expect(seen).toEqual(["first", "second"]);
  });

  test("duplicate sequence submissions do not create duplicate buffered actions", () => {
    const seen: string[] = [];
    submitOrdered("run-1", 2, () => seen.push("old"));
    submitOrdered("run-1", 2, () => seen.push("new"));
    flushTimelineRun("run-1");

    expect(seen).toEqual(["new"]);
  });
});
