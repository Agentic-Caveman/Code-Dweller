import { describe, expect, test } from "bun:test";
import {
  toModelHistory,
  toolEvidenceBlock,
  shouldKeepFullToolTranscriptForRoute,
  type ChatTimelineMessage,
} from "../src/stores/chatHistoryStore";
import type { ToolCall } from "../src/lib/toolTimeline";

/**
 * Tool evidence in model history.
 *
 * `toModelHistory` used to emit `{role, content}` and nothing else, so a turn's
 * tool calls and their results were visible to the user in the timeline but
 * absent from the very next request. The model then re-derived its conclusions
 * from its own prose alone; finding no evidence for claims it had made from real
 * tool output, it would state that it must have fabricated them, then reverse
 * itself as soon as the user pasted the proof back in. These tests pin the
 * replay, because the failure is silent — the payload is well-formed either way.
 */

function call(overrides: Partial<ToolCall>): ToolCall {
  return {
    toolCallId: "call-1",
    toolName: "read_file",
    status: "success",
    target: { summary: "read a file" },
    correlation: {},
    ...overrides,
  } as ToolCall;
}

function assistant(overrides: Partial<ChatTimelineMessage>): ChatTimelineMessage {
  return {
    id: "assistant-1",
    role: "assistant",
    content: "",
    reasoningContent: "",
    status: "ready",
    createdAt: 0,
    answerStarted: true,
    ...overrides,
  } as ChatTimelineMessage;
}

function withTools(tools: ToolCall[]): Partial<ChatTimelineMessage> {
  return {
    toolTimeline: { items: [{ kind: "toolGroup", id: "group-1", title: "Work", tools }] },
  } as Partial<ChatTimelineMessage>;
}

describe("toolEvidenceBlock", () => {
  test("returns null when the turn ran no tools", () => {
    expect(toolEvidenceBlock(assistant({ content: "hello" }))).toBeNull();
  });

  test("records the toolCallId, a short tag, tool name, status, target and result", () => {
    const block = toolEvidenceBlock(
      assistant(
        withTools([
          call({
            toolCallId: "call-abc123",
            toolName: "search_files",
            target: { summary: "search", query: "repeatPenalty" },
            output: { matchCount: 3, text: "generation-config.json" },
          }),
        ]),
      ),
    )!;
    // Addressable: the toolCallId must appear verbatim so read_tool_output
    // can resolve it, and a short display tag fronts it for citations.
    expect(block).toContain("call-abc123");
    expect(block).toMatch(/\bt1\b/);
    expect(block).toContain("search_files");
    expect(block).toContain("[success]");
    expect(block).toContain("repeatPenalty");
    expect(block).toContain("3 matches");
    expect(block).toContain("generation-config.json");
  });

  test("carries failures in full and their error text rather than dropping them", () => {
    const block = toolEvidenceBlock(
      assistant(withTools([call({ status: "failed", error: "missing_read_target" })])),
    )!;
    expect(block).toContain("[failed]");
    expect(block).toContain("missing_read_target");
  });

  test("states that a pruned output was not retained instead of implying none", () => {
    const block = toolEvidenceBlock(
      assistant(withTools([call({ detailPruned: true })])),
    )!;
    expect(block).toContain("not retained");
  });

  test("mentions read_tool_output so the model knows how to recover a full body", () => {
    const block = toolEvidenceBlock(
      assistant(withTools([call({ output: { text: "ok" } })])),
    )!;
    expect(block).toContain("read_tool_output");
  });

  test("compresses non-recent successful calls to an index line, but keeps recent ones full", () => {
    const many = Array.from({ length: 20 }, (_, index) =>
      call({
        toolCallId: `call-${index}`,
        toolName: `tool_${index}`,
        output: { text: `distinctive-output-${index}` },
      }),
    );
    const block = toolEvidenceBlock(assistant(withTools(many)))!;
    // Header counts are exact and never trimmed.
    expect(block).toContain("20 operations");
    // Every call's toolCallId and tag survive — the index line is never dropped.
    for (let index = 0; index < 20; index += 1) {
      expect(block).toContain(`call-${index}`);
    }
    // An old, non-recent, non-failed call is compressed: its result text is gone.
    expect(block).not.toContain("distinctive-output-0");
    // The most recent call keeps its full result text.
    expect(block).toContain("distinctive-output-19");
  });

  test("on an oversized turn, trims from the middle and never touches the tail or the counts", () => {
    const huge = Array.from({ length: 400 }, (_, index) =>
      call({
        toolCallId: `call-${index}`,
        toolName: `tool_${index}`,
        target: { summary: `target number ${index} with some extra padding text to grow line length` },
      }),
    );
    const block = toolEvidenceBlock(assistant(withTools(huge)))!;
    // Counts survive intact regardless of the cut.
    expect(block).toContain("400 operations");
    // The gap is named in-band.
    expect(block).toMatch(/omitted from the middle/);
    // The tail (most recent work) is never cut: the very last call's line survives.
    expect(block).toContain("call-399");
    // Something from the middle was in fact omitted (block is bounded).
    expect(block.length).toBeLessThan(10_000);
  });

  test("distinct-target count reflects unique targets, not raw call count", () => {
    const block = toolEvidenceBlock(
      assistant(
        withTools([
          call({ toolCallId: "a", target: { path: "src/x.ts" } }),
          call({ toolCallId: "b", target: { path: "src/x.ts" } }),
          call({ toolCallId: "c", target: { path: "src/y.ts" } }),
        ]),
      ),
    )!;
    expect(block).toContain("3 operations");
    expect(block).toContain("2 distinct target");
  });

  test("is deterministic, so a frozen turn keeps a byte-identical prefix", () => {
    const message = assistant(withTools([call({ output: { text: "ok" } })]));
    expect(toolEvidenceBlock(message)).toBe(toolEvidenceBlock(message));
  });
});

describe("toModelHistory", () => {
  test("appends the evidence to an assistant turn that also answered", () => {
    const history = toModelHistory([
      assistant({ content: "I read the config.", ...withTools([call({ toolName: "read_file" })]) }),
    ]);
    expect(history).toHaveLength(1);
    expect(history[0]!.content).toContain("I read the config.");
    expect(history[0]!.content).toContain("read_file");
  });

  test("keeps an errored turn that ran tools, replacing the exception with a note", () => {
    const history = toModelHistory([
      assistant({
        status: "error",
        content: "send subscription responses request: error sending request",
        error: "error sending request",
        ...withTools([call({ toolName: "git_diff" })]),
      }),
    ]);
    expect(history).toHaveLength(1);
    expect(history[0]!.content).toContain("failed before committing an answer");
    expect(history[0]!.content).toContain("git_diff");
    // The exception must not read as assistant prose.
    expect(history[0]!.content).not.toContain("send subscription responses request");
  });

  test("still drops an errored turn that ran no tools", () => {
    const history = toModelHistory([assistant({ status: "error", content: "boom" })]);
    expect(history).toHaveLength(0);
  });

  test("still drops an empty assistant turn with no tool activity", () => {
    expect(toModelHistory([assistant({ content: "" })])).toHaveLength(0);
  });

  test("leaves user messages untouched", () => {
    const history = toModelHistory([
      assistant({ id: "u", role: "user", content: "why?", status: "ready" }),
    ]);
    expect(history[0]!.content).toBe("why?");
  });
});

/**
 * §6.4 "Keep full tool transcript".
 *
 * Two controls, not one dial: the tier sets how often synthesis runs, this
 * sets what the transcript carries. The failure this guards against is subtle
 * in the same way the original one was — history is well-formed under either
 * representation, so nothing looks wrong when the wrong one is emitted.
 */
function verbatimPair(id: string, output: string) {
  return [
    { role: "assistant", content: "", tool_calls: [{ id, type: "function", function: { name: "read_file", arguments: "{}" } }] },
    { role: "tool", tool_call_id: id, content: output },
  ];
}

describe("full tool transcript replay (§6.4)", () => {
  // "Frontier" is the provider, not the payment method: an API key and a
  // subscription reach the same models and both replay the full transcript.
  // This used to except subscription, so one model behaved differently
  // depending on how it was paid for — captured, then ignored unless the user
  // happened to have the checkbox on.
  test("frontier routes force full transcript replay however they are paid for", () => {
    expect(shouldKeepFullToolTranscriptForRoute("frontier", false)).toBe(true);
    expect(shouldKeepFullToolTranscriptForRoute("subscription", false)).toBe(true);
    expect(shouldKeepFullToolTranscriptForRoute("local", false)).toBe(false);
    expect(shouldKeepFullToolTranscriptForRoute("local", true)).toBe(true);
  });

  const turn = assistant({
    content: "The template matched.",
    nativeToolTranscript: verbatimPair("call-1", "the full recorded body"),
    ...withTools([call({ toolCallId: "call-1", toolName: "read_file" })]),
  } as Partial<ChatTimelineMessage>);

  test("unchecked keeps the compact index and never emits native pairs", () => {
    const history = toModelHistory([turn]);
    expect(history).toHaveLength(1);
    expect(history[0]!.role).toBe("assistant");
    expect(history[0]!.content).toContain("Tool evidence index");
    expect(history.some((message) => message.role === "tool")).toBe(false);
    // Unchecked is a change of representation, never a discard: the address
    // is still there and still resolvable.
    expect(history[0]!.content).toContain("call-1");
  });

  test("checked replays the exact native pairs in order, answer last", () => {
    const history = toModelHistory([turn], false, { keepFullToolTranscript: true });
    expect(history.map((message) => message.role)).toEqual(["assistant", "tool", "assistant"]);
    expect(history[1]!.tool_call_id).toBe("call-1");
    expect(history[1]!.content).toBe("the full recorded body");
    expect(history[2]!.content).toBe("The template matched.");
    // The verbatim path carries the results themselves, so the compacted
    // index must not be stapled on as well.
    expect(String(history[2]!.content)).not.toContain("Tool evidence index");
  });

  test("checked falls back to the index for turns captured before it was on", () => {
    // Forward-only: an older turn has no captured record, and one is never
    // reconstructed from the rendered timeline.
    const older = assistant({ id: "older", content: "earlier answer", ...withTools([call({ toolCallId: "call-0" })]) });
    const history = toModelHistory([older, turn], false, { keepFullToolTranscript: true });
    expect(history[0]!.content).toContain("Tool evidence index");
    expect(history.map((message) => message.role)).toEqual(["assistant", "assistant", "tool", "assistant"]);
  });

  test("a turn pushed out of the active-context budget says so in-band", () => {
    const huge = (id: string) => assistant({
      id,
      content: `answer ${id}`,
      nativeToolTranscript: verbatimPair(id, "x".repeat(200_000)),
      ...withTools([call({ toolCallId: id })]),
    } as Partial<ChatTimelineMessage>);
    const history = toModelHistory([huge("call-a"), huge("call-b")], false, {
      keepFullToolTranscript: true,
    });
    // Budget is spent newest-first, so the recent turn stays verbatim and the
    // older one degrades — and the degradation is stated, not inferred from a
    // shorter record.
    expect(history[0]!.content).toContain("no longer fits active context");
    expect(history[0]!.content).toContain("read_tool_output");
    expect(history.filter((message) => message.role === "tool")).toHaveLength(1);
    expect(history.at(-1)!.content).toBe("answer call-b");
  });

  test("an errored verbatim turn still replays its evidence", () => {
    const history = toModelHistory(
      [
        assistant({
          status: "error",
          content: "transport died",
          error: "error sending request",
          nativeToolTranscript: verbatimPair("call-9", "recorded before the failure"),
          ...withTools([call({ toolCallId: "call-9" })]),
        } as Partial<ChatTimelineMessage>),
      ],
      false,
      { keepFullToolTranscript: true },
    );
    expect(history[1]!.content).toBe("recorded before the failure");
    expect(String(history[2]!.content)).toContain("failed before committing an answer");
    expect(String(history[2]!.content)).not.toContain("transport died");
  });
});
