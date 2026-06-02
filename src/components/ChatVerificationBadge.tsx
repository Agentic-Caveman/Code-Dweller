import { useEffect, useState } from "react";
import { useChatStore } from "../stores/chatStore";
import type { ChatProbeSummary } from "../ipc/chat";

const CACHE_MAX_AGE_MS = 15 * 60 * 1000;
const CACHE_WAIT_MS = 240 * 1000;
const CACHE_POLL_MS = 1000;

async function fetchJson<T>(path: string): Promise<T | null> {
  const response = await fetch(path, { cache: "no-store" });
  if (!response.ok) return null;
  return response.json() as Promise<T>;
}

async function fetchBrowserChatState(): Promise<ChatProbeSummary | null> {
  return fetchJson<ChatProbeSummary>("/__codedweller/chat-verification-state");
}

function isFresh(summary: ChatProbeSummary | null) {
  if (!summary?.timestamp) return false;
  const timestamp = Date.parse(summary.timestamp);
  return Number.isFinite(timestamp) && Date.now() - timestamp < CACHE_MAX_AGE_MS;
}

function summaryPasses(summary: ChatProbeSummary | null) {
  return Boolean(
    summary &&
      summary.loadedModelStreamed &&
      summary.conversationHistoryMaintained &&
      summary.stopCancelsPartial &&
      summary.noModelHandledGracefully &&
      summary.cavemanInjected &&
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
    if (cached?.timestamp && isFresh(cached as unknown as ChatProbeSummary) && passes(cached)) return cached;
    await wait(CACHE_POLL_MS);
  }
  return null;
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

async function waitForBrowserChatState(): Promise<ChatProbeSummary | null> {
  const deadline = Date.now() + CACHE_WAIT_MS;
  while (Date.now() < deadline) {
    const cached = await fetchBrowserChatState();
    if (isFresh(cached)) return cached;
    await wait(CACHE_POLL_MS);
  }
  return null;
}

async function runProbeWithCache(): Promise<ChatProbeSummary> {
  const cached = await fetchBrowserChatState();
  if (isFresh(cached) && summaryPasses(cached)) return cached as ChatProbeSummary;
  try {
    await waitForEarlierInferenceProbes();
    return await useChatStore.getState().runVerificationProbe();
  } catch (error) {
    const waited = await waitForBrowserChatState();
    if (waited) return waited;
    throw error;
  }
}

let chatProbePromise: Promise<ChatProbeSummary> | null = null;
let chatProbeStartedAt = 0;

async function runSharedProbe(): Promise<ChatProbeSummary> {
  const cached = await fetchBrowserChatState();
  if (isFresh(cached) && summaryPasses(cached)) return cached as ChatProbeSummary;
  if (chatProbePromise && Date.now() - chatProbeStartedAt < CACHE_WAIT_MS) {
    return chatProbePromise;
  }
  chatProbeStartedAt = Date.now();
  chatProbePromise = runProbeWithCache().catch(async (error: unknown) => {
    const cached = await waitForBrowserChatState();
    if (cached) return cached;
    throw error;
  });
  chatProbePromise = chatProbePromise.catch((error: unknown) => {
    chatProbePromise = null;
    chatProbeStartedAt = 0;
    throw error;
  });
  return chatProbePromise;
}

export function ChatVerificationBadge() {
  const [summary, setSummary] = useState<ChatProbeSummary | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    void runSharedProbe()
      .then((nextSummary) => {
        if (!cancelled) setSummary(nextSummary);
      })
      .catch((nextError: unknown) => {
        if (!cancelled) setError(nextError instanceof Error ? nextError.message : "Chat probe failed");
      });
    return () => {
      cancelled = true;
    };
  }, []);

  const passed = summaryPasses(summary);

  return (
    <div
      data-verification-badge="T-07"
      data-status={summary ? (passed ? "ok" : "error") : error ? "error" : "pending"}
      data-loaded-streamed={summary?.loadedModelStreamed ?? false}
      data-history-maintained={summary?.conversationHistoryMaintained ?? false}
      data-stop-partial={summary?.stopCancelsPartial ?? false}
      data-no-model={summary?.noModelHandledGracefully ?? false}
      data-caveman-injected={summary?.cavemanInjected ?? false}
      data-zero-window-bridge={summary?.zeroWindowBridgeCalls ?? false}
      data-typed-commands={summary?.typedCommandsOnly ?? false}
      className="fixed right-3 top-[356px] z-[80] max-w-[460px] rounded-[8px] border border-[rgba(77,184,200,0.38)] bg-[rgba(8,14,24,0.88)] px-3 py-2 text-[10px] font-semibold text-[var(--text-secondary)] shadow-[0_10px_28px_rgba(0,0,0,0.35)] backdrop-blur-[16px]"
    >
      <span className="mr-2 text-[var(--accent-cyan)]">Chat</span>
      {summary ? (
        <span>
          stream {summary.firstResponseLength} · history {summary.secondPayloadMessageCount} · stop{" "}
          {summary.stoppedResponseLength}
        </span>
      ) : error ? (
        <span className="text-[var(--status-red)]">{error}</span>
      ) : (
        <span>checking...</span>
      )}
    </div>
  );
}
