import { useEffect, useState } from "react";
import { useChatStore } from "../stores/chatStore";
import type { ChatCompletionProbeSummary } from "../ipc/chat";
import { isFreshVerificationTimestamp } from "./verificationFreshness";

const CACHE_MAX_AGE_MS = 15 * 60 * 1000;
const CACHE_WAIT_MS = 240 * 1000;
const CACHE_POLL_MS = 1000;

async function fetchJson<T>(path: string): Promise<T | null> {
  const response = await fetch(path, { cache: "no-store" });
  if (!response.ok) return null;
  return response.json() as Promise<T>;
}

function isFreshTimestamp(timestamp?: string | null) {
  return isFreshVerificationTimestamp(timestamp, CACHE_MAX_AGE_MS);
}

function summaryPasses(summary: ChatCompletionProbeSummary | null) {
  return Boolean(
    summary &&
      summary.copyEditRegenerateWork &&
      summary.incognitoToggleWorks &&
      summary.systemMessageInjected &&
      summary.memoryBlockingActive &&
      summary.sessionTitleAppearedImmediately &&
      summary.titleInferenceCalls === 0 &&
      summary.rightClickPasteSameSink &&
      summary.ctrlVPasteTriggered &&
      summary.rightClickPasteTriggered &&
      summary.zeroWindowBridgeCalls &&
      summary.typedCommandsOnly,
  );
}

function wait(ms: number): Promise<void> {
  return new Promise((resolve) => window.setTimeout(resolve, ms));
}

async function waitForFreshCache<T extends { timestamp?: string | null }>(
  path: string,
  passes: (summary: T | null) => boolean,
  maxWaitMs = CACHE_WAIT_MS,
): Promise<T | null> {
  const deadline = Date.now() + maxWaitMs;
  while (Date.now() < deadline) {
    const cached = await fetchJson<T>(path);
    if (cached?.timestamp && isFreshTimestamp(cached.timestamp) && passes(cached)) return cached;
    await wait(CACHE_POLL_MS);
  }
  return null;
}

async function fetchBrowserChatCompletionState(): Promise<ChatCompletionProbeSummary | null> {
  return fetchJson<ChatCompletionProbeSummary>("/__codedweller/chat-completion-verification-state");
}

async function waitForEarlierInferenceProbes() {
  await waitForFreshCache<{ timestamp?: string; localDoneReceived?: boolean; cancelClean?: boolean }>(
    "/__codedweller/inference-verification-state",
    (summary) => Boolean(summary?.localDoneReceived && summary.cancelClean),
    120_000,
  );
  await waitForFreshCache<{ timestamp?: string; flagsTranslated?: boolean; profileLoadsCorrectly?: boolean }>(
    "/__codedweller/model-profile-verification-state",
    (summary) => Boolean(summary?.flagsTranslated && summary.profileLoadsCorrectly),
    120_000,
  );
}

async function waitForEarlierChatProbe() {
  await waitForEarlierInferenceProbes();
  await waitForFreshCache<{ timestamp?: string; loadedModelStreamed?: boolean; cavemanInjected?: boolean }>(
    "/__codedweller/chat-verification-state",
    (summary) => Boolean(summary?.loadedModelStreamed && summary.cavemanInjected),
    120_000,
  );
}

async function waitForBrowserChatCompletionState(): Promise<ChatCompletionProbeSummary | null> {
  const deadline = Date.now() + CACHE_WAIT_MS;
  while (Date.now() < deadline) {
    const cached = await fetchBrowserChatCompletionState();
    if (cached?.timestamp && isFreshTimestamp(cached.timestamp)) return cached;
    await wait(CACHE_POLL_MS);
  }
  return null;
}

async function runProbeWithCache(): Promise<ChatCompletionProbeSummary> {
  const cached = await fetchBrowserChatCompletionState();
  if (cached?.timestamp && isFreshTimestamp(cached.timestamp) && summaryPasses(cached)) return cached;
  try {
    await waitForEarlierChatProbe();
    return await useChatStore.getState().runCompletionVerificationProbe();
  } catch (error) {
    const waited = await waitForBrowserChatCompletionState();
    if (waited) return waited;
    throw error;
  }
}

let chatCompletionProbePromise: Promise<ChatCompletionProbeSummary> | null = null;
let chatCompletionProbeStartedAt = 0;

async function runSharedProbe(): Promise<ChatCompletionProbeSummary> {
  const cached = await fetchBrowserChatCompletionState();
  if (cached?.timestamp && isFreshTimestamp(cached.timestamp) && summaryPasses(cached)) return cached;
  if (chatCompletionProbePromise && Date.now() - chatCompletionProbeStartedAt < CACHE_WAIT_MS) {
    return chatCompletionProbePromise;
  }
  chatCompletionProbeStartedAt = Date.now();
  chatCompletionProbePromise = runProbeWithCache().catch(async (error: unknown) => {
    const cached = await waitForBrowserChatCompletionState();
    if (cached) return cached;
    throw error;
  });
  chatCompletionProbePromise = chatCompletionProbePromise.catch((error: unknown) => {
    chatCompletionProbePromise = null;
    chatCompletionProbeStartedAt = 0;
    throw error;
  });
  return chatCompletionProbePromise;
}

export function ChatCompletionVerificationBadge() {
  const [summary, setSummary] = useState<ChatCompletionProbeSummary | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    void runSharedProbe()
      .then((nextSummary) => {
        if (!cancelled) setSummary(nextSummary);
      })
      .catch((nextError: unknown) => {
        if (!cancelled) setError(nextError instanceof Error ? nextError.message : "Chat completion probe failed");
      });
    return () => {
      cancelled = true;
    };
  }, []);

  const passed = summaryPasses(summary);

  return (
    <div
      data-verification-badge="T-07b"
      data-status={summary ? (passed ? "ok" : "error") : error ? "error" : "pending"}
      data-copy-edit-regenerate={summary?.copyEditRegenerateWork ?? false}
      data-copy-worked={summary?.copyWorked ?? false}
      data-edit-worked={summary?.editWorked ?? false}
      data-regenerate-worked={summary?.regenerateWorked ?? false}
      data-incognito-toggle={summary?.incognitoToggleWorks ?? false}
      data-system-message={summary?.systemMessageInjected ?? false}
      data-memory-blocking={summary?.memoryBlockingActive ?? false}
      data-session-title-immediate={summary?.sessionTitleAppearedImmediately ?? false}
      data-title-inference-calls={summary?.titleInferenceCalls ?? -1}
      data-right-click-paste-same-sink={summary?.rightClickPasteSameSink ?? false}
      data-ctrl-v-paste={summary?.ctrlVPasteTriggered ?? false}
      data-right-click-paste={summary?.rightClickPasteTriggered ?? false}
      data-smart-paste-sink-hits={summary?.smartPasteSinkHits ?? 0}
      data-zero-window-bridge={summary?.zeroWindowBridgeCalls ?? false}
      data-typed-commands={summary?.typedCommandsOnly ?? false}
      className="fixed right-3 top-[412px] z-[80] max-w-[520px] rounded-[8px] border border-[rgba(77,184,200,0.38)] bg-[rgba(8,14,24,0.88)] px-3 py-2 text-[10px] font-semibold text-[var(--text-secondary)] shadow-[0_10px_28px_rgba(0,0,0,0.35)] backdrop-blur-[16px]"
    >
      <span className="mr-2 text-[var(--accent-cyan)]">Chat+</span>
      {summary ? (
        <span>
          {summary.sessionTitle || "untitled"} · paste {summary.smartPasteSinkHits} · title calls{" "}
          {summary.titleInferenceCalls}
        </span>
      ) : error ? (
        <span className="text-[var(--status-red)]">{error}</span>
      ) : (
        <span>checking...</span>
      )}
    </div>
  );
}
