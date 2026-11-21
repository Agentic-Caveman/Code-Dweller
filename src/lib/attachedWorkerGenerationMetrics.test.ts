import { beforeEach, describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { createAttachedWorkerGenerationMetrics } from "./attachedWorkerGenerationMetrics";
import { metricsForSession, useLiveGenerationMetricsStore } from "../stores/liveGenerationMetricsStore";

const read = (session: string, message: string) =>
  metricsForSession(useLiveGenerationMetricsStore.getState(), session, message);

beforeEach(() => {
  useLiveGenerationMetricsStore.setState({ bySession: {}, unscopedByMessage: {} });
});

describe("attached delegated worker live metrics", () => {
  test("the real SubagentChatSurface connects the bridge to the attached stream lifecycle", () => {
    // Prevent a repeat of the original regression: the tracker and its tests
    // existed, but only Main was wired to it.
    const app = readFileSync(new URL("../App.tsx", import.meta.url), "utf8");
    const worker = app.split("function SubagentChatSurface(")[1]?.split("function SessionWorkspaceLayout(")[0] ?? "";
    expect(worker).toContain("createAttachedWorkerGenerationMetrics(");
    expect(worker).toContain("attachedMetrics?.token(payload)");
    expect(worker).toContain("attachedMetrics?.roll(");
    expect(worker).toContain("attachedMetrics?.finish()");
    expect(worker).toContain("stopMetrics();");
  });

  test("a worker's own session starts a ticking live readout with previously streamed output", () => {
    const metrics = createAttachedWorkerGenerationMetrics("worker-a", "answer-a", 1_000, "12345678", "1234");
    expect(read("worker-a", "answer-a")).toMatchObject({
      startedAt: 1_000,
      messageId: "answer-a",
      outputTokens: 3,
    });
    expect(metrics.finish(4_000).generationElapsedMs).toBe(3_000);
    metrics.dispose();
    expect(read("worker-a", "answer-a")).toBeNull();
  });

  test("workers publish independently and only time decoded model chunks", () => {
    const a = createAttachedWorkerGenerationMetrics("worker-a", "answer-a", 1_000);
    const b = createAttachedWorkerGenerationMetrics("worker-b", "answer-b", 1_000);
    a.token({ requestId: "request-a", token: "1234", kind: "reasoning", step: 0 }, 2_000);
    a.token({ requestId: "request-a", token: "5678", kind: "content", step: 0 }, 3_000);
    expect(read("worker-a", "answer-a")?.outputTokens).toBe(1);
    expect(a.finish(5_000)).toMatchObject({ outputTokens: 2, tokensPerSecond: 2 });
    expect(read("worker-b", "answer-b")?.outputTokens).toBe(0);
    a.timings({ predictedN: 80, predictedMs: 1_000 });
    expect(read("worker-a", "answer-a")?.tokensPerSecond).toBe(80);
    a.dispose();
    expect(read("worker-b", "answer-b")).not.toBeNull();
    b.dispose();
  });

  test("a continuation moves the live footer, not the other worker's footer", () => {
    const a = createAttachedWorkerGenerationMetrics("worker-a", "answer-a1", 1_000);
    const b = createAttachedWorkerGenerationMetrics("worker-b", "answer-b1", 1_000);
    a.roll("answer-a1", "answer-a2");
    expect(read("worker-a", "answer-a1")).toBeNull();
    expect(read("worker-a", "answer-a2")?.startedAt).toBe(1_000);
    expect(read("worker-b", "answer-b1")).not.toBeNull();
    a.dispose();
    expect(read("worker-a", "answer-a2")).toBeNull();
    b.dispose();
  });

  test("transport retry discards abandoned partial text and keeps committed content", () => {
    const a = createAttachedWorkerGenerationMetrics("worker-a", "answer-a", 1_000, "1234");
    a.token({ requestId: "request-a", token: "abandoned", step: 0 }, 2_000);
    a.token({ requestId: "request-a", token: "", kind: "streamReset" }, 3_000);
    a.resetToCommittedContent("1234", "");
    expect(read("worker-a", "answer-a")?.outputTokens).toBe(1);
    a.token({ requestId: "request-a", token: "abcd", step: 0 }, 4_000);
    expect(a.finish(5_000).outputTokens).toBe(2);
    a.dispose();
  });

  test("late provider usage does not divide pre-attachment tokens by partial decode time", () => {
    const a = createAttachedWorkerGenerationMetrics("worker-a", "answer-a", 1_000, "x".repeat(400));
    a.token({ requestId: "request-a", token: "abcd", step: 0 }, 2_000);
    a.token({ requestId: "request-a", token: "abcd", step: 0 }, 3_000);
    a.providerUsage(500);
    expect(a.finish(4_000).outputTokens).toBe(500);
    // Only the two observed one-token chunks had a measured decode window.
    expect(a.finish(4_000).tokensPerSecond).toBe(2);
    a.dispose();
  });

  test("a revised provider usage record replaces its earlier count, not duplicates it", () => {
    const a = createAttachedWorkerGenerationMetrics("worker-a", "answer-a", 1_000);
    a.providerUsage(70, "record-one");
    a.providerUsage(80, "record-one");
    a.providerUsage(20, "record-two");
    expect(a.finish(2_000).outputTokens).toBe(100);
    a.dispose();
  });

  test("a full attachment uses provider-authoritative tokens even below the character estimate", () => {
    const a = createAttachedWorkerGenerationMetrics("worker-a", "answer-a", 1_000);
    a.token({ requestId: "request-a", token: "a".repeat(80), step: 0 }, 2_000);
    a.providerUsage(12, "record-one");
    expect(a.finish(3_000).outputTokens).toBe(12);
    a.dispose();
  });
});
