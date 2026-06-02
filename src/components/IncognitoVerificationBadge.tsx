import { useEffect, useState } from "react";
import { useChatStore } from "../stores/chatStore";
import type { IncognitoProbeSummary } from "../ipc/incognito";
import { isFreshVerificationTimestamp } from "./verificationFreshness";

const CACHE_MAX_AGE_MS = 15 * 60 * 1000;
const CACHE_WAIT_MS = 180 * 1000;
const CACHE_POLL_MS = 1000;

async function fetchJson<T>(path: string): Promise<T | null> {
  const response = await fetch(path, { cache: "no-store" });
  if (!response.ok) return null;
  return response.json() as Promise<T>;
}

async function fetchBrowserIncognitoState(): Promise<IncognitoProbeSummary | null> {
  return fetchJson<IncognitoProbeSummary>("/__codedweller/incognito-verification-state");
}

function wait(ms: number): Promise<void> {
  return new Promise((resolve) => window.setTimeout(resolve, ms));
}

function isFresh(summary: IncognitoProbeSummary | null) {
  return isFreshVerificationTimestamp(summary?.timestamp, CACHE_MAX_AGE_MS);
}

function summaryPasses(summary: IncognitoProbeSummary | null) {
  return Boolean(
    summary &&
      summary.noSessionFileWritten &&
      summary.knowledgeWriteBlocked &&
      summary.rendererMemoryBlocked &&
      summary.rustMemoryRejected &&
      summary.taskDeletedNotArchived &&
      summary.visualIndicatorRendered &&
      summary.systemMessageInjected &&
      summary.zeroWindowBridgeCalls &&
      summary.typedCommandsOnly,
  );
}

async function waitForFreshCache<T extends { timestamp?: string | null }>(
  path: string,
  passes: (summary: T | null) => boolean,
  maxWaitMs = CACHE_WAIT_MS,
): Promise<T | null> {
  const deadline = Date.now() + maxWaitMs;
  while (Date.now() < deadline) {
    const cached = await fetchJson<T>(path);
    if (cached?.timestamp && isFreshVerificationTimestamp(cached.timestamp, CACHE_MAX_AGE_MS) && passes(cached)) {
      return cached;
    }
    await wait(CACHE_POLL_MS);
  }
  return null;
}

async function waitForSessionReadiness() {
  await waitForFreshCache<{ timestamp?: string; persistsAcrossRestart?: boolean; tokenCounterRebasedOnSwitch?: boolean }>(
    "/__codedweller/session-verification-state",
    (summary) => Boolean(summary?.persistsAcrossRestart && summary.tokenCounterRebasedOnSwitch),
    120_000,
  );
}

async function waitForBrowserIncognitoState(): Promise<IncognitoProbeSummary | null> {
  const deadline = Date.now() + CACHE_WAIT_MS;
  while (Date.now() < deadline) {
    const cached = await fetchBrowserIncognitoState();
    if (isFresh(cached)) return cached;
    await wait(CACHE_POLL_MS);
  }
  return null;
}

async function runProbeWithCache(): Promise<IncognitoProbeSummary> {
  const cached = await fetchBrowserIncognitoState();
  if (isFresh(cached) && summaryPasses(cached)) return cached as IncognitoProbeSummary;
  try {
    await waitForSessionReadiness();
    return await useChatStore.getState().runIncognitoVerificationProbe();
  } catch (error) {
    const waited = await waitForBrowserIncognitoState();
    if (waited) return waited;
    throw error;
  }
}

let incognitoProbePromise: Promise<IncognitoProbeSummary> | null = null;
let incognitoProbeStartedAt = 0;

async function runSharedProbe(): Promise<IncognitoProbeSummary> {
  const cached = await fetchBrowserIncognitoState();
  if (isFresh(cached) && summaryPasses(cached)) return cached as IncognitoProbeSummary;
  if (incognitoProbePromise && Date.now() - incognitoProbeStartedAt < CACHE_WAIT_MS) {
    return incognitoProbePromise;
  }
  incognitoProbeStartedAt = Date.now();
  incognitoProbePromise = runProbeWithCache().catch(async (error: unknown) => {
    const cached = await waitForBrowserIncognitoState();
    if (cached) return cached;
    throw error;
  });
  incognitoProbePromise = incognitoProbePromise.catch((error: unknown) => {
    incognitoProbePromise = null;
    incognitoProbeStartedAt = 0;
    throw error;
  });
  return incognitoProbePromise;
}

export function IncognitoVerificationBadge() {
  const [summary, setSummary] = useState<IncognitoProbeSummary | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    void runSharedProbe()
      .then((nextSummary) => {
        if (!cancelled) setSummary(nextSummary);
      })
      .catch((nextError: unknown) => {
        if (!cancelled) setError(nextError instanceof Error ? nextError.message : "Incognito probe failed");
      });
    return () => {
      cancelled = true;
    };
  }, []);

  const passed = summaryPasses(summary);

  return (
    <div
      data-verification-badge="T-09b"
      data-status={summary ? (passed ? "ok" : "error") : error ? "error" : "pending"}
      data-no-session-file={summary?.noSessionFileWritten ?? false}
      data-knowledge-blocked={summary?.knowledgeWriteBlocked ?? false}
      data-renderer-memory-blocked={summary?.rendererMemoryBlocked ?? false}
      data-rust-memory-rejected={summary?.rustMemoryRejected ?? false}
      data-task-deleted={summary?.taskDeletedNotArchived ?? false}
      data-visual-indicator={summary?.visualIndicatorRendered ?? false}
      data-system-message={summary?.systemMessageInjected ?? false}
      data-zero-window-bridge={summary?.zeroWindowBridgeCalls ?? false}
      data-typed-commands={summary?.typedCommandsOnly ?? false}
      className="fixed right-3 top-[580px] z-[80] max-w-[560px] rounded-[8px] border border-[rgba(148,176,212,0.38)] bg-[rgba(8,14,24,0.88)] px-3 py-2 text-[10px] font-semibold text-[var(--text-secondary)] shadow-[0_10px_28px_rgba(0,0,0,0.35)] backdrop-blur-[16px]"
    >
      <span className="mr-2 text-[var(--text-primary)]">Incognito</span>
      {summary ? (
        <span>
          files {summary.sessionFilesBefore}/{summary.sessionFilesAfter} · {passed ? "verified" : "check failed"}
        </span>
      ) : error ? (
        <span className="text-[var(--status-red)]">{error}</span>
      ) : (
        <span>checking...</span>
      )}
    </div>
  );
}
