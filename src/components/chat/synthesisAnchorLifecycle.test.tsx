import { describe, expect, it } from "vitest";
import { renderToStaticMarkup } from "react-dom/server";
import { ToolTimelineBlock } from "./ToolTimelineBlock";
import { applyToolEvent, createTimeline, normalizeExecutionEvent } from "../../lib/toolTimeline";
import type { ToolTimeline } from "../../lib/toolTimeline";

describe("synthesis anchor recording indicator", () => {
  it("stops recording when its request ends without a completed anchor", () => {
    const timeline = applyToolEvent(
      createTimeline({ messageId: "assistant-1", source: "chat" }),
      normalizeExecutionEvent({ type: "synthesisGateFired", segmentIndex: 1 })!,
    );
    const live = renderToStaticMarkup(<ToolTimelineBlock timeline={timeline} streaming />);
    const ended = renderToStaticMarkup(<ToolTimelineBlock timeline={timeline} streaming={false} />);
    expect(live).toContain("recording");
    expect(ended).not.toContain("recording");
    expect(ended).not.toContain("animate-spin");
    expect(ended).toContain("incomplete");
  });
});

describe("tool group heading from historical data", () => {
  it("recalculates an old repeated generic heading without discarding any tool calls", () => {
    const tools = [
      ...Array.from({ length: 2 }, (_, index) => ({ toolCallId: `list-${index}`, toolName: "list_directory", status: "success", target: { summary: `Listed directory ${index}` }, correlation: { toolCallId: `list-${index}` } })),
      ...Array.from({ length: 8 }, (_, index) => ({ toolCallId: `external-${index}`, toolName: `mcp_extension_${index}`, status: index === 7 ? "running" : "success", target: { summary: `Extension tool ${index}` }, correlation: { toolCallId: `external-${index}` } })),
    ];
    const timeline = {
      schemaVersion: 1,
      host: { messageId: "assistant-old", source: "code" },
      items: [{ kind: "toolGroup", id: "group-old", title: "Listed 2 folders / " + "Used 1 tool / ".repeat(8), tools }],
    } as unknown as ToolTimeline;
    const markup = renderToStaticMarkup(<ToolTimelineBlock timeline={timeline} streaming />);
    expect(markup).toContain("Listed 2 folders / 8 other actions");
    expect(markup).not.toContain("Used 1 tool");
    expect(markup).toContain("Extension tool 7");
    expect((markup.match(/data-tool-call-id=/g) ?? [])).toHaveLength(10);
  });
});
