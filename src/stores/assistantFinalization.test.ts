import { describe, expect, test } from "vitest";
import {
  EMPTY_ASSISTANT_FALLBACK,
  finalizeVisibleAssistantContent,
  timelineHasToolCalls,
} from "./chatHistoryStore";
import type { ToolTimelineItem } from "../lib/toolTimeline";

describe("final answer after synthesis checkpoints", () => {
  test("an anchor with zero tool executions does not become a tool-loop failure", () => {
    const items = [{ kind: "anchor", id: "checkpoint", anchor: {} }] as ToolTimelineItem[];
    expect(timelineHasToolCalls(items)).toBe(false);
    expect(finalizeVisibleAssistantContent({
      visibleContent: "", reasoningContent: "", stopped: false,
      hasValidRoutedPlan: false, toolTimelineItems: Number(timelineHasToolCalls(items)),
    }).content).toBe(EMPTY_ASSISTANT_FALLBACK);
  });

  test("a real tool group is still classified as tool execution", () => {
    const items = [{ kind: "toolGroup", id: "tools", title: "Executed", tools: [{ id: "one" }] }] as ToolTimelineItem[];
    expect(timelineHasToolCalls(items)).toBe(true);
    expect(finalizeVisibleAssistantContent({
      visibleContent: "", reasoningContent: "", stopped: false,
      hasValidRoutedPlan: false, toolTimelineItems: Number(timelineHasToolCalls(items)),
    }).content).toContain("tool loop ended");
  });
});
