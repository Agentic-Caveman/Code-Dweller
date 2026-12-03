import { describe, expect, test } from "bun:test";
import type { ChatTimelineMessage } from "../stores/chatHistoryStore";
import { mergeWorkerTranscriptIncrementally } from "./workerTranscriptReconciliation";

/**
 * Runtime behaviour of the ID-stable worker transcript merge.
 *
 * The old completion path replaced the whole transcript from the session file,
 * which discarded the locally settled answer, the reasoning rows and the
 * tool-timeline presentation state, and could briefly show an OLDER transcript
 * when InferenceDone arrived before the backend commit. The merge must instead
 * converge by stable message id: adopt what the backend strictly extends or
 * owns, keep everything the live view holds, never lose reasoning.
 */

function message(overrides: Partial<ChatTimelineMessage>): ChatTimelineMessage {
  return {
    id: "answer-1",
    role: "assistant",
    content: "",
    status: "ready",
    createdAt: 1_000,
    ...overrides,
  } as ChatTimelineMessage;
}

const TOOL_TIMELINE = {
  version: 1,
  items: [{ kind: "anchor", anchor: { anchorId: "anchor-1", segmentIndex: 0 } }],
} as unknown as ChatTimelineMessage["toolTimeline"];

describe("the worker transcript's ID-stable merge", () => {
  test("restart terminal loss replaces a stale running row even without a newer timestamp", () => {
    const timeline = (status: string) => ({ schemaVersion: 1, host: { messageId: "answer-1", source: "chat" },
      items: [{ kind: "toolGroup", id: "group-1", tools: [{ toolCallId: "write-1", toolName: "write_file", status }] }],
    }) as unknown as ChatTimelineMessage["toolTimeline"];
    const held = [message({ toolTimeline: timeline("running") })];
    const durable = [message({ status: "stopped", toolTimeline: timeline("lost") })];
    const merged = mergeWorkerTranscriptIncrementally({ held, durable });
    expect(merged[0].status).toBe("stopped");
    const group = merged[0].toolTimeline?.items[0];
    expect(group?.kind === "toolGroup" && group.tools[0].status).toBe("lost");
  });
  test("an orphaned streaming shell yields to the durable record", () => {
    const held = [
      message({ id: "objective-1", role: "user", content: "do the thing" }),
      message({
        id: "answer-1",
        status: "streaming",
        content: "partial ans",
        requestId: "req-1",
      }),
    ];
    const durable = [
      message({ id: "objective-1", role: "user", content: "do the thing" }),
      message({
        id: "answer-1",
        content: "partial answer, finished",
        reasoningContent: "why it is so",
        requestId: "req-1",
      }),
    ];
    const merged = mergeWorkerTranscriptIncrementally({ held, durable });
    expect(merged).toHaveLength(2);
    expect(merged[1]).toMatchObject({
      id: "answer-1",
      content: "partial answer, finished",
      reasoningContent: "why it is so",
      status: "ready",
    });
  });

  test("a live stream's message is never replaced from disk", () => {
    const held = [
      message({
        id: "answer-1",
        status: "streaming",
        content: "streamed so far",
        requestId: "req-1",
      }),
    ];
    const durable = [
      message({ id: "answer-1", content: "checkpointed so far", requestId: "req-1" }),
    ];
    const merged = mergeWorkerTranscriptIncrementally({
      held,
      durable,
      liveMessageIds: new Set(["answer-1"]),
    });
    expect(merged).toEqual(held);
  });

  test("a settled answer adopts a strictly longer durable prefix and keeps its presentation state", () => {
    const held = [
      message({
        id: "answer-1",
        content: "answer so far",
        reasoningContent: "thought one\n",
        toolTimeline: TOOL_TIMELINE,
        outputTokens: 42,
        tokensPerSecond: 11,
      }),
    ];
    const durable = [
      message({
        id: "answer-1",
        content: "answer so far and the missed tail",
        reasoningContent: "thought one\nthought two\n",
        turnPerformance: { rounds: 2 } as unknown as ChatTimelineMessage["turnPerformance"],
      }),
    ];
    const merged = mergeWorkerTranscriptIncrementally({ held, durable });
    expect(merged).toHaveLength(1);
    expect(merged[0]).toMatchObject({
      id: "answer-1",
      content: "answer so far and the missed tail",
      reasoningContent: "thought one\nthought two\n",
      // Local presentation state survives the merge.
      toolTimeline: TOOL_TIMELINE,
      outputTokens: 42,
      tokensPerSecond: 11,
      // Backend-owned metadata this renderer lacked is adopted.
      turnPerformance: { rounds: 2 },
    });
  });

  test("a settled record adopts a tool timeline it lacks entirely", () => {
    const held = [message({ id: "answer-1", content: "the answer" })];
    const durable = [
      message({
        id: "answer-1",
        content: "the answer",
        toolTimeline: TOOL_TIMELINE,
        nativeToolTranscript: [
          { role: "assistant", content: "tool call" },
        ] as unknown as ChatTimelineMessage["nativeToolTranscript"],
      }),
    ];
    const merged = mergeWorkerTranscriptIncrementally({ held, durable });
    expect(merged[0]?.toolTimeline).toBe(TOOL_TIMELINE);
    expect(merged[0]?.nativeToolTranscript).toHaveLength(1);
    // Fields the durable record also lacks stay absent — nothing is invented.
    expect(merged[0]?.outputTokens).toBeUndefined();
  });

  test("divergent durable content never overwrites held prose", () => {
    const held = [message({ id: "answer-1", content: "held prose" })];
    const durable = [message({ id: "answer-1", content: "disk prose" })];
    expect(mergeWorkerTranscriptIncrementally({ held, durable })).toEqual(held);
  });

  test("a durable record shorter than the held one never truncates it", () => {
    const held = [message({ id: "answer-1", content: "held prose plus more" })];
    const durable = [message({ id: "answer-1", content: "held prose" })];
    expect(mergeWorkerTranscriptIncrementally({ held, durable })).toEqual(held);
  });

  test("messages only the backend has are appended (missed updates converge)", () => {
    const held = [message({ id: "objective-1", role: "user", content: "go" })];
    const durable = [
      message({ id: "objective-1", role: "user", content: "go" }),
      message({ id: "answer-1", content: "the answer" }),
      message({ id: "steer-1", role: "user", content: "also this" }),
    ];
    const merged = mergeWorkerTranscriptIncrementally({ held, durable });
    expect(merged.map((entry) => entry.id)).toEqual(["objective-1", "answer-1", "steer-1"]);
  });

  test("a missed Human steer lands before the answer it caused, not after it", () => {
    const held = [
      message({ id: "objective-1", role: "user", content: "go" }),
      message({ id: "answer-1", content: "the answer" }),
    ];
    const durable = [
      message({ id: "objective-1", role: "user", content: "go" }),
      message({ id: "steer-1", role: "user", content: "also this" }),
      message({ id: "answer-1", content: "the answer" }),
    ];
    const merged = mergeWorkerTranscriptIncrementally({ held, durable });
    // Durable order is the chronology: appending the steer at the tail would
    // render it after the answer it caused.
    expect(merged.map((entry) => entry.id)).toEqual(["objective-1", "steer-1", "answer-1"]);
  });

  test("messages only this renderer holds are kept, never deleted", () => {
    const held = [
      message({ id: "answer-1", content: "committed" }),
      message({ id: "segment-2", status: "streaming", content: "rolled live" }),
    ];
    const durable = [message({ id: "answer-1", content: "committed" })];
    const merged = mergeWorkerTranscriptIncrementally({ held, durable });
    expect(merged.map((entry) => entry.id)).toEqual(["answer-1", "segment-2"]);
  });

  test("a recovery placeholder yields to real durable content for the same turn", () => {
    const held = [
      message({
        id: "answer-1",
        content: "recovery placeholder",
        provisionalContent: {
          kind: "toolTimelineDigest",
          version: 1,
          text: "recovery placeholder",
        } as unknown as ChatTimelineMessage["provisionalContent"],
      }),
    ];
    const durable = [message({ id: "answer-1", content: "the real answer" })];
    const merged = mergeWorkerTranscriptIncrementally({ held, durable });
    expect(merged[0]?.content).toBe("the real answer");
  });

  test("a very large reasoning blob survives the merge byte for byte", () => {
    // A worker turn can carry hundreds of thousands of reasoning characters;
    // the merge must never rebuild, truncate or reorder them.
    const largeReasoning = "reasoning chunk ".repeat(20_000);
    expect(largeReasoning.length).toBeGreaterThan(300_000);
    const held = [
      message({
        id: "answer-1",
        content: "answer",
        reasoningContent: largeReasoning,
        toolTimeline: TOOL_TIMELINE,
      }),
    ];
    const durable = [
      message({
        id: "answer-1",
        content: "answer with a committed tail",
        reasoningContent: largeReasoning,
      }),
    ];
    const merged = mergeWorkerTranscriptIncrementally({ held, durable });
    expect(merged[0]?.reasoningContent).toBe(largeReasoning);
    expect(merged[0]?.reasoningContent?.length).toBe(largeReasoning.length);
    expect(merged[0]?.toolTimeline).toBe(TOOL_TIMELINE);
    expect(merged[0]?.content).toBe("answer with a committed tail");
  });

  test("a running tool row adopts the durable terminal status; siblings stay untouched", () => {
    const heldTimeline = {
      schemaVersion: 1,
      host: { messageId: "answer-1", source: "chat" },
      items: [
        {
          kind: "toolGroup",
          id: "group-1",
          title: "Tool work",
          tools: [
            { toolCallId: "t1", toolName: "read", status: "running" },
            { toolCallId: "t2", toolName: "grep", status: "running" },
          ],
        },
      ],
    };
    const durableTimeline = {
      schemaVersion: 1,
      host: { messageId: "answer-1", source: "chat" },
      items: [
        {
          kind: "toolGroup",
          id: "group-1",
          title: "Tool work",
          tools: [
            { toolCallId: "t1", toolName: "read", status: "success", updatedAt: "2026-01-01T00:01:00Z" },
            { toolCallId: "t2", toolName: "grep", status: "running" },
          ],
        },
      ],
    };
    const held = [message({
      id: "answer-1",
      content: "the answer",
      toolTimeline: heldTimeline as unknown as ChatTimelineMessage["toolTimeline"],
    })];
    const durable = [message({
      id: "answer-1",
      content: "the answer",
      toolTimeline: durableTimeline as unknown as ChatTimelineMessage["toolTimeline"],
    })];
    const merged = mergeWorkerTranscriptIncrementally({ held, durable });
    const timeline = merged[0]?.toolTimeline as unknown as typeof heldTimeline;
    const group = timeline.items[0] as unknown as { tools: { toolCallId: string; status: string }[] };
    expect(group.tools[0]).toMatchObject({ toolCallId: "t1", status: "success" });
    expect(group.tools[1]).toMatchObject({ toolCallId: "t2", status: "running" });
  });

  test("a terminal tool row is never regressed by a live durable record", () => {
    const heldTimeline = {
      schemaVersion: 1,
      host: { messageId: "answer-1", source: "chat" },
      items: [
        {
          kind: "toolGroup",
          id: "group-1",
          title: "Tool work",
          tools: [{ toolCallId: "t1", toolName: "read", status: "success" }],
        },
      ],
    };
    const durableTimeline = {
      schemaVersion: 1,
      host: { messageId: "answer-1", source: "chat" },
      items: [
        {
          kind: "toolGroup",
          id: "group-1",
          title: "Tool work",
          tools: [{ toolCallId: "t1", toolName: "read", status: "running" }],
        },
      ],
    };
    const held = [message({
      id: "answer-1",
      content: "the answer",
      toolTimeline: heldTimeline as unknown as ChatTimelineMessage["toolTimeline"],
    })];
    const durable = [message({
      id: "answer-1",
      content: "the answer",
      toolTimeline: durableTimeline as unknown as ChatTimelineMessage["toolTimeline"],
    })];
    const merged = mergeWorkerTranscriptIncrementally({ held, durable });
    expect(merged[0]?.toolTimeline).toBe(heldTimeline);
  });

  test("appended reasoning and progress rows land without replacing the held ones", () => {
    const heldTimeline = {
      schemaVersion: 1,
      host: { messageId: "answer-1", source: "chat" },
      items: [
        { kind: "reasoning", id: "r1", content: "thinking" },
        { kind: "progress", id: "p1", content: "narration" },
      ],
    };
    const durableTimeline = {
      schemaVersion: 1,
      host: { messageId: "answer-1", source: "chat" },
      items: [
        { kind: "reasoning", id: "r1", content: "thinking, continued" },
        { kind: "progress", id: "p1", content: "narration" },
        { kind: "reasoning", id: "r2", content: "second round" },
        { kind: "progress", id: "p2", content: "second narration" },
      ],
    };
    const held = [message({
      id: "answer-1",
      content: "the answer",
      toolTimeline: heldTimeline as unknown as ChatTimelineMessage["toolTimeline"],
    })];
    const durable = [message({
      id: "answer-1",
      content: "the answer",
      toolTimeline: durableTimeline as unknown as ChatTimelineMessage["toolTimeline"],
    })];
    const merged = mergeWorkerTranscriptIncrementally({ held, durable });
    const timeline = merged[0]?.toolTimeline as unknown as typeof durableTimeline;
    expect(timeline.items).toHaveLength(4);
    expect(timeline.items[0]).toMatchObject({ kind: "reasoning", id: "r1", content: "thinking, continued" });
    expect(timeline.items[1]).toMatchObject({ kind: "progress", id: "p1", content: "narration" });
    expect(timeline.items[2]).toMatchObject({ kind: "reasoning", id: "r2" });
    expect(timeline.items[3]).toMatchObject({ kind: "progress", id: "p2" });
  });

  test("an anchor adopts its terminal status without losing the held anchor id", () => {
    const heldTimeline = {
      schemaVersion: 1,
      host: { messageId: "answer-1", source: "chat" },
      items: [
        { kind: "anchor", id: "a1", anchor: { segmentIndex: 0, status: "running", anchorId: "anchor-9" } },
      ],
    };
    const durableTimeline = {
      schemaVersion: 1,
      host: { messageId: "answer-1", source: "chat" },
      items: [
        { kind: "anchor", id: "a1", anchor: { segmentIndex: 0, status: "recorded", anchorId: "anchor-9" } },
      ],
    };
    const held = [message({
      id: "answer-1",
      content: "the answer",
      toolTimeline: heldTimeline as unknown as ChatTimelineMessage["toolTimeline"],
    })];
    const durable = [message({
      id: "answer-1",
      content: "the answer",
      toolTimeline: durableTimeline as unknown as ChatTimelineMessage["toolTimeline"],
    })];
    const merged = mergeWorkerTranscriptIncrementally({ held, durable });
    const timeline = merged[0]?.toolTimeline as unknown as typeof durableTimeline;
    expect((timeline.items[0] as { anchor: { status: string; anchorId?: string } }).anchor)
      .toMatchObject({ status: "recorded", anchorId: "anchor-9" });
  });

  test("a merge with nothing to change returns the held array itself", () => {
    const held = [message({ id: "answer-1", content: "same" })];
    const durable = [message({ id: "answer-1", content: "same" })];
    expect(mergeWorkerTranscriptIncrementally({ held, durable })).toBe(held);
  });

  test("a changed TAIL record is extended in place, never reordered to the front", () => {
    // The two-step delta regression: step 1 delivers m0..m1, step 2 delivers a
    // changed m2. Weaving the subset at the front would render the newest
    // answer ABOVE the messages that caused it. The fixture uses a strict
    // prefix extension — the adoption case the merge actually implements;
    // DIVERGENT settled text is intentionally never overwritten (the
    // "divergent durable content never overwrites held prose" test above).
    const held = [
      message({ id: "m0", role: "user", content: "go" }),
      message({ id: "m1", content: "first answer" }),
      message({ id: "m2", content: "second answer, older copy" }),
    ];
    const durable = [
      message({ id: "m2", content: "second answer, older copy and the committed tail" }),
    ];
    const merged = mergeWorkerTranscriptIncrementally({
      held,
      durable,
      durableIndexes: [2],
      knownIndexes: new Map([["m0", 0], ["m1", 1], ["m2", 2]]),
    });
    expect(merged.map((entry) => entry.id)).toEqual(["m0", "m1", "m2"]);
    expect(merged[2]?.content).toBe("second answer, older copy and the committed tail");
  });

  test("a new record is woven at its durable index between indexed neighbours", () => {
    // The renderer missed m1 entirely; the delta delivers it with index 1.
    const held = [
      message({ id: "m0", role: "user", content: "go" }),
      message({ id: "m2", content: "the answer" }),
    ];
    const durable = [message({ id: "m1", role: "user", content: "also this" })];
    const merged = mergeWorkerTranscriptIncrementally({
      held,
      durable,
      durableIndexes: [1],
      knownIndexes: new Map([["m0", 0], ["m2", 2]]),
    });
    expect(merged.map((entry) => entry.id)).toEqual(["m0", "m1", "m2"]);
  });

  test("a missed Human steer lands before the answer it caused in weave mode too", () => {
    const held = [
      message({ id: "objective-1", role: "user", content: "go" }),
      message({ id: "answer-1", content: "the answer" }),
    ];
    const durable = [message({ id: "steer-1", role: "user", content: "also this" })];
    const merged = mergeWorkerTranscriptIncrementally({
      held,
      durable,
      durableIndexes: [1],
      knownIndexes: new Map([["objective-1", 0], ["answer-1", 2]]),
    });
    expect(merged.map((entry) => entry.id)).toEqual(["objective-1", "steer-1", "answer-1"]);
  });

  test("a delta record with no indexed successor lands after the last indexed held record", () => {
    // The live tail (unknown index) stays at the end; the new durable record
    // slots in before it, after the last record whose index is known.
    const held = [
      message({ id: "m0", role: "user", content: "go" }),
      message({ id: "m1", content: "answer" }),
      message({ id: "segment-live", status: "streaming", content: "live tail" }),
    ];
    const durable = [message({ id: "m2", content: "committed continuation" })];
    const merged = mergeWorkerTranscriptIncrementally({
      held,
      durable,
      durableIndexes: [2],
      knownIndexes: new Map([["m0", 0], ["m1", 1]]),
    });
    expect(merged.map((entry) => entry.id)).toEqual(["m0", "m1", "m2", "segment-live"]);
  });
});
