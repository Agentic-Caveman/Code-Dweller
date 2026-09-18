import { describe, expect, test } from "bun:test";
import {
  getStreamingMessageProvider,
  notifyStreamingMessage,
  useStreamingMessageStore,
} from "../src/stores/streamingMessageStore";

function installAnimationFrameHarness() {
  const target = globalThis as typeof globalThis & {
    requestAnimationFrame?: (callback: FrameRequestCallback) => number;
    cancelAnimationFrame?: (handle: number) => void;
  };
  const originalRequest = target.requestAnimationFrame;
  const originalCancel = target.cancelAnimationFrame;
  let callback: FrameRequestCallback | null = null;
  let scheduled = 0;
  let cancelled = 0;

  target.requestAnimationFrame = (next) => {
    callback = next;
    scheduled += 1;
    return scheduled;
  };
  target.cancelAnimationFrame = () => {
    callback = null;
    cancelled += 1;
  };

  return {
    get scheduled() {
      return scheduled;
    },
    get cancelled() {
      return cancelled;
    },
    flush() {
      const next = callback;
      callback = null;
      next?.(performance.now());
    },
    restore() {
      if (originalRequest) target.requestAnimationFrame = originalRequest;
      else delete target.requestAnimationFrame;
      if (originalCancel) target.cancelAnimationFrame = originalCancel;
      else delete target.cancelAnimationFrame;
    },
  };
}

describe("streamingMessageStore provider", () => {
  test("coalesces visual updates to one animation-frame flush", () => {
    const frames = installAnimationFrameHarness();
    const store = useStreamingMessageStore.getState();
    store.clearStream();
    store.startStream("assistant-raf");
    const provider = getStreamingMessageProvider("assistant-raf");
    let notifications = 0;
    const unsubscribe = provider.subscribe(() => {
      notifications += 1;
    });

    notifyStreamingMessage("assistant-raf", "Hel");
    notifyStreamingMessage("assistant-raf", "Hello");

    expect(frames.scheduled).toBe(1);
    expect(store.modelFacingContent()).toBe("Hello");
    expect(provider.getContent()).toBe("");
    expect(notifications).toBe(0);

    frames.flush();

    expect(provider.getContent()).toBe("Hello");
    expect(provider.getTailChunks()).toEqual([
      expect.objectContaining({ text: "Hello", enter: true }),
    ]);
    expect(notifications).toBe(1);

    unsubscribe();
    store.clearStream();
    frames.restore();
  });

  test("stopStream flushes pending visual content before completion", () => {
    const frames = installAnimationFrameHarness();
    const store = useStreamingMessageStore.getState();
    store.clearStream();
    store.startStream("assistant-stop");
    const provider = getStreamingMessageProvider("assistant-stop");
    let notifications = 0;
    const unsubscribe = provider.subscribe(() => {
      notifications += 1;
    });

    notifyStreamingMessage("assistant-stop", "final pending text");
    expect(provider.getContent()).toBe("");

    store.stopStream();

    expect(provider.getContent()).toBe("final pending text");
    expect(notifications).toBe(1);
    expect(frames.cancelled).toBe(1);

    unsubscribe();
    store.clearStream();
    frames.restore();
  });

  test("bounds retained tail chunks across many frames", () => {
    const frames = installAnimationFrameHarness();
    const store = useStreamingMessageStore.getState();
    store.clearStream();
    store.startStream("assistant-bounded");
    const provider = getStreamingMessageProvider("assistant-bounded");
    let content = "";

    for (let index = 0; index < 24; index += 1) {
      content += String(index % 10);
      notifyStreamingMessage("assistant-bounded", content);
      frames.flush();
    }

    expect(provider.getContent()).toBe(content);
    expect(provider.getTailChunks().length).toBeLessThanOrEqual(9);
    expect(provider.getTailChunks().map((chunk) => chunk.text).join("")).toBe(content);

    store.clearStream();
    frames.restore();
  });

  test("notifies only subscribers for the active streaming message", () => {
    const store = useStreamingMessageStore.getState();
    store.clearStream();
    store.startStream("assistant-1");

    const activeProvider = getStreamingMessageProvider("assistant-1");
    const otherProvider = getStreamingMessageProvider("assistant-2");
    let activeNotifications = 0;
    let otherNotifications = 0;
    const unsubscribeActive = activeProvider.subscribe(() => {
      activeNotifications += 1;
    });
    const unsubscribeOther = otherProvider.subscribe(() => {
      otherNotifications += 1;
    });

    notifyStreamingMessage("assistant-2", "wrong message");
    notifyStreamingMessage("assistant-1", "hello");

    expect(activeProvider.getContent()).toBe("hello");
    expect(activeProvider.getSnapshot()).toBe("hello");
    expect(activeNotifications).toBe(1);
    expect(otherNotifications).toBe(0);

    unsubscribeActive();
    unsubscribeOther();
    store.clearStream();
  });

  test("keeps each message stream when another session starts streaming", () => {
    const store = useStreamingMessageStore.getState();
    store.clearStream();
    store.startStream("assistant-session-a");
    store.appendContent("history from session A");

    store.startStream("assistant-session-b");
    store.appendContent("live answer from session B");

    expect(getStreamingMessageProvider("assistant-session-a").getContent()).toBe("history from session A");
    expect(getStreamingMessageProvider("assistant-session-b").getContent()).toBe("live answer from session B");

    store.clearStream();
  });

  test("provider exposes only unflushed content after a progress flush", () => {
    const store = useStreamingMessageStore.getState();
    store.clearStream();
    store.startStream("assistant-1");
    const provider = getStreamingMessageProvider("assistant-1");

    store.appendContent("Let me inspect the files first.");
    expect(store.commitProgressFlush()).toBe("Let me inspect the files first.");

    expect(provider.getContent()).toBe("");
    expect(provider.getSnapshot()).toBe("");

    store.appendContent("The answer is ready.");
    expect(provider.getContent()).toBe("The answer is ready.");
    expect(provider.getSnapshot()).toBe("The answer is ready.");

    store.clearStream();
  });

  test("preserves visible narration when reasoning content is also streaming", () => {
    const store = useStreamingMessageStore.getState();
    store.clearStream();
    store.startStream("assistant-reasoning-visible");
    const provider = getStreamingMessageProvider("assistant-reasoning-visible");

    store.appendReasoning("private chain of thought");
    store.appendContent("I am checking the manifest now.");

    expect(provider.getContent()).toBe("I am checking the manifest now.");
    expect(provider.getReasoningContent()).toBe("private chain of thought");
    expect(provider.getContent()).not.toContain("private chain of thought");

    store.clearStream();
  });
});
