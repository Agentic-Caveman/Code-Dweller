import { useEffect, useState } from "react";
import {
  createInferenceRequestId,
  inferenceRunSubscriptionResponsesProbe,
  type SubscriptionResponsesProbeSummary,
} from "../ipc/inference";
import { isFreshVerificationTimestamp } from "./verificationFreshness";

const CACHE_MAX_AGE_MS = 15 * 60 * 1000;
const CACHE_WAIT_MS = 180 * 1000;
const CACHE_POLL_MS = 1000;
let probePromise: Promise<SubscriptionResponsesProbeSummary> | null = null;

async function fetchCachedProbe(): Promise<SubscriptionResponsesProbeSummary | null> {
  const response = await fetch("/__codedweller/subscription-responses-verification-state", { cache: "no-store" });
  if (!response.ok) return null;
  return response.json() as Promise<SubscriptionResponsesProbeSummary>;
}

function wait(ms: number): Promise<void> {
  return new Promise((resolve) => window.setTimeout(resolve, ms));
}

function hasTauriRuntime() {
  return Boolean((globalThis as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__);
}

function isFresh(summary: SubscriptionResponsesProbeSummary | null) {
  return isFreshVerificationTimestamp(summary?.timestamp, CACHE_MAX_AGE_MS);
}

function summaryPasses(summary: SubscriptionResponsesProbeSummary | null) {
  return Boolean(
    summary &&
      summary.responsesApiRouteUsed &&
      summary.responsesSseTextStreamed &&
      summary.reasoningSseSupported &&
      summary.functionCallItemParsed &&
      summary.functionCallArgumentsDeltaParsed &&
      summary.functionCallOutputReturned &&
      summary.toolExecutorReused &&
      summary.toolLoopCompletedFinalAnswer &&
      summary.responsesInputShapeValid &&
      summary.chatCompletionsShapeAbsent &&
      summary.envelopeFallbackDisabled &&
      summary.noAccessTokenReturnedToRenderer &&
      summary.browserDomConfirmed &&
      summary.tokenCount > 0 &&
      summary.toolCallCount > 0,
  );
}

async function waitForCachedProbe(): Promise<SubscriptionResponsesProbeSummary | null> {
  const deadline = Date.now() + CACHE_WAIT_MS;
  while (Date.now() < deadline) {
    const cached = await fetchCachedProbe();
    if (isFresh(cached)) return cached;
    await wait(CACHE_POLL_MS);
  }
  return null;
}

function runNativeProbeOnce(): Promise<SubscriptionResponsesProbeSummary> {
  if (!probePromise) {
    probePromise = inferenceRunSubscriptionResponsesProbe(createInferenceRequestId("t19b-subscription")).catch(
      (error: unknown) => {
        probePromise = null;
        throw error;
      },
    );
  }
  return probePromise;
}

async function proveDom(summary: SubscriptionResponsesProbeSummary): Promise<SubscriptionResponsesProbeSummary> {
  const badge = document.querySelector('[data-verification-badge="T-19b"]');
  const bodyText = document.body.textContent ?? "";
  return {
    ...summary,
    browserDomConfirmed:
      Boolean(badge) &&
      !bodyText.toLowerCase().includes("access_token") &&
      !bodyText.includes("Bearer ") &&
      !bodyText.includes("subscription-responses-secret"),
  };
}

async function runProbeWithCache(): Promise<SubscriptionResponsesProbeSummary> {
  if (hasTauriRuntime()) {
    try {
      return proveDom(await runNativeProbeOnce());
    } catch (error) {
      const waited = await waitForCachedProbe();
      if (waited) return proveDom(waited);
      throw error;
    }
  }
  const cached = await fetchCachedProbe();
  if (isFresh(cached)) return proveDom(cached as SubscriptionResponsesProbeSummary);
  const waited = await waitForCachedProbe();
  if (waited) return proveDom(waited);
  throw new Error("Subscription Responses verification cache unavailable");
}

export function SubscriptionResponsesVerificationBadge() {
  const [summary, setSummary] = useState<SubscriptionResponsesProbeSummary | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    void runProbeWithCache()
      .then((nextSummary) => {
        if (!cancelled) setSummary(nextSummary);
      })
      .catch((nextError: unknown) => {
        if (!cancelled) setError(nextError instanceof Error ? nextError.message : "Subscription Responses probe failed");
      });
    return () => {
      cancelled = true;
    };
  }, []);

  const passed = summaryPasses(summary);
  return (
    <div
      data-verification-badge="T-19b"
      data-status={summary ? (passed ? "ok" : "error") : error ? "error" : "pending"}
      data-route={summary?.responsesApiRouteUsed ?? false}
      data-sse={summary?.responsesSseTextStreamed ?? false}
      data-reasoning={summary?.reasoningSseSupported ?? false}
      data-function-call={summary?.functionCallItemParsed ?? false}
      data-function-arguments={summary?.functionCallArgumentsDeltaParsed ?? false}
      data-function-output={summary?.functionCallOutputReturned ?? false}
      data-tool-executor={summary?.toolExecutorReused ?? false}
      data-tool-loop={summary?.toolLoopCompletedFinalAnswer ?? false}
      data-input-shape={summary?.responsesInputShapeValid ?? false}
      data-no-chat-completions={summary?.chatCompletionsShapeAbsent ?? false}
      data-no-envelope={summary?.envelopeFallbackDisabled ?? false}
      data-no-renderer-token={summary?.noAccessTokenReturnedToRenderer ?? false}
      data-dom={summary?.browserDomConfirmed ?? false}
      className="fixed right-3 top-[1244px] z-[80] max-w-[820px] rounded-[8px] border border-[rgba(77,184,200,0.38)] bg-[rgba(8,16,28,0.88)] px-3 py-2 text-[10px] font-semibold text-[var(--text-secondary)] shadow-[0_10px_28px_rgba(0,0,0,0.35)] backdrop-blur-[16px]"
    >
      <span className="mr-2 text-[var(--accent-cyan)]">Subscription Responses</span>
      {summary ? (
        <span>{passed ? `verified · ${summary.tokenCount}/${summary.toolCallCount}` : "check failed"}</span>
      ) : error ? (
        <span className="text-[var(--status-red)]">{error}</span>
      ) : (
        <span>checking...</span>
      )}
    </div>
  );
}
