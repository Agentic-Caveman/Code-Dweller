import { describe, expect, test } from "bun:test";
import {
  shouldKeepFullToolTranscriptForRoute,
  toModelHistory,
  type ChatTimelineMessage,
} from "./chatHistoryStore";

/** A past assistant turn as §6.4 captured it: the provider-native pairs that
 *  were actually sent, with the Responses API's opaque reasoning blob riding on
 *  the assistant message exactly as the tool loop stamped it. */
function capturedTurn(): ChatTimelineMessage {
  return {
    id: "assistant-1",
    role: "assistant",
    content: "Here is what I found.",
    status: "ready",
    createdAt: 0,
    nativeToolTranscript: [
      {
        role: "assistant",
        content: "",
        tool_calls: [{ id: "call-1" }],
        responses_reasoning_items: [
          { type: "reasoning", id: "rs_abc", encrypted_content: "opaque-state" },
        ],
      },
      { role: "tool", tool_call_id: "call-1", content: "out" },
    ],
  } as unknown as ChatTimelineMessage;
}

describe("verbatim transcript replay", () => {
  test("a session already on disk replays its tool work without its reasoning blobs", () => {
    const history = toModelHistory([capturedTurn()], false, { keepFullToolTranscript: true });

    // The blob is only valid inside the response chain that produced it. Sent
    // on a later turn, the Codex backend answers 400
    // `invalid_encrypted_content` and the whole turn fails — so the strip has
    // to happen on the way out of history, not only at capture, or every
    // session written before the capture fix stays broken.
    expect(JSON.stringify(history)).not.toContain("rs_abc");
    expect(JSON.stringify(history)).not.toContain("responses_reasoning_items");

    // Everything the verbatim replay exists for survives: the call, its result,
    // the pairing between them, and the visible answer as the trailing message.
    expect(history).toHaveLength(3);
    expect((history[0] as { tool_calls?: { id: string }[] }).tool_calls?.[0].id).toBe("call-1");
    expect((history[1] as { tool_call_id?: string }).tool_call_id).toBe("call-1");
    expect(history[2]).toEqual({ role: "assistant", content: "Here is what I found." });
  });

  test("the replay budget is measured against what is actually sent", () => {
    // A turn whose only bulk is stripped state must not be charged for it —
    // otherwise the budget demotes turns to their index to make room for bytes
    // that never leave the machine.
    const fat = capturedTurn();
    (fat.nativeToolTranscript as { responses_reasoning_items?: unknown[] }[])[0]
      .responses_reasoning_items = [
      { type: "reasoning", id: "rs_abc", encrypted_content: "x".repeat(500_000) },
    ];

    const history = toModelHistory([fat], false, { keepFullToolTranscript: true });

    expect(history).toHaveLength(3);
    expect(JSON.stringify(history)).not.toContain("rs_abc");
  });
});

describe("the verbatim replay gate", () => {
  test("a frontier model uses the same Frontier preference over either access path", () => {
    expect(shouldKeepFullToolTranscriptForRoute("frontier", false, false)).toBe(false);
    expect(shouldKeepFullToolTranscriptForRoute("subscription", false, false)).toBe(false);
    expect(shouldKeepFullToolTranscriptForRoute("frontier", false, true)).toBe(true);
    expect(shouldKeepFullToolTranscriptForRoute("subscription", false, true)).toBe(true);
  });

  test("local still answers to the preference alone", () => {
    expect(shouldKeepFullToolTranscriptForRoute("local", false, true)).toBe(false);
    expect(shouldKeepFullToolTranscriptForRoute("local", true, false)).toBe(true);
    expect(shouldKeepFullToolTranscriptForRoute(null, false, true)).toBe(false);
  });
});
