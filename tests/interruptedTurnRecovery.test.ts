// ---------------------------------------------------------------------------
// Interrupted-turn recovery placeholder (handoff item 4).
//
// The digest written for a turn that executed tools but committed no answer is
// RECOVERY TEXT, not prose the assistant said. These tests pin the two halves
// that make that true in practice:
//
//   - a genuinely abandoned turn KEEPS the placeholder, and
//   - a turn that resumes (same durable message + same request) reconciles it,
//     whether the resume arrives as tokens, a settled answer, a new tool row,
//     or the answer starting.
//
// They also pin the refusal cases, which are where a "helpful" heuristic would
// do damage: a wrong message id, a different request, similar-looking prose,
// and repeated lifecycle events must all leave the record exactly as it was.
// ---------------------------------------------------------------------------

import { afterEach, beforeEach, describe, expect, test } from "bun:test";
import type { ExecutionEvent } from "../src/ipc/executionStream";
import {
  chatHistoryStoreForSessionId,
  reconcileProvisionalContent,
  resetChatHistoryRegistryForTests,
  restoreSessionMessage,
  resolveSameIdProvisionalConflict,
  serializeSessionMessages,
  toModelHistory,
  toolTimelineDigest,
  type ChatTimelineMessage,
  type ProvisionalContent,
} from "../src/stores/chatHistoryStore";
import {
  ingestExecutionEvent,
  resetToolTimelineAssemblerState,
} from "../src/stores/toolTimelineStore";
import { findToolCall, type ToolCall, type ToolTimeline } from "../src/lib/toolTimeline";

const HOST_ID = "assistant-a1";
const REQUEST_ID = "chat-req-a1";
const SESSION_ID = "recovery-session";

/** A tool row as the timeline really stores it. */
function tool(id: string, name = "run_command"): ToolCall {
  return {
    toolCallId: id,
    toolName: name,
    status: "success",
    target: { summary: `Ran ${name}` },
    correlation: { toolCallId: id, requestId: REQUEST_ID, hostMessageId: HOST_ID },
  };
}

function timeline(items: ToolTimeline["items"]): ToolTimeline {
  return { schemaVersion: 1, host: { messageId: HOST_ID, source: "chat", requestId: REQUEST_ID }, items };
}

/** One tool group holding three real calls: the layout row count (1) and the
 *  operation count (3) are different numbers, and the digest must report the
 *  second one. */
function threeCallTimeline(): ToolTimeline {
  return timeline([
    {
      kind: "toolGroup",
      id: "group-1",
      title: "Ran 3 commands",
      tools: [tool("call-1"), tool("call-2", "read_file"), tool("call-3", "edit_file")],
    },
  ]);
}

function marker(text: string, requestId: string | undefined = REQUEST_ID): ProvisionalContent {
  return { kind: "toolTimelineDigest", version: 1, text, requestId };
}

function assistant(overrides: Partial<ChatTimelineMessage> = {}): ChatTimelineMessage {
  return {
    id: HOST_ID,
    role: "assistant",
    content: "",
    status: "streaming",
    requestId: REQUEST_ID,
    createdAt: 0,
    ...overrides,
  } as ChatTimelineMessage;
}

const DIGEST_PATTERN = /^\[This turn executed \d+ tool operations? but its final answer was never committed \(interrupted or empty\)\. Consult the tool timeline before assuming no work happened\.\]$/;

describe("the interruption digest counts operations, not layout rows", () => {
  test("one group holding three calls reports three operations", () => {
    const text = toolTimelineDigest(assistant({ toolTimeline: threeCallTimeline() }));
    expect(text).toContain("executed 3 tool operations");
    expect(text).toMatch(DIGEST_PATTERN);
  });

  test("a single call stays singular", () => {
    const text = toolTimelineDigest(assistant({
      toolTimeline: timeline([{ kind: "toolGroup", id: "g", title: "Tool work", tools: [tool("only")] }]),
    }));
    expect(text).toContain("executed 1 tool operation but");
  });
});

describe("durable serialization decides when a placeholder exists", () => {
  test("an interrupted streaming tool-backed turn is checkpointed WITH its marker", () => {
    const live = assistant({ toolTimeline: threeCallTimeline() });
    const [saved] = serializeSessionMessages([live]);

    // A mid-stream checkpoint is only loadable after its renderer is gone, so
    // it is persisted as interrupted — with recovery text standing in for the
    // answer it never committed, and the marker that makes that explicit.
    expect(saved.status).toBe("stopped");
    expect(saved.content).toBe(toolTimelineDigest(live));
    expect(saved.provisionalContent).toEqual(marker(toolTimelineDigest(live)));
    expect(saved.requestId).toBe(REQUEST_ID);
  });

  test("a ready empty render segment is a finished bubble, never an interruption", () => {
    const rolled = assistant({ status: "ready", toolTimeline: threeCallTimeline() });
    const [saved] = serializeSessionMessages([rolled]);

    expect(saved.content).toBe("");
    expect(saved.provisionalContent).toBeUndefined();
  });

  test("real prose is never replaced or marked", () => {
    const answered = assistant({ content: "The build is fixed.", toolTimeline: threeCallTimeline() });
    const [saved] = serializeSessionMessages([
      answered,
      { ...answered, provisionalContent: marker("stale text that is not this content") } as ChatTimelineMessage,
    ]);

    expect(saved.content).toBe("The build is fixed.");
    expect(saved.provisionalContent).toBeUndefined();
  });

  test("an abandoned stopped turn keeps the exact marker it was written with", () => {
    const original = "This text was synthesized with a smaller timeline than the turn now holds.";
    const abandoned = assistant({
      status: "stopped",
      content: original,
      toolTimeline: threeCallTimeline(),
      provisionalContent: marker(original),
    });
    const [saved] = serializeSessionMessages([abandoned]);

    // The turn never resumed, so its recovery text is all the evidence of work
    // that exists. Recomputing the digest from a timeline that grew afterwards
    // would leave the content and the marker disagreeing.
    expect(saved.content).toBe(original);
    expect(saved.provisionalContent).toEqual(marker(original));
  });

  test("an empty turn with no tool evidence is not given recovery text", () => {
    const [saved] = serializeSessionMessages([assistant()]);
    expect(saved.content).toBe("");
    expect(saved.provisionalContent).toBeUndefined();
  });
});

describe("A1 checkpoint -> A2 continuation -> final answer", () => {
  test("the resumed turn reconciles the placeholder and the reload shows the answer", () => {
    // A1 ran tools and was checkpointed mid-stream: recovery text on disk.
    const checkpointed = assistant({ toolTimeline: threeCallTimeline() });
    const [persistedA1] = serializeSessionMessages([checkpointed]);
    expect(persistedA1.provisionalContent).toBeDefined();

    // A crash and a reload: the placeholder is restored, with its exact
    // request identity intact.
    const restoredA1 = restoreSessionMessage(persistedA1);
    expect(restoredA1.content).toBe(persistedA1.content);
    expect(restoredA1.provisionalContent).toEqual(marker(persistedA1.content));
    expect(restoredA1.requestId).toBe(REQUEST_ID);

    // The same durable turn resumes and more work lands on the same host row.
    const withSecondRound = timeline([
      ...threeCallTimeline().items,
      { kind: "toolGroup", id: "group-2", title: "Tool work", tools: [tool("call-4")] },
    ]);
    const resumed = reconcileProvisionalContent(
      { ...restoredA1, toolTimeline: withSecondRound },
      { messageId: HOST_ID, requestId: REQUEST_ID },
    );
    expect(resumed.provisionalContent).toBeUndefined();
    expect(resumed.content).toBe("");
    expect(resumed.toolTimeline?.items).toHaveLength(2);

    // A2 is the continuation segment the steer rolled into.
    const a2: ChatTimelineMessage = {
      id: "assistant-a2",
      role: "assistant",
      content: "",
      status: "streaming",
      requestId: REQUEST_ID,
      createdAt: 1,
    } as ChatTimelineMessage;

    // The final answer commits on the same durable turn.
    const finalAnswer = "I fixed the parser and the suite passes.";
    const settled = reconcileProvisionalContent(
      { ...resumed, content: finalAnswer, status: "ready" },
      { messageId: HOST_ID, requestId: REQUEST_ID },
    );
    const a2Settled = reconcileProvisionalContent(
      { ...a2, content: "Following up on the steer." },
      { messageId: a2.id, requestId: REQUEST_ID },
    );

    const [savedA1, savedA2] = serializeSessionMessages([settled, a2Settled]);
    expect(savedA1.content).toBe(finalAnswer);
    expect(savedA1.provisionalContent).toBeUndefined();
    expect(savedA2.provisionalContent).toBeUndefined();

    // Reload: the answer and the whole timeline come back — never the sentence
    // that claimed the turn died.
    const reloaded = [savedA1, savedA2].map(restoreSessionMessage);
    expect(reloaded[0].content).toBe(finalAnswer);
    expect(reloaded[0].provisionalContent).toBeUndefined();
    expect(reloaded[0].toolTimeline?.items).toHaveLength(2);
    expect(JSON.stringify(reloaded)).not.toContain("final answer was never committed");
  });

  test("a genuinely abandoned turn still shows the digest after a reload", () => {
    const [persisted] = serializeSessionMessages([assistant({ toolTimeline: threeCallTimeline() })]);
    const reloaded = restoreSessionMessage(persisted);

    expect(reloaded.content).toBe(persisted.content);
    expect(reloaded.provisionalContent?.kind).toBe("toolTimelineDigest");
    expect(reloaded.provisionalContent?.requestId).toBe(REQUEST_ID);
  });
});

describe("legacy digests are recognized exactly, and nothing else is", () => {
  function stoppedWithContent(content: string, items: ToolTimeline["items"] = threeCallTimeline().items) {
    return assistant({ status: "stopped", content, toolTimeline: timeline(items) });
  }

  test("the current wording is recognized from the record's own evidence", () => {
    const record = stoppedWithContent(toolTimelineDigest(assistant({ toolTimeline: threeCallTimeline() })));
    const restored = restoreSessionMessage(record);
    expect(restored.provisionalContent).toEqual(marker(record.content));
  });

  test("the older task_board_status wording is recognized too", () => {
    // Written before the task board was removed: the count this store could
    // have produced then was the GROUP count, not the call count.
    const legacy = "[This turn executed 1 tool operation but its final answer was never committed (interrupted or empty). Consult the tool timeline or task_board_status before assuming no work happened.]";
    const restored = restoreSessionMessage(stoppedWithContent(legacy));
    expect(restored.provisionalContent?.kind).toBe("toolTimelineDigest");
    expect(restored.provisionalContent?.text).toBe(legacy);
  });

  test("a count the record's own evidence could not have produced is left alone", () => {
    const wrongCount = "[This turn executed 99 tool operations but its final answer was never committed (interrupted or empty). Consult the tool timeline before assuming no work happened.]";
    expect(restoreSessionMessage(stoppedWithContent(wrongCount)).provisionalContent).toBeUndefined();
  });

  test("prose that merely resembles the digest is left untouched", () => {
    const similar = [
      "Earlier in this session I said: [This turn executed 3 tool operations but its final answer was never committed (interrupted or empty). Consult the tool timeline before assuming no work happened.] — that was the recovery notice.",
      "I checked 3 operations after my last answer; nothing to report.",
    ];
    for (const content of similar) {
      expect(restoreSessionMessage(stoppedWithContent(content)).provisionalContent).toBeUndefined();
    }
  });

  test("the exact digest is only recognized on a stopped, tool-backed assistant turn", () => {
    const text = toolTimelineDigest(assistant({ toolTimeline: threeCallTimeline() }));
    // A READY record carrying the sentence is not the interrupted shape the
    // serializer ever produced.
    expect(restoreSessionMessage(stoppedWithContent(text, [])).provisionalContent).toBeUndefined();
    expect(
      restoreSessionMessage(
        assistant({ role: "user", status: "stopped", content: text, toolTimeline: threeCallTimeline() }),
      ).provisionalContent,
    ).toBeUndefined();
    expect(
      restoreSessionMessage(assistant({ status: "ready", content: text, toolTimeline: threeCallTimeline() }))
        .provisionalContent,
    ).toBeUndefined();
  });

  test("a marker whose text is not the content is rejected, not trusted", () => {
    const lying = assistant({
      status: "stopped",
      content: "A real answer that happens to be here.",
      toolTimeline: threeCallTimeline(),
      provisionalContent: marker("something else entirely"),
    });
    const restored = restoreSessionMessage(lying);
    expect(restored.provisionalContent).toBeUndefined();
    expect(restored.content).toBe("A real answer that happens to be here.");
  });

  test("a marker whose request contradicts the record is rejected", () => {
    const text = toolTimelineDigest(assistant({ toolTimeline: threeCallTimeline() }));
    const restored = restoreSessionMessage(
      assistant({ status: "stopped", content: text, toolTimeline: threeCallTimeline(), provisionalContent: marker(text, "some-other-request") }),
    );
    expect(restored.provisionalContent).toBeUndefined();
  });
});

describe("reconciliation requires exact identity", () => {
  const placeholder = assistant({
    status: "stopped",
    content: "placeholder",
    toolTimeline: threeCallTimeline(),
    provisionalContent: marker("placeholder"),
  });

  test("a different message id is a no-op", () => {
    const result = reconcileProvisionalContent(placeholder, { messageId: "assistant-somewhere-else" }, "new prose");
    expect(result).toBe(placeholder);
    expect(result.provisionalContent).toBeDefined();
    expect(result.content).toBe("placeholder");
  });

  test("a different known request is a no-op", () => {
    const result = reconcileProvisionalContent(
      placeholder,
      { messageId: HOST_ID, requestId: "chat-req-other" },
      "new prose",
    );
    expect(result).toBe(placeholder);
    expect(result.provisionalContent).toBeDefined();
  });

  test("real content clears only the marker and keeps the prose", () => {
    const result = reconcileProvisionalContent(placeholder, { messageId: HOST_ID, requestId: REQUEST_ID }, "the real answer");
    expect(result.provisionalContent).toBeUndefined();
    expect(result.content).toBe("the real answer");
    expect(result.toolTimeline).toBe(placeholder.toolTimeline);
  });

  test("a stale marker with no new content returns to the empty base", () => {
    const result = reconcileProvisionalContent(placeholder, { messageId: HOST_ID, requestId: REQUEST_ID });
    expect(result.provisionalContent).toBeUndefined();
    expect(result.content).toBe("");
  });

  test("an ordinary turn is never touched", () => {
    const ordinary = assistant({ status: "ready", content: "Just an answer." });
    const result = reconcileProvisionalContent(ordinary, { messageId: HOST_ID, requestId: REQUEST_ID }, "changed");
    expect(result).toBe(ordinary);
  });
});

describe("a compaction continuation is a real resume", () => {
  let chatStore: ReturnType<typeof chatHistoryStoreForSessionId>;

  beforeEach(() => {
    resetChatHistoryRegistryForTests();
    chatStore = chatHistoryStoreForSessionId(SESSION_ID);
  });

  afterEach(() => resetChatHistoryRegistryForTests());

  test("the continuation replaces the placeholder with its own text", () => {
    const digest = "placeholder text";
    chatStore.setState({
      sessionId: SESSION_ID,
      messages: [assistant({
        status: "stopped",
        content: digest,
        toolTimeline: threeCallTimeline(),
        provisionalContent: marker(digest),
      })],
    });

    const final = chatStore.getState().appendCompactContinuation(HOST_ID, "Summary of the work so far.");
    const updated = chatStore.getState().messages[0];

    // The placeholder is not the start of the continuation: it is replaced, not
    // prefixed, because it was never this turn's answer.
    expect(final).toBe("Summary of the work so far.");
    expect(updated.content).toBe("Summary of the work so far.");
    expect(updated.provisionalContent).toBeUndefined();
    expect(updated.status).toBe("ready");
  });

  test("an ordinary answer keeps its compaction behaviour", () => {
    chatStore.setState({
      sessionId: SESSION_ID,
      messages: [assistant({ status: "ready", content: "The answer so far." })],
    });

    const final = chatStore.getState().appendCompactContinuation(HOST_ID, " More detail.");
    expect(final).toBe("The answer so far. More detail.");
  });
});

describe("same-id authority conflicts are decided by content", () => {
  const placeholder = assistant({
    status: "stopped",
    content: "placeholder",
    toolTimeline: threeCallTimeline(),
    provisionalContent: marker("placeholder"),
  });
  const answered = assistant({ status: "ready", content: "The committed answer." });

  test("a local placeholder loses to authoritative same-id content", () => {
    expect(resolveSameIdProvisionalConflict(placeholder, answered)).toBe(answered);
  });

  test("real local prose wins over a disk placeholder", () => {
    expect(resolveSameIdProvisionalConflict(answered, placeholder)).toBe(answered);
  });

  test("a legacy disk placeholder is recognized too", () => {
    const legacyOnDisk = assistant({
      status: "stopped",
      content: toolTimelineDigest(assistant({ toolTimeline: threeCallTimeline() })),
      toolTimeline: threeCallTimeline(),
    });
    expect(resolveSameIdProvisionalConflict(answered, legacyOnDisk)).toBe(answered);
  });

  test("two records that are both real leave the decision to the caller", () => {
    expect(resolveSameIdProvisionalConflict(answered, { ...answered, content: "Different answer." })).toBeNull();
  });

  test("different ids are never reconciled against each other", () => {
    expect(resolveSameIdProvisionalConflict(placeholder, { ...answered, id: "assistant-other" })).toBeNull();
  });
});

describe("model history does not synthesize recovery text", () => {
  test("an empty continued segment keeps its tool evidence and claims no interruption", () => {
    const segment = assistant({ status: "ready", toolTimeline: threeCallTimeline() });
    const history = toModelHistory([segment]);

    expect(history).toHaveLength(1);
    const content = String((history[0] as { content: string }).content);
    expect(content).toContain("Tool evidence index");
    expect(content).not.toContain("final answer was never committed");
  });

  test("a turn that committed prose still replays exactly that prose", () => {
    const history = toModelHistory([assistant({ status: "ready", content: "Done.", toolTimeline: threeCallTimeline() })]);
    expect(String((history[0] as { content: string }).content)).toContain("Done.");
  });
});

describe("live execution events", () => {
  let chatStore: ReturnType<typeof chatHistoryStoreForSessionId>;

  const digest = "placeholder text";
  function interruptedHost(): ChatTimelineMessage {
    return assistant({
      status: "stopped",
      content: digest,
      toolTimeline: timeline([
        { kind: "toolGroup", id: "group-1", title: "Tool work", tools: [tool("call-1")] },
      ]),
      provisionalContent: marker(digest),
    });
  }

  function started(callId: string, requestId = REQUEST_ID): ExecutionEvent {
    return {
      type: "toolCallStarted",
      toolCallId: callId,
      toolName: "run_command",
      status: "running",
      hostMessageId: HOST_ID,
      hostRequestId: requestId,
      sessionId: SESSION_ID,
      targetView: { summary: "Ran run_command" },
      timestamp: "2026-09-25T10:00:00Z",
    };
  }

  function executed(callId: string, requestId = REQUEST_ID): ExecutionEvent {
    return {
      type: "toolExecuted",
      toolCallId: callId,
      toolName: "run_command",
      ok: true,
      status: "success",
      hostMessageId: HOST_ID,
      hostRequestId: requestId,
      sessionId: SESSION_ID,
      targetView: { summary: "Ran run_command" },
      timestamp: "2026-09-25T10:00:02Z",
    };
  }

  function answerStarted(requestId = REQUEST_ID): ExecutionEvent {
    return {
      type: "runStatusChanged",
      hostMessageId: HOST_ID,
      requestId,
      sessionId: SESSION_ID,
      payload: { status: "answer_started", requestId },
    };
  }

  function host(): ChatTimelineMessage | undefined {
    return chatStore.getState().messages.find((message) => message.id === HOST_ID);
  }

  beforeEach(() => {
    resetChatHistoryRegistryForTests();
    resetToolTimelineAssemblerState();
    chatStore = chatHistoryStoreForSessionId(SESSION_ID);
    chatStore.setState({
      sessionId: SESSION_ID,
      messages: [interruptedHost()],
      activeRequestId: REQUEST_ID,
      interactionMode: "caveman",
    });
  });

  afterEach(() => resetChatHistoryRegistryForTests());

  test("a genuinely new row for the same host turn reconciles the placeholder", () => {
    ingestExecutionEvent(started("call-2"));

    expect(host()?.provisionalContent).toBeUndefined();
    expect(host()?.content).toBe("");
    expect(findToolCall(host()!.toolTimeline!, "call-2")).toBeDefined();
  });

  test("a resolution event for a row that already exists never counts as a resume", () => {
    // The interrupted turn already carries call-1; its resolution arriving
    // again is an echo of work that stopped, not a continuation.
    ingestExecutionEvent(executed("call-1"));
    expect(host()?.provisionalContent).toEqual(marker(digest));
    expect(host()?.content).toBe(digest);

    // Repeating it is a pure no-op — no timeline churn, no reconciliation.
    const settled = JSON.stringify(host());
    ingestExecutionEvent(executed("call-1"));
    expect(JSON.stringify(host())).toBe(settled);
  });

  test("a tool row for a different request does not reconcile this turn", () => {
    ingestExecutionEvent(started("call-2", "chat-req-other"));
    // The row is recorded on the host bubble, but the identity check refuses
    // the reconciliation: this is not the interrupted turn's own request.
    expect(findToolCall(host()!.toolTimeline!, "call-2")).toBeDefined();
    expect(host()?.provisionalContent).toEqual(marker(digest));
    expect(host()?.content).toBe(digest);
  });

  test("answer_started for the same turn reconciles once, and its echo does not", () => {
    ingestExecutionEvent(answerStarted());
    expect(host()?.answerStarted).toBe(true);
    expect(host()?.provisionalContent).toBeUndefined();
    expect(host()?.content).toBe("");

    // Put the placeholder back and replay the lifecycle event: `answerStarted`
    // is already true, so the duplicate is refused before any reconciliation.
    // A lifecycle echo can never resurrect or clear a marker.
    chatStore.setState({
      messages: [{ ...host()!, content: digest, provisionalContent: marker(digest) }],
    });
    ingestExecutionEvent(answerStarted());
    expect(host()?.provisionalContent).toEqual(marker(digest));
  });
});
