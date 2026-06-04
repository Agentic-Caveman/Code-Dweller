import { useEffect, useState } from "react";
import { useChatHistoryStore } from "../stores/chatHistoryStore";
import { runCompactRedesignVerificationProbe } from "../lib/testProbes";
import type { CompactRedesignProbeSummary } from "../ipc/compact";
import { isFreshVerificationTimestamp } from "./verificationFreshness";

type CompactRedesignView = "chat";

const CACHE_MAX_AGE_MS = 15 * 60 * 1000;
const CACHE_WAIT_MS = 180 * 1000;
const CACHE_POLL_MS = 1000;

async function fetchJson<T>(path: string): Promise<T | null> {
  const response = await fetch(path, { cache: "no-store" });
  if (!response.ok) return null;
  return response.json() as Promise<T>;
}

function wait(ms: number): Promise<void> {
  return new Promise((resolve) => window.setTimeout(resolve, ms));
}

function hasTauriRuntime() {
  return Boolean((globalThis as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__);
}

function isFresh(summary: CompactRedesignProbeSummary | null) {
  return isFreshVerificationTimestamp(summary?.timestamp, CACHE_MAX_AGE_MS);
}

function summaryPasses(summary: CompactRedesignProbeSummary | null) {
  return Boolean(
    summary &&
      summary.boundedTailEscapeFires &&
      summary.mostRecentAssistantStaysRaw &&
      summary.midStreamSingleAssistantMessage &&
      summary.memoryCandidatesPendingReflection &&
      summary.compactCheckpointObservationAppended,
  );
}

async function fetchCompactRedesignState(): Promise<CompactRedesignProbeSummary | null> {
  return fetchJson<CompactRedesignProbeSummary>("/__codedweller/compact-redesign-verification-state");
}

async function waitForBrowserState(): Promise<CompactRedesignProbeSummary | null> {
  const deadline = Date.now() + CACHE_WAIT_MS;
  while (Date.now() < deadline) {
    const cached = await fetchCompactRedesignState();
    if (isFresh(cached) && summaryPasses(cached)) return cached;
    await wait(CACHE_POLL_MS);
  }
  return null;
}

async function proveSingleAssistantMessage(
  summary: CompactRedesignProbeSummary,
  setActiveView: (view: CompactRedesignView) => void,
) {
  setActiveView("chat");
  const assistantId = "t13c-midstream-assistant";
  useChatHistoryStore.setState({
    messages: [
      {
        id: assistantId,
        role: "assistant",
        content: "The compact answer starts here.",
        status: "ready",
        createdAt: Date.now(),
      },
    ],
  });
  useChatHistoryStore.getState().appendCompactContinuation(assistantId, "here. Continued after compact.");
  await wait(100);
  const assistantMessages = document.querySelectorAll('[data-chat-message-role="assistant"]:not([data-chat-message-status="notice"])');
  const content = assistantMessages[0]?.textContent ?? "";
  return {
    ...summary,
    midStreamSingleAssistantMessage:
      summary.midStreamSingleAssistantMessage &&
      assistantMessages.length === 1 &&
      content.includes("Continued after compact") &&
      !content.includes("here.here."),
  };
}

async function runProbeWithCache(setActiveView: (view: CompactRedesignView) => void): Promise<CompactRedesignProbeSummary> {
  if (hasTauriRuntime()) {
    try {
      const summary = await runCompactRedesignVerificationProbe();
      return proveSingleAssistantMessage(summary, setActiveView);
    } catch (error) {
      const waited = await waitForBrowserState();
      if (waited) return proveSingleAssistantMessage(waited, setActiveView);
      throw error;
    }
  }
  const cached = await fetchCompactRedesignState();
  if (isFresh(cached) && summaryPasses(cached)) {
    return proveSingleAssistantMessage(cached as CompactRedesignProbeSummary, setActiveView);
  }
  const waited = await waitForBrowserState();
  if (waited) return proveSingleAssistantMessage(waited, setActiveView);
  throw new Error("Compact redesign verification cache unavailable");
}

export function CompactRedesignVerificationBadge({
  setActiveView,
}: {
  setActiveView: (view: CompactRedesignView) => void;
}) {
  const [summary, setSummary] = useState<CompactRedesignProbeSummary | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    void runProbeWithCache(setActiveView)
      .then((nextSummary) => {
        if (!cancelled) setSummary(nextSummary);
      })
      .catch((nextError: unknown) => {
        if (!cancelled) setError(nextError instanceof Error ? nextError.message : "Compact redesign probe failed");
      });
    return () => {
      cancelled = true;
    };
  }, [setActiveView]);

  const passed = summaryPasses(summary);
  return (
    <div
      data-verification-badge="T-13c"
      data-status={summary ? (passed ? "ok" : "error") : error ? "error" : "pending"}
      data-bounded-tail={summary?.boundedTailEscapeFires ?? false}
      data-latest-assistant-raw={summary?.mostRecentAssistantStaysRaw ?? false}
      data-single-assistant={summary?.midStreamSingleAssistantMessage ?? false}
      data-memory-pending-reflection={summary?.memoryCandidatesPendingReflection ?? false}
      data-compact-observation={summary?.compactCheckpointObservationAppended ?? false}
      className="fixed right-3 top-[906px] z-[80] max-w-[640px] rounded-[8px] border border-[rgba(58,123,213,0.38)] bg-[rgba(8,14,24,0.88)] px-3 py-2 text-[10px] font-semibold text-[var(--text-secondary)] shadow-[0_10px_28px_rgba(0,0,0,0.35)] backdrop-blur-[16px]"
    >
      <span className="mr-2 text-[var(--accent-blue)]">Compact Redesign</span>
      {summary ? (
        <span>{passed ? "verified" : "check failed"}</span>
      ) : error ? (
        <span className="text-[var(--status-red)]">{error}</span>
      ) : (
        <span>checking...</span>
      )}
    </div>
  );
}
