import { afterEach, describe, expect, test, beforeEach } from "bun:test";
import {
  finalAssistantContent,
  notifyStreamingMessage,
  useStreamingMessageStore,
} from "../src/stores/streamingMessageStore";
import { createSpokenSentinelRouter, type SpokenSentinelSink } from "../src/lib/spokenSentinel";
import { resetToolTimelineAssemblerState } from "../src/stores/toolTimelineStore";

import {
  chatHistoryStoreForSessionId,
  resetChatHistoryRegistryForTests,
} from "../src/stores/chatHistoryStore";

const MESSAGE_ID = "assistant-recovery-1";
let hostStore: ReturnType<typeof chatHistoryStoreForSessionId> | null = null;

afterEach(() => {
  resetChatHistoryRegistryForTests();
  hostStore = null;
});

function snapshot() {
  return useStreamingMessageStore.getState().getStreamSnapshot(MESSAGE_ID)!;
}

function modelFacing() {
  return useStreamingMessageStore.getState().modelFacingContent(MESSAGE_ID);
}

describe("mid-stream recovery reset (committed-boundary semantics)", () => {
  beforeEach(() => {
    useStreamingMessageStore.getState().clearStream();
    useStreamingMessageStore.getState().startStream(MESSAGE_ID);
  });

  test("pass-1 committed prose survives; abandoned pass-2 suffix disappears; regenerated answer is fully visible", () => {
    // Pass 1: the model streams pre-tool prose, then a tool round commits it.
    notifyStreamingMessage(MESSAGE_ID, "I'll inspect that.", "need to inspect the file");
    const committedProse = snapshot().content;
    const committedProseFlushed = useStreamingMessageStore
      .getState()
      .commitProgressFlush(MESSAGE_ID);
    expect(committedProseFlushed).toBe("I'll inspect that.");
    expect(snapshot().flushedContentLength).toBe(committedProse.length);

    // Pass 2: partial prose + reasoning stream, then the transport dies.
    notifyStreamingMessage(
      MESSAGE_ID,
      `${committedProse}Now checking the partial answer`,
      `${snapshot().reasoningContent}checking the truncated part\n`,
    );
    expect(snapshot().content.length).toBeGreaterThan(snapshot().flushedContentLength);

    // Recovery reset: rewind ONLY the uncommitted suffix to the watermark.
    useStreamingMessageStore.getState().resetToCommittedBoundary(MESSAGE_ID);

    // Pass-1 timeline progress stays intact and the watermark is untouched.
    expect(snapshot().content).toBe("I'll inspect that.");
    expect(snapshot().flushedContentLength).toBe(committedProse.length);
    expect(modelFacing()).toBe("");
    // Abandoned pass-2 partial reasoning disappears from current-pass state;
    // the reasoning watermark behaves like the content watermark.
    expect(snapshot().reasoningContent).toBe("need to inspect the file");
    expect(snapshot().flushedReasoningLength).toBe("need to inspect the file".length);

    // Regenerated pass 2 streams the full answer: nothing clipped.
    const regenerated = "Recovered answer in full";
    notifyStreamingMessage(MESSAGE_ID, `${snapshot().content}${regenerated}`);
    expect(modelFacing()).toBe(regenerated);

    // Final persisted assistant message: model-facing slice wins on a flushed
    // stream, and it contains the ENTIRE regenerated answer.
    const streamSnapshot = snapshot();
    const finalContent = finalAssistantContent(
      useStreamingMessageStore.getState().modelFacingContent(MESSAGE_ID),
      streamSnapshot.flushedContentLength > 0,
      // Even a stale run-content accumulator must not leak old partials in.
      "Now checking the partial answer",
    );
    expect(finalContent).toBe(regenerated);
  });

  test("reasoning progress behavior after reset matches the content watermark", () => {
    notifyStreamingMessage(MESSAGE_ID, "pass one prose", "need to run the check\n");
    useStreamingMessageStore.getState().commitProgressFlush(MESSAGE_ID);
    const committedReasoning = snapshot().reasoningContent;

    notifyStreamingMessage(
      MESSAGE_ID,
      `${snapshot().content}partial`,
      `${committedReasoning}abandoned reasoning line\n`,
    );
    useStreamingMessageStore.getState().resetToCommittedBoundary(MESSAGE_ID);
    expect(snapshot().reasoningContent).toBe(committedReasoning);

    // Regenerated reasoning streams and progress-flush semantics are intact.
    notifyStreamingMessage(
      MESSAGE_ID,
      `${snapshot().content}regenerated`,
      `${committedReasoning}run the regenerated check.\n`,
    );
    // Nothing consumes reasoning as it streams any more, so the regenerated
    // segment is still uncommitted: the watermark moves at the round boundary,
    // and only there.
    expect(snapshot().flushedReasoningLength).toBe(committedReasoning.length);
    useStreamingMessageStore.getState().commitProgressFlush(MESSAGE_ID);
    expect(snapshot().flushedReasoningLength).toBe(snapshot().reasoningContent.length);
  });

  test("reset with no committed flush rewinds the whole abandoned stream", () => {
    notifyStreamingMessage(MESSAGE_ID, "abandoned partial answer", "abandoned reasoning");
    useStreamingMessageStore.getState().resetToCommittedBoundary(MESSAGE_ID);
    expect(snapshot().content).toBe("");
    expect(snapshot().reasoningContent).toBe("");
    expect(modelFacing()).toBe("");

    notifyStreamingMessage(MESSAGE_ID, "regenerated without any flush");
    expect(modelFacing()).toBe("regenerated without any flush");
    // Nothing was flushed, so the run-content fallback is the whole answer.
    expect(finalAssistantContent(modelFacing(), false, modelFacing())).toBe(
      "regenerated without any flush",
    );
  });

  test("reset is a no-op without a stream record and twice-applied is idempotent", () => {
    useStreamingMessageStore.getState().resetToCommittedBoundary("missing-message");
    notifyStreamingMessage(MESSAGE_ID, "prose", "reasoning");
    useStreamingMessageStore.getState().commitProgressFlush(MESSAGE_ID);
    notifyStreamingMessage(MESSAGE_ID, `${snapshot().content}partial`);
    useStreamingMessageStore.getState().resetToCommittedBoundary(MESSAGE_ID);
    const afterFirst = snapshot();
    useStreamingMessageStore.getState().resetToCommittedBoundary(MESSAGE_ID);
    expect(snapshot()).toEqual(afterFirst);
  });
});

describe("spoken sentinel router reset (abandoned-pass speech is discarded)", () => {
  function makeSink() {
    const calls: string[] = [];
    const sink: SpokenSentinelSink = {
      onVisible: (text) => calls.push(`visible:${text}`),
      onSpokenStart: () => calls.push("start"),
      onSpokenDelta: (text) => calls.push(`spoken:${text}`),
      onSpokenEnd: () => calls.push("end"),
    };
    return { calls, sink };
  }

  test("abandoned spoken block and buffer are discarded without emitting; regenerated pass starts clean", () => {
    const { calls, sink } = makeSink();
    const router = createSpokenSentinelRouter(sink);

    // Abandoned pass opened a spoken block and queued fragments.
    router.push("⟦SPOKEN⟧abandoned speech that must never play");
    expect(calls).toEqual(["start", "spoken:abandoned speech that must never play"]);

    calls.length = 0;
    router.reset();
    expect(router.sawSpokenBlock()).toBe(false);

    // Regenerated pass: plain visible prose, no phantom speech stream. Pushes
    // surface per push (no cross-push coalescing in the router).
    router.push("Recovered answer ");
    router.push("continues here");
    expect(calls).toEqual(["visible:Recovered answer ", "visible:continues here"]);
  });

  test("reset mid-marker does not leak a partial open marker into the new pass", () => {
    const { calls, sink } = makeSink();
    const router = createSpokenSentinelRouter(sink);
    // A trailing partial open marker is held in the buffer when the pass dies.
    router.push("⟦SPOK");
    router.reset();

    router.push("⟦SPOKEN⟧fresh speech⟦/SPOKEN⟧after text");
    expect(calls).toEqual(["start", "spoken:fresh speech", "end", "visible:after text"]);
  });
});

describe("reasoning is written where it is read, and rewinds with its round", () => {
  const HOST_ID = "assistant-recovery-timeline-1";

  function timelineItems(): { kind: string; id: string; content?: string }[] {
    const message = hostStore
      ?.getState()
      .messages.find((entry) => entry.id === HOST_ID);
    return (message?.toolTimeline?.items ?? []) as {
      kind: string;
      id: string;
      content?: string;
    }[];
  }

  function reasoningContents(): string[] {
    return timelineItems()
      .filter((item) => item.kind === "reasoning")
      .map((item) => item.content ?? "");
  }

  function hostSnapshot() {
    return useStreamingMessageStore.getState().getStreamSnapshot(HOST_ID)!;
  }

  beforeEach(() => {
    useStreamingMessageStore.getState().clearStream();
    resetToolTimelineAssemblerState();
    hostStore = chatHistoryStoreForSessionId(HOST_ID);
    hostStore.setState({
      messages: [
        { id: HOST_ID, role: "assistant", content: "", status: "streaming", createdAt: 1 },
      ],
    });
    useStreamingMessageStore.getState().startStream(HOST_ID);
  });

  test("the row appears as the thinking streams, and grows in place", () => {
    notifyStreamingMessage(HOST_ID, "", "I need to inspect the file");
    expect(reasoningContents()).toEqual(["I need to inspect the file"]);
    const rowId = timelineItems()[0].id;

    notifyStreamingMessage(HOST_ID, "", "I need to inspect the file before editing it.");
    expect(reasoningContents()).toEqual(["I need to inspect the file before editing it."]);
    // Grown, not replaced: the thinking never moves once it is on screen.
    expect(timelineItems()).toHaveLength(1);
    expect(timelineItems()[0].id).toBe(rowId);
  });

  test("an abandoned pass's row shortens back with the round, leaving no trace", () => {
    notifyStreamingMessage(HOST_ID, "", "I need to inspect the file before editing it.\n");
    useStreamingMessageStore.getState().commitProgressFlush(HOST_ID);
    const committedReasoning = hostSnapshot().reasoningContent;

    // Pass 2 streams into a fresh round, then its transport dies.
    notifyStreamingMessage(
      HOST_ID,
      `${hostSnapshot().content}partial pass two`,
      `${committedReasoning}Running the check on the truncated file now.\n`,
    );
    expect(reasoningContents()).toEqual([
      "I need to inspect the file before editing it.",
      "Running the check on the truncated file now.",
    ]);

    useStreamingMessageStore.getState().resetToCommittedBoundary(HOST_ID);

    // The round rewound to empty, so its row went with it — no ledger of
    // inserted ids, no retraction pass. The completed round is untouched.
    expect(hostSnapshot().reasoningContent).toBe(committedReasoning);
    expect(reasoningContents()).toEqual(["I need to inspect the file before editing it."]);
  });

  test("thinking repeated verbatim by the abandoned pass cannot delete the round that kept it", () => {
    notifyStreamingMessage(HOST_ID, "", "Check the test results.\n");
    useStreamingMessageStore.getState().commitProgressFlush(HOST_ID);
    const committedId = timelineItems().find((item) => item.kind === "reasoning")?.id;
    expect(committedId).toBeTruthy();

    notifyStreamingMessage(
      HOST_ID,
      `${hostSnapshot().content}partial`,
      `${hostSnapshot().reasoningContent}Check the test results.\n`,
    );
    // Identical text, but a different round and so a different row.
    expect(reasoningContents()).toEqual(["Check the test results.", "Check the test results."]);

    useStreamingMessageStore.getState().resetToCommittedBoundary(HOST_ID);
    expect(reasoningContents()).toEqual(["Check the test results."]);
    expect(timelineItems().find((item) => item.kind === "reasoning")?.id).toBe(committedId);
  });
});
