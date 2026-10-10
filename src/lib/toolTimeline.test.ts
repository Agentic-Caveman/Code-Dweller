import { describe, expect, it } from "vitest";
import {
  applyToolEvent,
  capTimelineText,
  createTimeline,
  flushProgress,
  flushReasoning,
  hydratePersistedAnchors,
  isTerminalStatus,
  normalizeToolCallStatus,
  normalizeExecutionEvent,
  pruneTimelineForRetention,
  removeProgressItemsById,
  upsertOpenReasoning,
  withoutReasoning,
  type ToolTimeline,
} from "./toolTimeline";

describe("lost tool execution status", () => {
  it("keeps a lost terminal event distinct from failure", () => {
    const status = normalizeToolCallStatus("lost");
    expect(status).toBe("lost");
    expect(status && isTerminalStatus(status)).toBe(true);

    const event = normalizeExecutionEvent({
      type: "toolExecuted",
      toolCallId: "lost-call",
      status: "failed",
      ok: false,
      background: true,
      output: { status: "lost" },
    });
    expect(event?.kind).toBe("executed");
    if (event?.kind === "executed") expect(event.status).toBe("lost");
  });

  it("keeps a background launch live until the runtime snapshot is terminal", () => {
    const event = normalizeExecutionEvent({
      type: "toolExecuted",
      toolCallId: "background-call",
      status: "success",
      ok: true,
      background: true,
      output: { status: "running", stdout: "still working" },
    });
    expect(event?.kind).toBe("executed");
    if (event?.kind === "executed") expect(event.status).toBe("running");
  });

  it("terminates an output inspection while the inspected job keeps running", () => {
    const event = normalizeExecutionEvent({
      type: "toolExecuted", toolName: "read_command_job", toolCallId: "read-job",
      status: "success", ok: true, background: true, output: { status: "running" },
    });
    expect(event?.kind).toBe("executed");
    if (event?.kind === "executed") expect(event.status).toBe("success");
  });
});

describe("reasoning suppression", () => {
  it("drops only the reasoning rows and keeps narration in place", () => {
    let timeline = createTimeline({ messageId: "m1", source: "chat" });
    timeline = flushReasoning(timeline, "I should read the file first.");
    timeline = flushProgress(timeline, "Let me read the file.");
    timeline = flushReasoning(timeline, "Now compare the two.");
    timeline = flushProgress(timeline, "Comparing them now.");

    const shown = withoutReasoning(timeline);
    expect(shown.items.map((item) => item.kind)).toEqual(["progress", "progress"]);
    // Presentation only: the stored timeline still has its reasoning.
    expect(timeline.items.filter((item) => item.kind === "reasoning")).toHaveLength(2);
    // Nothing to hide returns the same timeline, so renders stay stable.
    expect(withoutReasoning(shown)).toBe(shown);
  });
});

describe("inter-round prose kinds", () => {
  it("keeps narration and reasoning as separate kinds", () => {
    // They were both `progress`, so the renderer could not tell the model's
    // narration from its thinking and gave the ordinary prose the reasoning
    // lane's accent rule.
    let timeline = createTimeline({ messageId: "m1", source: "chat" });
    timeline = flushProgress(timeline, "Let me read the file.");
    timeline = flushReasoning(timeline, "The caller is what actually matters here.");

    expect(timeline.items.map((item) => item.kind)).toEqual(["progress", "reasoning"]);
  });

  it("retracts an abandoned pass's reasoning rows, not just its narration", () => {
    // The subscriber that reports these ids for rollback writes reasoning rows;
    // matching `progress` alone left an abandoned pass's thinking on screen.
    let timeline = createTimeline({ messageId: "m2", source: "chat" });
    timeline = flushProgress(timeline, "narration");
    timeline = flushReasoning(timeline, "thinking");
    const ids = timeline.items.map((item) => item.id);

    expect(removeProgressItemsById(timeline, ids).items).toHaveLength(0);
  });

  it("never truncates reasoning at ingestion, live updates, or retention pruning", () => {
    const reasoning = "R".repeat(25_000);
    let timeline = createTimeline({ messageId: "m-long", source: "chat" });
    timeline = flushReasoning(timeline, reasoning);
    timeline = upsertOpenReasoning(timeline, "reasoning-live", reasoning);

    const reasoningRows = timeline.items.filter((item) => item.kind === "reasoning");
    expect(reasoningRows).toHaveLength(2);
    expect(reasoningRows[0].kind === "reasoning" && reasoningRows[0].content).toBe(reasoning);
    expect(reasoningRows[1].kind === "reasoning" && reasoningRows[1].content).toBe(reasoning);

    const pruned = pruneTimelineForRetention(timeline, 1);
    const prunedReasoning = pruned.items.filter((item) => item.kind === "reasoning");
    expect(prunedReasoning[0].kind === "reasoning" && prunedReasoning[0].content).toBe(reasoning);
  });
});

describe("capTimelineText", () => {
  it("leaves short strings unchanged", () => {
    expect(capTimelineText("short error reason", 500)).toBe("short error reason");
  });

  it("caps strings longer than maxLength with an ellipsis", () => {
    const longString = "A".repeat(600);
    const result = capTimelineText(longString, 500);
    expect(result).toBeDefined();
    expect(result!.length).toBe(500);
    expect(result!.endsWith("…")).toBe(true);
  });
});

describe("normalizeExecutionEvent synthesisTurnRejected", () => {
  it("caps synthesis rejection reason to 500 chars and preserves inert markdown/html strings", () => {
    const hugeReason = `synthesis JSON did not parse: invalid type: string "<details> \`\`\`js ${"B".repeat(1000)}"`;
    const event = normalizeExecutionEvent(
      {
        type: "synthesisTurnRejected",
        reason: hugeReason,
        phase: "gate",
        segmentIndex: 2,
      },
      100,
    );

    expect(event).toBeDefined();
    expect(event?.kind).toBe("anchor");
    if (event?.kind === "anchor") {
      expect(event.anchor.status).toBe("rejected");
      expect(event.correlation.toolCallId).toBe("anchor-2");
      expect(event.anchor.rejectedReason).toBeDefined();
      expect(event.anchor.rejectedReason!.length).toBeLessThanOrEqual(500);
      expect(event.anchor.rejectedReason).toContain("<details>");
      expect(event.anchor.rejectedReason).toContain("```js");
    }
  });
});

describe("anchor lifecycle correlation and hydration", () => {
  const host = { messageId: "assistant-1", source: "chat" as const, requestId: "request-a" };

  function persisted(segmentIndex: number, anchorId: string, sessionId = "session-a") {
    return {
      anchorId,
      sessionId,
      requestId: "request-a",
      runId: "request-a",
      route: "local",
      createdAt: `2026-08-08T00:00:0${segmentIndex}Z`,
      segmentIndex,
      toolCallCount: 1,
      evidenceRefCount: 1,
      contextPressureAtCreation: 80,
      triggerReason: "call_count",
      validationStatus: "valid",
    };
  }

  it("settles a rejected row with the later successful anchor instead of appending a repaired row", () => {
    let timeline: ToolTimeline = createTimeline(host);
    const gate = normalizeExecutionEvent({ type: "synthesisGateFired", segmentIndex: 2 }, 1)!;
    const rejected = normalizeExecutionEvent({ type: "synthesisTurnRejected", segmentIndex: 2, reason: "bad JSON" }, 2)!;
    const created = normalizeExecutionEvent({ type: "segmentAnchorCreated", segmentIndex: 2, anchorId: "anchor-2" }, 3)!;
    timeline = applyToolEvent(timeline, gate);
    timeline = applyToolEvent(timeline, rejected);
    timeline = applyToolEvent(timeline, created);
    const anchors = timeline.items.filter((item) => item.kind === "anchor");
    expect(anchors).toHaveLength(1);
    expect(anchors[0].kind === "anchor" && anchors[0].anchor.status).toBe("recorded");
    expect(anchors[0].kind === "anchor" && anchors[0].anchor.anchorId).toBe("anchor-2");
    expect(anchors[0].kind === "anchor" && anchors[0].anchor.rejectedReason).toBeUndefined();
  });

  it("merges live and persisted rows by anchor id/segment and ignores another session", () => {
    let timeline: ToolTimeline = createTimeline(host);
    const live = normalizeExecutionEvent({ type: "segmentAnchorCreated", segmentIndex: 1, anchorId: "anchor-1" }, 4)!;
    timeline = applyToolEvent(timeline, live);
    timeline = hydratePersistedAnchors(
      timeline,
      [persisted(1, "anchor-1"), persisted(2, "anchor-2", "session-b")],
      "session-a",
    );
    const anchors = timeline.items.filter((item) => item.kind === "anchor");
    expect(anchors).toHaveLength(1);
    expect(anchors[0].kind === "anchor" && anchors[0].anchor.segmentIndex).toBe(1);
  });
});

describe("normalizeExecutionEvent segmentAnchorCreated", () => {
  it("preserves replace disposition metadata for the timeline", () => {
    const event = normalizeExecutionEvent(
      {
        type: "segmentAnchorCreated",
        segmentIndex: 3,
        anchorId: "anchor-3",
        triggerReason: "call_count",
        toolCallCompaction: "replace",
        replacedToolCallCount: 4,
      },
      101,
    );

    expect(event?.kind).toBe("anchor");
    if (event?.kind === "anchor") {
      expect(event.anchor.toolCallCompaction).toBe("replace");
      expect(event.anchor.replacedToolCallCount).toBe(4);
    }
  });
});

describe("normalizeExecutionEvent sessionCompactionRequired", () => {
  it("keeps the owner and pressure facts for an actionable timeline warning", () => {
    const event = normalizeExecutionEvent(
      {
        type: "sessionCompactionRequired",
        sessionId: "session-a",
        requestId: "request-a",
        committedBaselineTokens: 8_000,
        liveWorkspaceTokens: 2_000,
        projectedTokens: 10_000,
        triggerThreshold: 7_500,
        reclaimedPairs: 2,
        projectedTokensAfterReclaim: 8_500,
        message: "compact this session",
      },
      12,
    );

    expect(event?.kind).toBe("compactionRequired");
    if (event?.kind === "compactionRequired") {
      expect(event.compaction.sessionId).toBe("session-a");
      expect(event.compaction.requestId).toBe("request-a");
      expect(event.compaction.reclaimedPairs).toBe(2);
      expect(event.compaction.triggerThreshold).toBe(7_500);
    }
  });
});
