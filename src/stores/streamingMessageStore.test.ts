import { beforeEach, describe, expect, test } from "bun:test";
import { notifyStreamingMessage, useStreamingMessageStore } from "./streamingMessageStore";

/**
 * These pin the contract that lets the token path skip the store write: reads go
 * through the record, so the mirror only has to be right when someone looks.
 * If a component ever subscribes to this store with a selector, these are the
 * tests that should be revisited -- the mirror would become render state.
 */

// rAF is the flush boundary under test, so drive it by hand rather than waiting.
let frames: Array<() => void> = [];

beforeEach(() => {
  frames = [];
  globalThis.requestAnimationFrame = ((callback: FrameRequestCallback) => {
    frames.push(() => callback(0));
    return frames.length;
  }) as typeof globalThis.requestAnimationFrame;
  globalThis.cancelAnimationFrame = (() => {}) as typeof globalThis.cancelAnimationFrame;
  useStreamingMessageStore.getState().clearStream();
});

function runFrames(): void {
  const pending = frames;
  frames = [];
  for (const frame of pending) frame();
}

describe("streaming token path", () => {
  test("record reads are exact per token, without a store write per token", () => {
    const store = useStreamingMessageStore.getState();
    store.startStream("m1");

    notifyStreamingMessage("m1", "one");
    notifyStreamingMessage("m1", "one two");
    notifyStreamingMessage("m1", "one two three");

    // Every consumer reads through the record, and it is current immediately.
    expect(store.getStreamSnapshot("m1")?.content).toBe("one two three");
    expect(store.modelFacingContent("m1")).toBe("one two three");

    // Three tokens coalesce into a single pending frame, not three store writes.
    expect(frames.length).toBe(1);

    runFrames();
    expect(useStreamingMessageStore.getState().content).toBe("one two three");
  });

  test("stopStream syncs the mirror even with no frame left to run", () => {
    const store = useStreamingMessageStore.getState();
    store.startStream("m2");
    notifyStreamingMessage("m2", "final answer", "some reasoning");

    frames = []; // drop the pending frame: the terminal sync must not depend on it
    store.stopStream("m2");

    const state = useStreamingMessageStore.getState();
    expect(state.content).toBe("final answer");
    expect(state.reasoningContent).toBe("some reasoning");
    expect(state.status).toBe("stopped");
  });

  test("commitProgressFlush moves the watermark without waiting for a frame", () => {
    const store = useStreamingMessageStore.getState();
    store.startStream("m3");
    notifyStreamingMessage("m3", "pre-tool prose");

    expect(store.commitProgressFlush("m3")).toBe("pre-tool prose");
    // Watermarked content is timeline narration and must leave the model-facing slice.
    expect(store.modelFacingContent("m3")).toBe("");
    expect(useStreamingMessageStore.getState().flushedContentLength).toBe("pre-tool prose".length);
  });
});
