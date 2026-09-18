export interface GenerationMetrics {
  generationElapsedMs: number;
  outputTokens: number;
  tokensPerSecond?: number;
}

/** The app's standing char-per-token approximation (mirrors `ragUtils`). */
function estimateTokensFromChars(chars: number): number {
  return chars === 0 ? 0 : Math.ceil(chars / 4);
}

/**
 * Token counts for a readout that updates once a second, so the number has to
 * stay the same width as it grows. Thousands collapse to one decimal ("11.3k")
 * rather than running out to five digits and shifting everything beside them.
 */
export function formatTokenCount(tokens: number): string {
  const safe = Math.max(0, Math.floor(tokens));
  if (safe < 1_000) return `${safe} tokens`;
  return `${(safe / 1_000).toFixed(1)}k tokens`;
}

export function formatGenerationDuration(ms: number): string {
  const totalSeconds = Math.floor(Math.max(0, ms) / 1_000);
  const minutes = Math.floor(totalSeconds / 60);
  const seconds = totalSeconds % 60;
  return minutes > 0 ? `${minutes}m ${seconds}s` : `${seconds}s`;
}

/**
 * Tracks how long a turn took and how fast it generated.
 *
 * Two different questions, deliberately measured differently:
 *
 * - Elapsed is wall-clock for the whole turn. That is what the user is waiting
 *   through, so tool execution and permission prompts belong in it.
 * - Speed is DECODE only. The canonical aggregate is
 *
 *       Σ outputTokens / (Σ stepDecodeMs / 1000)
 *
 *   where each step's decode window is firstToken → lastToken OF THAT STEP.
 *   Dividing the turn's tokens by a whole-turn firstToken→lastToken span is
 *   forbidden here: it pulls tool execution, permission waits and inter-round
 *   gaps into the denominator, which is how a 90 tok/s two-round tool turn
 *   read as ~20. Multi-round turns segment by the backend's model-step index
 *   (`step` on token events), so round 2's tokens are timed against round 2's
 *   decode window only.
 *
 * Authority precedence (unchanged): llama.cpp times its own decode loop, so
 * its per-pass `predicted_n`/`predicted_ms` are exact and accumulate as
 * Σ predicted_n / Σ predicted_ms across passes. A frontier provider reports
 * an exact output count but no decode timing, so its count is exact and the
 * windows stand in for time. Only when neither exists does the character
 * estimate stand in — and it is divided by the same per-step windows.
 *
 * Control events are NOT model output: `streamReset` (and the diagnostic
 * `toolCall` envelope) never add characters, never open/extend a decode
 * window, and never move a first/last token timestamp.
 *
 * `streamReset` is more than "an empty event happened": its contract is that
 * the in-flight pass streamed partial output, FAILED, and that partial output
 * is UNCOMMITTED (the renderer clears it; recovery/backoff follows; the pass
 * is regenerated). The tracker therefore DISCARDS the abandoned attempt's
 * provisional live metrics - its partial output characters, its open decode
 * window, its provisional timestamps, and its unbanked runtime timings -
 * while keeping everything from PRIOR COMPLETED steps. The regenerated
 * attempt opens a FRESH decode window even when it reuses the same logical
 * step index, so recovery backoff and retry TTFT never enter the tok/s
 * denominator and discarded output never reaches the character estimate.
 *
 * The settled footer does not read this rate for turns the backend recorded —
 * those use the backend's per-step authoritative decode aggregate. This
 * tracker remains the LIVE readout and the legacy-message fallback.
 */
export function createGenerationMetricsTracker(startedAt: number): {
  recordToken: (payload: {
    kind?: string;
    token?: string;
    step?: number | null;
  }, at?: number) => void;
  recordServerTimings: (timings: { predictedN: number; predictedMs: number }) => void;
  recordProviderOutputTokens: (tokens: number) => void;
  snapshot: (now: number) => GenerationMetrics;
  complete: (completedAt: number) => GenerationMetrics;
} {
  // Output-character estimate, split by durability: chars from COMPLETED
  // prior steps are banked; the in-flight step's chars are provisional and
  // die with it if its pass fails (streamReset).
  let bankedChars = 0;
  let currentStepChars = 0;
  // Server timings are cumulative per pass and restart at zero on the next one,
  // so each pass's final figures are banked when a lower count arrives.
  let bankedPredictedN = 0;
  let bankedPredictedMs = 0;
  let passPredictedN = 0;
  let passPredictedMs = 0;
  // Provider-reported output, summed across the turn's finalized passes. One
  // event per pass, each already final, so these add rather than replace.
  let providerOutputTokens = 0;

  // Per-step decode windows: Σ (lastToken − firstToken) per model step.
  let closedWindowsMs = 0;
  let currentStepIndex: number | null = null;
  let currentWindow: { firstTokenAt: number; lastTokenAt: number } | null = null;

  const serverTokens = () => bankedPredictedN + passPredictedN;
  const serverMs = () => bankedPredictedMs + passPredictedMs;

  const closeWindow = () => {
    if (currentWindow && currentWindow.lastTokenAt >= currentWindow.firstTokenAt) {
      closedWindowsMs += Math.max(0, currentWindow.lastTokenAt - currentWindow.firstTokenAt);
    }
    currentWindow = null;
  };

  const decodeWindowMs = () => {
    let total = closedWindowsMs;
    if (currentWindow) {
      total += Math.max(0, currentWindow.lastTokenAt - currentWindow.firstTokenAt);
    }
    return total;
  };

  const measure = (endedAt: number): GenerationMetrics => {
    const generationElapsedMs = Math.max(0, endedAt - startedAt);
    // Precedence is by authority, not recency. llama.cpp times its own decode
    // loop, so it supplies an exact count AND an exact rate. A frontier provider
    // reports an exact count but no decode time, so its count is exact and the
    // rate runs over the per-step decode windows. Only when neither exists does
    // the character estimate stand in — over the same windows.
    const totalServerTokens = serverTokens();
    const totalServerMs = serverMs();
    if (totalServerTokens > 0 && totalServerMs > 0) {
      return {
        generationElapsedMs,
        outputTokens: totalServerTokens,
        tokensPerSecond: totalServerTokens / (totalServerMs / 1_000),
      };
    }
    const windowsMs = decodeWindowMs();
    const tokens =
      providerOutputTokens > 0
        ? providerOutputTokens
        : estimateTokensFromChars(bankedChars + currentStepChars);
    return {
      generationElapsedMs,
      outputTokens: tokens,
      ...(windowsMs > 0 && tokens > 0
        ? { tokensPerSecond: tokens / (windowsMs / 1_000) }
        : {}),
    };
  };

  return {
    recordToken: (payload, at = Date.now()) => {
      // Tool-call payloads are diagnostic provider envelopes, not the generated
      // text itself. The backend accounts their name/argument fragments
      // separately, so adding this wire JSON here would recreate the same
      // transport-overhead inflation in the generation readout.
      //
      // `streamReset` (mid-stream recovery control state) never reaches this
      // accumulator: chatHistoryStore's appendToken returns on it before
      // calling recordToken, and the marker carries an empty token anyway.
      if (payload.kind === "toolCall") return;
      // streamReset: the in-flight pass FAILED and its partial output is
      // uncommitted. Discard ONLY the current provisional step's live state -
      // partial chars, open decode window, provisional timestamps (the window
      // carries them), and unbanked runtime timings - leaving NO open window
      // for the abandoned attempt. Prior completed steps keep their banked
      // metrics, the marker itself is not output, and the regenerated attempt
      // (even with the same logical step index) opens a fresh decode window,
      // so recovery backoff and retry TTFT never become decode time.
      if (payload.kind === "streamReset") {
        currentWindow = null;
        currentStepIndex = null;
        currentStepChars = 0;
        passPredictedN = 0;
        passPredictedMs = 0;
        return;
      }
      // A new model step closes the previous step's decode window and banks
      // its (now durable) characters, so round 2's tokens are timed against
      // round 2 only.
      const step = typeof payload.step === "number" ? payload.step : 0;
      if (currentStepIndex === null || step !== currentStepIndex) {
        closeWindow();
        bankedChars += currentStepChars;
        currentStepChars = 0;
        currentStepIndex = step;
        currentWindow = { firstTokenAt: at, lastTokenAt: at };
      }
      // Characters, not events. A stream delta is one token on llama.cpp but a
      // multi-token chunk on every frontier provider, so counting deltas
      // reported ~800 tokens of Anthropic output as 45. Estimated the way the
      // rest of the app estimates (see ragUtils), and superseded outright when
      // the runtime reports real counts.
      currentStepChars += payload.token?.length ?? 0;
      currentWindow!.lastTokenAt = at;
    },
    recordServerTimings: ({ predictedN, predictedMs }) => {
      if (!Number.isFinite(predictedN) || !Number.isFinite(predictedMs)) return;
      if (predictedN < passPredictedN) {
        // Counter went backwards: a new pass started. Bank the previous one.
        bankedPredictedN += passPredictedN;
        bankedPredictedMs += passPredictedMs;
      }
      passPredictedN = Math.max(0, predictedN);
      passPredictedMs = Math.max(0, predictedMs);
    },
    recordProviderOutputTokens: (tokens) => {
      if (!Number.isFinite(tokens) || tokens <= 0) return;
      providerOutputTokens += tokens;
    },
    snapshot: (now) => measure(now),
    complete: (completedAt) => measure(completedAt),
  };
}
