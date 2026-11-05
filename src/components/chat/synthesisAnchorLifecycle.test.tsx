import { describe, expect, it } from "vitest";
import { renderToStaticMarkup } from "react-dom/server";
import { ToolTimelineBlock } from "./ToolTimelineBlock";
import { applyToolEvent, createTimeline, normalizeExecutionEvent } from "../../lib/toolTimeline";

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
