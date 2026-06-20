import { describe, expect, test } from "bun:test";
import {
  getStreamingMessageProvider,
  notifyStreamingMessage,
  useStreamingMessageStore,
} from "../src/stores/streamingMessageStore";

describe("streamingMessageStore provider", () => {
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
});
