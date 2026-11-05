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
  // Throughput is measured over the window the stream was actually delivering
  // tokens, not the whole turn: elapsed includes tool execution and permission
  // waits, and dividing by that reported an 80 tok/s run as 2.2.
  test("measures throughput over the streaming window, not whole-turn elapsed", () => {
    const tracker = createGenerationMetricsTracker(1_000);

    // 40 characters of output -> 10 estimated tokens.
    tracker.recordToken({ kind: "content", token: "a".repeat(20) }, 2_000);
    tracker.recordToken({ token: "b".repeat(20) }, 3_000);

    expect(tracker.complete(11_000)).toEqual({
      generationElapsedMs: 10_000,
      outputTokens: 10,
      // 10 tokens across the 1s they arrived in — not across the 10s turn.
      tokensPerSecond: 10,
    });
  });

  // Reasoning is generated at the same cost as prose. Excluding it made a turn
  // that thinks then calls a tool report a near-zero rate for real work.
  test("counts reasoning toward throughput and ignores tool-call events", () => {
    const tracker = createGenerationMetricsTracker(1_000);

    tracker.recordToken({ kind: "reasoning", token: "x".repeat(16) }, 2_000);
    tracker.recordToken({ kind: "reasoning", token: "y".repeat(16) }, 3_000);
    tracker.recordToken({ kind: "toolCall", token: "z".repeat(400) }, 3_000);

    expect(tracker.complete(4_000)).toEqual({
      generationElapsedMs: 3_000,
      outputTokens: 8,
      tokensPerSecond: 8,
    });
  });

  // Prompt5 streamReset recovery semantics: the in-flight pass streamed
  // partial output, FAILED, and that partial output is UNCOMMITTED. The
  // tracker must discard the abandoned attempt's provisional chars and open
  // decode window while keeping completed prior steps, and the regenerated
  // attempt (same logical step index) must open a FRESH window - so the
  // recovery gap and retry TTFT never enter the tok/s denominator. This
  // fails the old "ignore the marker, keep the window" design, whose
  // denominator spanned abandoned decode + backoff + retry.
  test("streamReset discards the abandoned attempt; the regenerated pass starts a fresh window", () => {
    const tracker = createGenerationMetricsTracker(0);

    // Completed step 0: 8 chars, decode window 1000ms.
    tracker.recordToken({ kind: "content", step: 0, token: "aaaa" }, 1_000);
    tracker.recordToken({ kind: "content", step: 0, token: "bbbb" }, 2_000);

    // Step 1 streams PARTIAL output that will be abandoned (8 chars, 500ms).
    tracker.recordToken({ kind: "content", step: 1, token: "cccc" }, 3_000);
    tracker.recordToken({ kind: "content", step: 1, token: "dddd" }, 3_500);

    // The pass fails: renderer clears the partial output, then 10s of
    // recovery backoff with nothing streaming, then the pass regenerates.
    // The reset marker is the REAL Prompt5 shape: no token content.
    tracker.recordToken({ kind: "streamReset", token: "" }, 4_000);

    // Regenerated step 1 (SAME logical step index) streams the final output.
    tracker.recordToken({ kind: "content", step: 1, token: "eeee" }, 14_000);

    // Live readout mid-regeneration: abandoned chars already excluded, and
    // the fresh window is 0ms wide until its next token - so the rate runs
    // over completed windows only (step 0's 1000ms), never over the gap.
    const live = tracker.snapshot(15_000);
    expect(live.outputTokens).toBe(3); // 12 chars: step 0 (8) + regenerated (4)
    expect(live.tokensPerSecond).toBe(3); // 3 tok / 1.0s of completed windows

    tracker.recordToken({ kind: "content", step: 1, token: "ffff" }, 16_000);

    const settled = tracker.complete(17_000);
    // Abandoned step-1 chars (8) are NOT in the estimate: 16 chars -> 4 tokens.
    expect(settled.outputTokens).toBe(4);
    // Windows: step 0 (1000ms) + regenerated step 1 (14000->16000 = 2000ms).
    // Abandoned window (500ms) and the 10s recovery gap are excluded:
    // 4 tok / 3s, NOT 6 tok / 14s.
    expect(settled.tokensPerSecond).toBeCloseTo(4 / 3, 5);
  });

  // A reset with nothing in flight is a harmless no-op (real shape: no token).
  test("streamReset with no open provisional step changes nothing", () => {
    const tracker = createGenerationMetricsTracker(0);
    tracker.recordToken({ kind: "streamReset", token: "" }, 1_000);
    tracker.recordToken({ kind: "content", token: "aaaa" }, 2_000);
    tracker.recordToken({ kind: "content", token: "bbbb" }, 3_000);

    expect(tracker.complete(4_000)).toEqual({
      generationElapsedMs: 4_000,
      outputTokens: 2,
      tokensPerSecond: 2,
    });
  });

  // CANONICAL FRONTIER EXAMPLE: two decode windows separated by a 30s tool
  // gap. decode1 5s + decode2 5s = 10s denominator; 900 output tokens read
  // 90 tok/s - NOT the ~20 a whole-turn firstToken-to-lastToken span (44s)
  // would produce. This fails the old whole-turn denominator design.
  test("multi-round tool turns sum per-step decode windows, not the whole turn", () => {
    const tracker = createGenerationMetricsTracker(0);

    // Round 1: TTFT 3s, decode 5s.
    tracker.recordToken({ kind: "content", step: 0, token: "a".repeat(80) }, 3_000);
    tracker.recordToken({ kind: "content", step: 0, token: "b".repeat(80) }, 8_000);
    // Tools run 30s: nothing streams.
    // Round 2: TTFT 4s, decode 5s.
    tracker.recordToken({ kind: "content", step: 1, token: "c".repeat(80) }, 42_000);
    tracker.recordToken({ kind: "content", step: 1, token: "d".repeat(80) }, 47_000);
    // Provider-authoritative output for the turn: 900 tokens.
    tracker.recordProviderOutputTokens(900);

    const settled = tracker.complete(48_000);
    expect(settled.outputTokens).toBe(900);
    // 900 tokens over the 10s of decode windows = 90 tok/s.
    expect(settled.tokensPerSecond).toBeCloseTo(90, 0);
  });

  // Reasoning is generated at the same cost as prose. Excluding it made a turn
  // that thinks then calls a tool report a near-zero rate for real work. Counting deltas reported roughly 800
  // tokens of Anthropic output as 45 — the count has to follow the text, not
  // the number of events carrying it.
  test("a multi-token delta counts as its text, not as one event", () => {
    const perToken = createGenerationMetricsTracker(0);
    const chunked = createGenerationMetricsTracker(0);
    const text = "The quick brown fox jumps over the lazy dog. ".repeat(20);

    for (const word of text.split(/(?<= )/)) {
      perToken.recordToken({ kind: "content", token: word }, 1_000);
    }
    chunked.recordToken({ kind: "content", token: text }, 1_000);

    const streamed = perToken.complete(2_000).outputTokens;
    expect(chunked.complete(2_000).outputTokens).toBe(streamed);
    // ~900 characters of prose is hundreds of tokens, not the ~180 delta events
    // it happened to arrive in.
    expect(streamed).toBeGreaterThan(200);
  });

  // A frontier provider reports its exact output count per pass. That is a real
  // number, so it replaces the character estimate rather than refining it — and
  // it sums across the turn's passes, since each event is already final.
  test("provider-reported output tokens replace the estimate and sum across passes", () => {
    const tracker = createGenerationMetricsTracker(1_000);
    tracker.recordToken({ kind: "content", token: "a".repeat(4_000) }, 2_000);
    tracker.recordToken({ kind: "content", token: "b".repeat(4_000) }, 3_000);
    // The estimate alone would read 2000 tokens.
    expect(tracker.snapshot(4_000).outputTokens).toBe(2_000);

    tracker.recordProviderOutputTokens(786);
    tracker.recordProviderOutputTokens(214);

    const done = tracker.complete(4_000);
    expect(done.outputTokens).toBe(1_000);
    // Rate still comes from the streaming window, now over the exact count.
    expect(done.tokensPerSecond).toBe(1_000);
  });

  // Server-reported timings win outright: llama.cpp times its own decode loop,
  // so it needs no inference from arrival times at all.
  test("server timings override the measured fallback and accumulate across passes", () => {
    const tracker = createGenerationMetricsTracker(1_000);
    tracker.recordToken({ kind: "content", token: "a".repeat(4_000) }, 2_000);

    tracker.recordServerTimings({ predictedN: 40, predictedMs: 500 });
    // A lower count means a new pass began; the previous pass is banked.
    tracker.recordServerTimings({ predictedN: 60, predictedMs: 750 });
    tracker.recordServerTimings({ predictedN: 20, predictedMs: 250 });

    expect(tracker.complete(60_000)).toEqual({
      generationElapsedMs: 59_000,
      outputTokens: 80,
      tokensPerSecond: 80,
    });
  });

  test("snapshot reports the same figures mid-run", () => {
    const tracker = createGenerationMetricsTracker(1_000);
    tracker.recordServerTimings({ predictedN: 160, predictedMs: 2_000 });

    expect(tracker.snapshot(5_000)).toEqual({
      generationElapsedMs: 4_000,
      outputTokens: 160,
      tokensPerSecond: 80,
    });
  });

  test("omits throughput when no time elapsed between tokens", () => {
    const tracker = createGenerationMetricsTracker(1_000);
    tracker.recordToken({ kind: "content", token: "abcd" }, 1_000);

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
      "const generationMetricsTracker = createGenerationMetricsTracker(generationStartedAt);",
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
    expect(source.match(/\.\.\.generationMetrics/g)?.length).toBe(1);
  });

  // PRODUCTION-PATH REGRESSION: Prompt5's real streamReset shape carries NO
  // token content (token: ""), so the production ordered token handler must
  // hand the reset to the metrics tracker BEFORE its empty-token guard - the
  // abandoned provisional step's metrics are discarded on the reset itself,
  // not on the first regenerated token. This pins the wiring in the store
  // (the full sendMessage path needs the Tauri invoke layer, so the store is
  // contract-tested here, as the tests above do); the runtime reset semantics
  // are proven on the tracker above, now fed the real empty-token shape.
  test("the production token handler delivers streamReset before the empty-token guard", () => {
    const source = readFileSync(
      new URL("../src/stores/chatHistoryStore.ts", import.meta.url),
      "utf8",
    );
    const orderedCallback = source.indexOf("submitOrdered(requestId, payload.seq");
    const resetBranch = source.indexOf(
      'if (payload.kind === "streamReset") {',
      orderedCallback,
    );
    const resetRecord = source.indexOf(
      "generationMetricsTracker.recordToken(payload);",
      resetBranch,
    );
    const emptyGuard = source.indexOf("if (!token) return;", orderedCallback);
    const postGuardRecord = source.indexOf(
      "generationMetricsTracker.recordToken(payload);",
      emptyGuard,
    );

    expect(orderedCallback).toBeGreaterThan(-1);
    expect(resetBranch).toBeGreaterThan(orderedCallback);
    expect(resetRecord).toBeGreaterThan(resetBranch);
    expect(emptyGuard).toBeGreaterThan(resetRecord);
    // The ordinary (non-reset) record path still runs after the guard.
    expect(postGuardRecord).toBeGreaterThan(emptyGuard);
    // Prompt5 merge contract: the branch documents where the renderer/speech
    // rewind integrates, so the final merged order is
    //   streamReset -> Prompt1 metric discard -> Prompt5 rewind -> return.
    expect(source.slice(resetBranch, emptyGuard)).toContain("Prompt5");
  });

  test("assistant metrics render between body and actions", () => {
    const source = readFileSync(new URL("../src/App.tsx", import.meta.url), "utf8");
    const responseBody = source.indexOf(
      '<StreamingAwareMarkdown content={liveContent} streaming={message.status === "streaming"} />',
    );
    const metrics = source.indexOf("<ChatTurnMetrics message={message} />");
    const actions = source.indexOf("data-chat-copy-button");

    expect(metrics).toBeGreaterThan(responseBody);
    expect(metrics).toBeLessThan(actions);
    expect(source).toContain("formatGenerationDuration(elapsedMs)");
    expect(source).toContain("formatTokenCount(tokens)");
    expect(source).toContain("tok/s");
  });

  // The readout has to move while the turn runs — a total that only appears at
  // the end cannot tell a working run from a hung one.
  test("metrics row ticks live off its own clock while streaming", () => {
    const source = readFileSync(new URL("../src/App.tsx", import.meta.url), "utf8");
    const component = source.indexOf("function ChatTurnMetrics(");
    expect(component).toBeGreaterThan(-1);

    const body = source.slice(component, component + 2_000);
    // Live values come from the in-flight store, settled ones from the message.
    expect(body).toContain("useLiveGenerationMetricsStore");
    expect(body).toContain('message.status === "streaming"');
    // Its own interval, not chunk arrivals: nothing streams during tool
    // execution or a permission prompt, and the clock must keep counting there.
    expect(body).toContain("setInterval(() => setNow(Date.now()), 1_000)");
    expect(body).toContain('data-chat-turn-metrics={streaming ? "running" : "final"}');
  });
});
