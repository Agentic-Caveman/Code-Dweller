import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import {
  withoutTrailingEmptyPlaceholder,
  serializeSessionMessages,
  restoreSessionMessage,
  reattachedAssistantMessage,
  sessionModelFrom,
  needsModelChangeGate,
  viewTeardownForOwner,
  updateAssistantMessageForSession,
  requestIdForSession,
  type ChatTimelineMessage,
} from "../src/stores/chatHistoryStore";
import {
  acquireChatExecutionSlot,
  __resetChatExecutionGateForTests,
} from "../src/lib/chatExecutionGate";

/**
 * Chat Run Ownership and Save Integrity — docs/specs/chat-run-ownership-and-save-integrity.md
 *
 * Covers the save-boundary half of §6 step 2 (append-on-send). The ownership
 * refusal in `saveCurrentSession` is exercised through the store itself; this
 * file pins the pure helper that decides what append-on-send is allowed to
 * write, because getting it wrong persists a blank bubble into every
 * transcript and does so silently.
 */

function message(overrides: Partial<ChatTimelineMessage>): ChatTimelineMessage {
  return {
    id: "msg-1",
    role: "assistant",
    content: "",
    reasoningContent: "",
    status: "streaming",
    createdAt: 0,
    answerStarted: false,
    ...overrides,
  } as ChatTimelineMessage;
}

const user = message({ id: "user-1", role: "user", content: "hello", status: "ready" });

describe("append-on-send placeholder stripping", () => {
  test("drops the empty streaming placeholder sendMessage appends", () => {
    const withPlaceholder = [user, message({ id: "assistant-1" })];
    expect(withoutTrailingEmptyPlaceholder(withPlaceholder)).toEqual([user]);
  });

  test("keeps a partially streamed answer — it is worth crash-recovering", () => {
    const partial = [user, message({ id: "assistant-1", content: "partial ans" })];
    expect(withoutTrailingEmptyPlaceholder(partial)).toHaveLength(2);
  });

  test("keeps a placeholder that has only reasoning so far", () => {
    const reasoningOnly = [user, message({ id: "assistant-1", reasoningContent: "thinking" })];
    expect(withoutTrailingEmptyPlaceholder(reasoningOnly)).toHaveLength(2);
  });

  test("keeps an errored assistant message even with no content", () => {
    const errored = [user, message({ id: "assistant-1", error: "provider refused" })];
    expect(withoutTrailingEmptyPlaceholder(errored)).toHaveLength(2);
  });

  test("leaves a completed transcript untouched", () => {
    const done = [user, message({ id: "assistant-1", content: "answer", status: "ready" })];
    expect(withoutTrailingEmptyPlaceholder(done)).toHaveLength(2);
  });

  test("only the trailing message is considered", () => {
    // An empty streaming assistant mid-transcript is a different (pre-existing)
    // condition; stripping it here would silently rewrite history.
    const midway = [user, message({ id: "assistant-1" }), user];
    expect(withoutTrailingEmptyPlaceholder(midway)).toHaveLength(3);
  });

  test("empty and single-message lists are safe", () => {
    expect(withoutTrailingEmptyPlaceholder([])).toEqual([]);
    expect(withoutTrailingEmptyPlaceholder([user])).toEqual([user]);
    expect(withoutTrailingEmptyPlaceholder([message({ id: "a" })])).toEqual([]);
  });
});

describe("reattach shell (§6 step 3)", () => {
  test("carries the run's own message id so the live stream re-binds", () => {
    // streamingMessageStore is keyed by this id and survives navigation; the
    // shell exists only to give those tokens somewhere to render.
    const shell = reattachedAssistantMessage("assistant-live-1");
    expect(shell.id).toBe("assistant-live-1");
    expect(shell.role).toBe("assistant");
    expect(shell.status).toBe("streaming");
  });

  test("carries no content of its own", () => {
    // If it did, reattaching would duplicate whatever the stream store already
    // holds for that id.
    const shell = reattachedAssistantMessage("assistant-live-1");
    expect(shell.content).toBe("");
    expect(shell.reasoningContent).toBe("");
  });

  test("round-trips through the placeholder stripper unchanged in shape", () => {
    // A reattached shell is indistinguishable from the send-time placeholder,
    // so a save taken while reattached must strip it rather than persist it.
    const user = message({ id: "user-1", role: "user", content: "hi", status: "ready" });
    const withShell = [user, reattachedAssistantMessage("assistant-live-1")];
    expect(withoutTrailingEmptyPlaceholder(withShell)).toEqual([user]);
  });
});

describe("session model stamp (§3.6 / §6.1)", () => {
  test("an unstamped session reads as null, not a partial record", () => {
    // Null is what tells the model-change gate there is nothing to invalidate.
    // A partial object here would arm the gate on a fresh session.
    expect(sessionModelFrom({})).toBeNull();
    expect(sessionModelFrom({ modelId: null })).toBeNull();
    // Context max without a model id is not a stamp — it cannot identify what
    // the occupancy belongs to.
    expect(sessionModelFrom({ modelContextMax: 200_000 })).toBeNull();
  });

  test("a stamped session carries the window its occupancy was measured against", () => {
    expect(
      sessionModelFrom({ modelId: "m-x", modelRoute: "local", modelContextMax: 1_000_000 }),
    ).toEqual({ modelId: "m-x", route: "local", contextMax: 1_000_000 });
  });

  test("a stamp with no recorded window still identifies the model", () => {
    // Legacy or partial records must not be silently dropped: knowing the
    // session ran under a different model is actionable even without its max.
    expect(sessionModelFrom({ modelId: "m-x" })).toEqual({
      modelId: "m-x",
      route: null,
      contextMax: null,
    });
  });
});

describe("model-change gate (§6.2)", () => {
  const recorded = { modelId: "model-x" };

  test("fires when a stamped session is sent under a different model", () => {
    expect(needsModelChangeGate(recorded, "model-y", null)).toBe(true);
  });

  test("does not fire on the model that recorded it", () => {
    expect(needsModelChangeGate(recorded, "model-x", null)).toBe(false);
  });

  test("never fires on an unstamped session", () => {
    // Per §6.1 an unstamped session has no accounting to invalidate. Prompting
    // here would train people to dismiss the dialog reflexively.
    expect(needsModelChangeGate(null, "model-y", null)).toBe(false);
  });

  test("does not fire when the model is unknown", () => {
    // Nothing to compare against; the no-model path handles this case.
    expect(needsModelChangeGate(recorded, null, null)).toBe(false);
    expect(needsModelChangeGate(recorded, undefined, null)).toBe(false);
  });

  test("stops firing once the user accepts that model", () => {
    // Otherwise the dialog reappears on every subsequent message.
    expect(needsModelChangeGate(recorded, "model-y", "model-y")).toBe(false);
  });

  test("re-fires when the model changes again after an acceptance", () => {
    // Accepting model-y is not blanket consent to model-z.
    expect(needsModelChangeGate(recorded, "model-z", "model-y")).toBe(true);
  });

  test("autonomous and FAFO skip only the model-change confirmation", () => {
    expect(needsModelChangeGate(recorded, "model-y", null, "autonomous")).toBe(false);
    expect(needsModelChangeGate(recorded, "model-y", null, "fafo")).toBe(false);
    expect(needsModelChangeGate(recorded, "model-y", null, "ask")).toBe(true);
  });
});

describe("per-session execution gate (§6 step 5)", () => {
  test("different sessions do not block each other", async () => {
    __resetChatExecutionGateForTests();
    const releaseA = await acquireChatExecutionSlot("sess-a");

    // Before step 5 this would have blocked until A released.
    let bAcquired = false;
    const bPromise = acquireChatExecutionSlot("sess-b").then((release) => {
      bAcquired = true;
      return release;
    });
    const releaseB = await bPromise;
    expect(bAcquired).toBe(true);

    releaseA();
    releaseB();
  });

  test("the same session still serializes — a transcript is linear", async () => {
    __resetChatExecutionGateForTests();
    const releaseFirst = await acquireChatExecutionSlot("sess-a");

    let secondAcquired = false;
    const secondPromise = acquireChatExecutionSlot("sess-a").then((release) => {
      secondAcquired = true;
      return release;
    });

    await Promise.resolve();
    expect(secondAcquired).toBe(false);

    releaseFirst();
    const releaseSecond = await secondPromise;
    expect(secondAcquired).toBe(true);
    releaseSecond();
  });

  test("unsessioned sends share one lane rather than bypassing the gate", async () => {
    __resetChatExecutionGateForTests();
    const releaseFirst = await acquireChatExecutionSlot(null);
    let secondAcquired = false;
    const secondPromise = acquireChatExecutionSlot(null).then((release) => {
      secondAcquired = true;
      return release;
    });
    await Promise.resolve();
    expect(secondAcquired).toBe(false);
    releaseFirst();
    (await secondPromise)();
  });

  test("a double release does not hand the lane out twice", async () => {
    __resetChatExecutionGateForTests();
    const release = await acquireChatExecutionSlot("sess-a");
    release();
    release();
    // Still acquirable exactly once, and not left permanently held.
    const again = await acquireChatExecutionSlot("sess-a");
    again();
  });
});

describe("foreground generation session ownership", () => {
  test("dispatches the captured owner after the visible session changes", () => {
    const source = readFileSync("src/stores/chatHistoryStore.ts", "utf8");
    const sendStart = source.indexOf("sendMessage: async");
    const sendEnd = source.indexOf("steerActive:", sendStart);
    const sendBody = source.slice(sendStart, sendEnd);

    // A navigation between capture and dispatch must not retarget either
    expect(sendBody).not.toContain("sessionId: get().sessionId ?? undefined");
  });
});

describe("visible-session run controls", () => {
  test("uses the visible session run after navigation", () => {
    expect(
      requestIdForSession(
        "session-a",
        "session-b",
        "request-b",
        { "session-a": { requestId: "request-a" } },
      ),
    ).toBe("request-a");
  });

  test("does not borrow another session's request", () => {
    expect(requestIdForSession("session-a", "session-b", "request-b", {})).toBeNull();
  });

  test("Stop is exact-owner IPC while steer uses the durable Human queue", () => {
    const source = readFileSync("src/stores/chatHistoryStore.ts", "utf8");
    expect(source).toContain("const sessionId = state.sessionId;");
    expect(source).toContain("inferenceCancel(requestId, sessionId)");
    expect(source).toContain("return (await get().queueInput(trimmed");
    expect(source).not.toContain("inferenceSteer(");
    expect(source).not.toContain("useInferenceStreamStore.getState().cancelActive()");
  });

  test("cancel IPC requires the exact session and request pair", () => {
    const source = readFileSync("src/ipc/inference.ts", "utf8");
    expect(source).toContain(
      "export async function inferenceCancel(requestId: string, sessionId: string): Promise<boolean>",
    );
    expect(source).not.toContain("inferenceCancel(requestId: string, sessionId?: string)");
  });

  test("the legacy direct-steer IPC surface is removed", () => {
    const source = readFileSync("src/ipc/inference.ts", "utf8");
    expect(source).not.toContain("inference_steer");
    expect(source).not.toContain("export async function inferenceSteer(");
  });

  test("interrupt waits for the old request before starting its replacement", () => {
    const source = readFileSync("src/stores/chatHistoryStore.ts", "utf8");
    const interruptBody = source.slice(
      source.indexOf("interruptActive: async"),
      source.indexOf("clearMessages: () =>", source.indexOf("interruptActive: async")),
    );
    expect(source).toContain("interruptActive: async (replacementText: string)");
    expect(source).toContain("waitForTerminalRetirement(requestId)");
    expect(source).toContain("await get().sendMessage(replacement)");
    expect(interruptBody).not.toContain("inferenceSteer(");
  });

  test("normal sends gate only the target session runtime", () => {
    const source = readFileSync("src/stores/chatHistoryStore.ts", "utf8");
    expect(source).toContain("foregroundRequestForSession");
    expect(source).not.toContain("if (get().isStreaming) {");
  });

  test("stream authority is session-keyed rather than singleton request state", () => {
    const source = readFileSync("src/stores/inferenceStreamStore.ts", "utf8");
    expect(source).toContain("runsBySession");
    expect(source).not.toContain("activeRequestId: string | null;");
  });
});

describe("view teardown ownership (§6 step 5)", () => {
  test("a run finishing in the visible session tears its view down", () => {
    expect(viewTeardownForOwner("sess-a", "sess-a")).toEqual({
      activeRequestId: null,
      activeAssistantMessageId: null,
      isStreaming: false,
    });
  });

  test("a run finishing elsewhere leaves the visible session alone", () => {
    // Otherwise finishing A stops B's spinner while B is still generating.
    expect(viewTeardownForOwner("sess-b", "sess-a")).toEqual({});
  });

  test("an unowned run (incognito) still tears down", () => {
    expect(viewTeardownForOwner("sess-a", null)).toEqual({
      activeRequestId: null,
      activeAssistantMessageId: null,
      isStreaming: false,
    });
  });
});

describe("detached transcript ownership", () => {
  test("updates a hidden session transcript without touching the visible session", () => {
    const hiddenAssistant = message({ id: "assistant-a", content: "old tool history" });
    const visibleAssistant = message({ id: "assistant-b", content: "session B" });
    const patch = updateAssistantMessageForSession(
      {
        sessionId: "session-b",
        messages: [visibleAssistant],
        detachedMessages: { "session-a": [hiddenAssistant] },
      },
      "session-a",
      "assistant-a",
      (entry) => ({ ...entry, content: "preserved tool history" }),
    );

    expect(patch.messages).toEqual([visibleAssistant]);
    expect(patch.detachedMessages?.["session-a"]?.[0].content).toBe("preserved tool history");
  });
});

describe("restore normalizes a persisted streaming status", () => {
  // Belt-and-braces for the case the stripper does not cover: a partially
  // streamed answer persisted mid-flight must not reload as a live stream.
  test("streaming becomes ready on load", () => {
    const restored = restoreSessionMessage(
      message({ id: "assistant-1", content: "partial" }),
    );
    expect(restored.status).toBe("ready");
  });
});

describe("active-turn crash checkpoints", () => {
  test("a partial stream is durable but reloads as interrupted", () => {
    const partial = message({
      id: "assistant-partial",
      content: "half an answer",
      reasoningContent: "checked the workspace",
    });
    const [serialized] = serializeSessionMessages([partial]);

    expect(serialized.content).toBe("half an answer");
    expect(serialized.reasoningContent).toBe("checked the workspace");
    expect(serialized.status).toBe("stopped");
    expect(restoreSessionMessage(serialized).status).toBe("stopped");
  });

  test("the send path throttles tokens and checkpoints tool boundaries", () => {
    const source = readFileSync("src/stores/chatHistoryStore.ts", "utf8");
    const sendStart = source.indexOf("sendMessage: async");
    const sendBody = source.slice(sendStart, source.indexOf("steerActive:", sendStart));

    expect(sendBody).toContain("scheduleCrashCheckpoint?.()");
    expect(sendBody).toContain("checkpointMessage(state)?.toolTimeline");
    expect(sendBody).toContain("ACTIVE_TURN_CHECKPOINT_MS");
    expect(sendBody).toContain("await finishCrashCheckpoint?.()");
  });
});
