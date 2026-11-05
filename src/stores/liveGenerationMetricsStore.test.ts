import { beforeEach, describe, expect, test } from "bun:test";
import { metricsForSession, useLiveGenerationMetricsStore } from "./liveGenerationMetricsStore";

beforeEach(() => {
  useLiveGenerationMetricsStore.setState({ bySession: {}, unscopedByMessage: {} });
});

describe("session-owned live generation metrics", () => {
  test("keeps simultaneous session readouts independent", () => {
    const store = useLiveGenerationMetricsStore.getState();
    store.start("session-a", "message-a", 10);
    store.start("session-b", "message-b", 20);
    store.publish("session-a", "message-a", { outputTokens: 7 });

    const state = useLiveGenerationMetricsStore.getState();
    expect(metricsForSession(state, "session-a", "message-a")?.outputTokens).toBe(7);
    expect(metricsForSession(state, "session-b", "message-b")?.outputTokens).toBe(0);
  });

  test("a late clear cannot retire a newer run in the same session", () => {
    const store = useLiveGenerationMetricsStore.getState();
    store.start("session-a", "message-old", 10);
    store.start("session-a", "message-new", 20);
    store.clear("session-a", "message-old");

    expect(metricsForSession(useLiveGenerationMetricsStore.getState(), "session-a", "message-new")?.messageId)
      .toBe("message-new");
  });
});
