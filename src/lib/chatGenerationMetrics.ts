export interface GenerationMetrics {
  generationElapsedMs: number;
  outputTokens: number;
  tokensPerSecond?: number;
}

export function formatGenerationDuration(ms: number): string {
  const totalSeconds = Math.floor(Math.max(0, ms) / 1_000);
  const minutes = Math.floor(totalSeconds / 60);
  const seconds = totalSeconds % 60;
  return minutes > 0 ? `${minutes}m ${seconds}s` : `${seconds}s`;
}

export function createGenerationMetricsTracker(startedAt: number): {
  recordToken: (payload: { kind?: string }) => void;
  complete: (completedAt: number) => GenerationMetrics;
} {
  let outputTokens = 0;

  return {
    recordToken: (payload) => {
      if (payload.kind === undefined || payload.kind === "content") {
        outputTokens += 1;
      }
    },
    complete: (completedAt) => {
      const generationElapsedMs = Math.max(0, completedAt - startedAt);
      return {
        generationElapsedMs,
        outputTokens,
        ...(generationElapsedMs > 0 && outputTokens > 0
          ? { tokensPerSecond: outputTokens / (generationElapsedMs / 1_000) }
          : {}),
      };
    },
  };
}
