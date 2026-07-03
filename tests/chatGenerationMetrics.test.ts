import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import {
  createGenerationMetricsTracker,
  formatGenerationDuration,
} from "../src/lib/chatGenerationMetrics";
import {
  restoreSessionMessage,
  serializeSessionMessages,
  type ChatTimelineMessage,
} from "../src/stores/chatHistoryStore";

describe("createGenerationMetricsTracker", () => {
  test("counts assistant content-token events toward throughput", () => {
    const tracker = createGenerationMetricsTracker(1_000);

    tracker.recordToken({ kind: "content" });
    tracker.recordToken({});

    expect(tracker.complete(3_000)).toEqual({
      generationElapsedMs: 2_000,
      outputTokens: 2,
      tokensPerSecond: 1,
    });
  });

  test("does not count reasoning or tool-call events", () => {
    const tracker = createGenerationMetricsTracker(1_000);

    tracker.recordToken({ kind: "reasoning" });
    tracker.recordToken({ kind: "toolCall" });

    expect(tracker.complete(3_000)).toEqual({
      generationElapsedMs: 2_000,
      outputTokens: 0,
    });
  });

  test("omits throughput when duration is zero", () => {
    const tracker = createGenerationMetricsTracker(1_000);
    tracker.recordToken({ kind: "content" });

    expect(tracker.complete(1_000)).toEqual({
      generationElapsedMs: 0,
      outputTokens: 1,
    });
  });

  test("omits throughput when output-token count is zero", () => {
    const tracker = createGenerationMetricsTracker(1_000);

    expect(tracker.complete(2_000)).toEqual({
      generationElapsedMs: 1_000,
      outputTokens: 0,
    });
  });
});

describe("formatGenerationDuration", () => {
  test("floors duration to whole seconds", () => {
    expect(formatGenerationDuration(999)).toBe("0s");
    expect(formatGenerationDuration(12_999)).toBe("12s");
    expect(formatGenerationDuration(62_500)).toBe("1m 2s");
  });
});

describe("chat generation metrics persistence", () => {
  test("metrics survive session serialization and restore", () => {
    const message = {
      id: "assistant-metrics",
      role: "assistant",
      content: "Measured response",
      status: "ready",
      createdAt: 1_000,
      generationElapsedMs: 2_500,
      outputTokens: 5,
      tokensPerSecond: 2,
    } satisfies ChatTimelineMessage & {
      generationElapsedMs: number;
      outputTokens: number;
      tokensPerSecond: number;
    };

    const [serialized] = serializeSessionMessages([message]);
    const restored = restoreSessionMessage(
      JSON.parse(JSON.stringify(serialized)) as ChatTimelineMessage,
    ) as ChatTimelineMessage & {
      generationElapsedMs?: number;
      outputTokens?: number;
      tokensPerSecond?: number;
    };

    expect(restored.generationElapsedMs).toBe(2_500);
    expect(restored.outputTokens).toBe(5);
    expect(restored.tokensPerSecond).toBe(2);
  });

  test("chat history records ordered token events and commits completed metrics", () => {
    const source = readFileSync(
      new URL("../src/stores/chatHistoryStore.ts", import.meta.url),
      "utf8",
    );
    const trackerCreation = source.indexOf(
      "const generationMetricsTracker = createGenerationMetricsTracker(Date.now());",
    );
    const streamStart = source.indexOf(".startStream(payloadMessages");
    const orderedCallback = source.indexOf("submitOrdered(requestId, payload.seq");
    const tokenRecord = source.indexOf("generationMetricsTracker.recordToken(payload);");
    const completion = source.indexOf(
      "const generationMetrics = generationMetricsTracker.complete(Date.now());",
      streamStart,
    );
    const durableCompletion = source.indexOf('status: stopped ? "stopped" : "ready"', completion);

    expect(trackerCreation).toBeGreaterThan(-1);
    expect(trackerCreation).toBeLessThan(streamStart);
    expect(tokenRecord).toBeGreaterThan(orderedCallback);
    expect(completion).toBeGreaterThan(streamStart);
    expect(completion).toBeLessThan(durableCompletion);
    expect(source.match(/\.\.\.generationMetrics/g)?.length).toBe(2);
  });

  test("completed and stopped assistant metrics render between body and actions", () => {
    const source = readFileSync(new URL("../src/App.tsx", import.meta.url), "utf8");
    const responseBody = source.indexOf(
      '<StreamingAwareMarkdown content={liveContent} streaming={message.status === "streaming"} />',
    );
    const metrics = source.indexOf('data-chat-turn-metrics="true"');
    const actions = source.indexOf("data-chat-copy-button");

    expect(metrics).toBeGreaterThan(responseBody);
    expect(metrics).toBeLessThan(actions);
    expect(source).toContain(
      '(message.status === "ready" || message.status === "stopped")',
    );
    expect(source).toContain("formatGenerationDuration(message.generationElapsedMs)");
    expect(source).toContain("message.tokensPerSecond.toFixed(1)");
    expect(source).toContain("tok/s");
  });
});
