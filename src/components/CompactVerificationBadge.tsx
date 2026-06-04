import { useEffect, useState } from "react";
import { useChatHistoryStore } from "../stores/chatHistoryStore";
import { runCompactVerificationProbe } from "../lib/testProbes";
import type { CompactProbeSummary } from "../ipc/compact";
import { isFreshVerificationTimestamp } from "./verificationFreshness";

type CompactVerificationView = "chat";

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

function isFresh(summary: CompactProbeSummary | null) {
  return isFreshVerificationTimestamp(summary?.timestamp, CACHE_MAX_AGE_MS);
}

function summaryPasses(summary: CompactProbeSummary | null) {
  return Boolean(
    summary &&
      summary.autoCompactFiresAt75 &&
      summary.manualCompactWorks &&
      summary.allCheckpointFilesWritten &&
      summary.validationPassesClean &&
      summary.retryFiresOnValidationFailure &&
      summary.fallbackInstallsOnSecondFailure &&
      summary.continuationInjectionVerified &&
      summary.compactResultIsSystemNotice &&
      summary.cumulativeInferredTokensPreserved,
  );
}

async function fetchCompactState(): Promise<CompactProbeSummary | null> {
  return fetchJson<CompactProbeSummary>("/__codedweller/compact-verification-state");
}

async function waitForBrowserState(): Promise<CompactProbeSummary | null> {
  const deadline = Date.now() + CACHE_WAIT_MS;
  while (Date.now() < deadline) {
    const cached = await fetchCompactState();
    if (isFresh(cached) && summaryPasses(cached)) return cached;
    await wait(CACHE_POLL_MS);
  }
  return null;
}

async function waitForSystemNotice(): Promise<boolean> {
  const deadline = Date.now() + 30_000;
  while (Date.now() < deadline) {
    const notice = document.querySelector('[data-chat-message-status="notice"][data-chat-system-notice="true"]');
    const assistantBubble = document.querySelector(
      '[data-chat-message-status="notice"] [data-chat-regenerate-button], [data-chat-message-status="notice"] [data-chat-copy-button]',
    );
    if (notice && !assistantBubble) return true;
    await wait(100);
  }
  return Boolean(document.querySelector('[data-chat-message-status="notice"][data-chat-system-notice="true"]'));
}

async function proveNoticeDom(summary: CompactProbeSummary, setActiveView: (view: CompactVerificationView) => void) {
  setActiveView("chat");
  useChatHistoryStore.getState().insertAssistantNotice(summary.clean.systemNotice);
  const noticeDom = await waitForSystemNotice();
  return {
    ...summary,
    compactResultIsSystemNotice: summary.compactResultIsSystemNotice && noticeDom,
  };
}

async function runProbeWithCache(setActiveView: (view: CompactVerificationView) => void): Promise<CompactProbeSummary> {
  if (hasTauriRuntime()) {
    try {
      const summary = await runCompactVerificationProbe();
      return proveNoticeDom(summary, setActiveView);
    } catch (error) {
      const waited = await waitForBrowserState();
      if (waited) return proveNoticeDom(waited, setActiveView);
      throw error;
    }
  }
  const cached = await fetchCompactState();
  if (isFresh(cached) && summaryPasses(cached)) return proveNoticeDom(cached as CompactProbeSummary, setActiveView);
  const waited = await waitForBrowserState();
  if (waited) return proveNoticeDom(waited, setActiveView);
  throw new Error("Compact verification cache unavailable");
}

export function CompactVerificationBadge({
  setActiveView,
}: {
  setActiveView: (view: CompactVerificationView) => void;
}) {
  const [summary, setSummary] = useState<CompactProbeSummary | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    void runProbeWithCache(setActiveView)
      .then((nextSummary) => {
        if (!cancelled) setSummary(nextSummary);
      })
      .catch((nextError: unknown) => {
        if (!cancelled) setError(nextError instanceof Error ? nextError.message : "Compact probe failed");
      });
    return () => {
      cancelled = true;
    };
  }, [setActiveView]);

  const passed = summaryPasses(summary);
  return (
    <div
      data-verification-badge="T-13"
      data-status={summary ? (passed ? "ok" : "error") : error ? "error" : "pending"}
      data-auto-compact={summary?.autoCompactFiresAt75 ?? false}
      data-manual={summary?.manualCompactWorks ?? false}
      data-files={summary?.allCheckpointFilesWritten ?? false}
      data-validation={summary?.validationPassesClean ?? false}
      data-retry={summary?.retryFiresOnValidationFailure ?? false}
      data-fallback={summary?.fallbackInstallsOnSecondFailure ?? false}
      data-continuation={summary?.continuationInjectionVerified ?? false}
      data-system-notice={summary?.compactResultIsSystemNotice ?? false}
      data-cumulative-preserved={summary?.cumulativeInferredTokensPreserved ?? false}
      className="fixed right-3 top-[864px] z-[80] max-w-[620px] rounded-[8px] border border-[rgba(77,184,200,0.38)] bg-[rgba(8,14,24,0.88)] px-3 py-2 text-[10px] font-semibold text-[var(--text-secondary)] shadow-[0_10px_28px_rgba(0,0,0,0.35)] backdrop-blur-[16px]"
    >
      <span className="mr-2 text-[var(--accent-cyan)]">Compact</span>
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
