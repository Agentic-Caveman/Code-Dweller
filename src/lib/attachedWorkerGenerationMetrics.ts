import { createGenerationMetricsTracker, type GenerationMetrics } from "./chatGenerationMetrics";
import type { InferenceTokenPayload } from "../ipc/inference";
import { useLiveGenerationMetricsStore } from "../stores/liveGenerationMetricsStore";

/**
 * An attached delegated run was started by the backend, not chatHistoryStore.
 * Its surface therefore needs its own LIVE metrics bridge. The bridge only
 * observes an existing request; it never starts or cancels inference.
 *
 * Opening a surface midway through a request has no historical token events.
 * Seed its displayed count from the transcript already present, but calculate
 * decode speed only from measured model steps, never from elapsed wall time.
 * Backend-owned turnPerformance replaces the provisional figures on reload.
 */
export function createAttachedWorkerGenerationMetrics(
  sessionId: string,
  messageId: string,
  startedAt: number,
  initialContent = "",
  initialReasoning = "",
) {
  let liveMessageId = messageId;
  let baselineChars = initialContent.length + initialReasoning.length;
  let observedChars = 0;
  let providerTokens = 0;
  const providerRecords = new Map<string, number>();
  let hasAuthoritativeCount = false;
  let observedEvents = 0;
  let disposed = false;
  const tracker = createGenerationMetricsTracker(startedAt);
  const store = useLiveGenerationMetricsStore.getState();
  store.start(sessionId, messageId, startedAt);

  const snapshot = (now = Date.now()): GenerationMetrics => {
    const tracked = tracker.snapshot(now);
    const estimated = Math.ceil((baselineChars + observedChars) / 4);
    const reported = providerTokens > 0 ? providerTokens : tracked.outputTokens;
    return {
      ...tracked,
      // Provider pass totals or llama.cpp cumulative timings may describe
      // output emitted BEFORE this pane attached. Never double-count it.
      outputTokens: hasAuthoritativeCount
        ? baselineChars > 0
          ? Math.max(estimated, reported)
          : reported
        : estimated,
      // When the pane attaches mid-pass, a provider's full-pass count cannot
      // be divided by a partial decode window. The tracker sees only the
      // attached window and estimates its rate from observed chunks unless
      // llama.cpp supplies its own matching numerator and duration.
    };
  };
  const publish = () => {
    if (disposed) return;
    const latest = snapshot();
    useLiveGenerationMetricsStore.getState().publish(sessionId, liveMessageId, {
      outputTokens: latest.outputTokens,
      tokensPerSecond: latest.tokensPerSecond,
    });
  };
  publish();

  return {
    token: (payload: InferenceTokenPayload, at = Date.now()) => {
      if (disposed) return;
      tracker.recordToken(payload, at);
      if (payload.kind === "streamReset") {
        // Caller must follow with resetToCommittedContent once the streaming
        // record has rewound, so abandoned text is removed from the count.
        observedEvents = 0;
        return;
      }
      if (payload.kind === "toolCall" || !payload.token) return;
      observedChars += payload.token.length;
      observedEvents += 1;
      if (observedEvents === 1 || observedEvents % 8 === 0) publish();
    },
    resetToCommittedContent: (content: string, reasoning: string) => {
      if (disposed) return;
      baselineChars = content.length + reasoning.length;
      observedChars = 0;
      observedEvents = 0;
      publish();
    },
    timings: (payload: { predictedN: number; predictedMs: number }) => {
      if (disposed) return;
      tracker.recordServerTimings(payload);
      hasAuthoritativeCount = true;
      publish();
    },
    providerUsage: (count: number, recordId?: string) => {
      if (disposed || !Number.isFinite(count) || count <= 0) return;
      if (recordId && providerRecords.has(recordId)) {
        providerTokens += count - providerRecords.get(recordId)!;
        providerRecords.set(recordId, count);
      } else {
        providerTokens += count;
        if (recordId) providerRecords.set(recordId, count);
        if (baselineChars === 0) tracker.recordProviderOutputTokens(count);
      }
      hasAuthoritativeCount = true;
      // The tracker can use exact provider counts for full streams. On a
      // late attachment its decode windows exclude the earlier tokens, so
      // keep provider totals in the count but not in the speed calculation.
      publish();
    },
    roll: (priorMessageId: string, nextMessageId: string) => {
      if (disposed || liveMessageId !== priorMessageId) return;
      useLiveGenerationMetricsStore.getState().reroute(sessionId, priorMessageId, nextMessageId);
      liveMessageId = nextMessageId;
      publish();
    },
    finish: (now = Date.now()): GenerationMetrics => {
      const result = snapshot(now);
      return result;
    },
    dispose: () => {
      if (disposed) return;
      disposed = true;
      useLiveGenerationMetricsStore.getState().clear(sessionId, liveMessageId);
    },
  };
}
