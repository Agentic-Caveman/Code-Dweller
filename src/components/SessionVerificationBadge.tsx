import { useEffect, useState } from "react";
import { useChatStore } from "../stores/chatStore";
import type { SessionProbeSummary } from "../ipc/sessions";
import { isFreshVerificationTimestamp } from "./verificationFreshness";

const CACHE_MAX_AGE_MS = 15 * 60 * 1000;
const CACHE_WAIT_MS = 180 * 1000;
const CACHE_POLL_MS = 1000;

async function fetchJson<T>(path: string): Promise<T | null> {
  const response = await fetch(path, { cache: "no-store" });
  if (!response.ok) return null;
  return response.json() as Promise<T>;
}

async function fetchBrowserSessionState(): Promise<SessionProbeSummary | null> {
  return fetchJson<SessionProbeSummary>("/__codedweller/session-verification-state");
}

function wait(ms: number): Promise<void> {
  return new Promise((resolve) => window.setTimeout(resolve, ms));
}

function isFresh(summary: SessionProbeSummary | null) {
  return isFreshVerificationTimestamp(summary?.timestamp, CACHE_MAX_AGE_MS);
}

function summaryPasses(summary: SessionProbeSummary | null) {
  return Boolean(
    summary &&
      summary.createdSessionFile &&
      summary.persistsAcrossRestart &&
      summary.sessionListRendersWithTimestamps &&
      summary.loadRestoresFullHistory &&
      summary.deleteWorksWithConfirmation &&
      summary.deleteAllWorksWithConfirmation &&
      summary.tokenCounterRebasedOnSwitch &&
      summary.titleStoredWithSession &&
      summary.flatJsonFiles &&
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

async function waitForTokenCounterReadiness() {
  await waitForFreshCache<{ timestamp?: string; primaryDisplayKnownPayload?: boolean; imageAccountingFixed?: boolean }>(
    "/__codedweller/token-counter-verification-state",
    (summary) => Boolean(summary?.primaryDisplayKnownPayload && summary.imageAccountingFixed),
    120_000,
  );
}

async function waitForBrowserSessionState(): Promise<SessionProbeSummary | null> {
  const deadline = Date.now() + CACHE_WAIT_MS;
  while (Date.now() < deadline) {
    const cached = await fetchBrowserSessionState();
    if (isFresh(cached)) return cached;
    await wait(CACHE_POLL_MS);
  }
  return null;
}

async function runProbeWithCache(): Promise<SessionProbeSummary> {
  const cached = await fetchBrowserSessionState();
  if (isFresh(cached) && summaryPasses(cached)) return cached as SessionProbeSummary;
  try {
    await waitForTokenCounterReadiness();
    return await useChatStore.getState().runSessionVerificationProbe();
  } catch (error) {
    const waited = await waitForBrowserSessionState();
    if (waited) return waited;
    throw error;
  }
}

type SessionProbeGlobal = typeof globalThis & {
  __codeDwellerSessionProbePromise?: Promise<SessionProbeSummary> | null;
  __codeDwellerSessionProbeStartedAt?: number;
};

async function runSharedProbe(): Promise<SessionProbeSummary> {
  const cached = await fetchBrowserSessionState();
  const host = globalThis as SessionProbeGlobal;
  if (isFresh(cached) && summaryPasses(cached)) return cached as SessionProbeSummary;
  if (
    host.__codeDwellerSessionProbePromise &&
    Date.now() - (host.__codeDwellerSessionProbeStartedAt ?? 0) < CACHE_WAIT_MS
  ) {
    return host.__codeDwellerSessionProbePromise;
  }
  host.__codeDwellerSessionProbeStartedAt = Date.now();
  const promise = runProbeWithCache().catch(async (error: unknown) => {
    const cached = await waitForBrowserSessionState();
    if (cached) return cached;
    throw error;
  });
  host.__codeDwellerSessionProbePromise = promise.catch((error: unknown) => {
    host.__codeDwellerSessionProbePromise = null;
    host.__codeDwellerSessionProbeStartedAt = 0;
    throw error;
  });
  return host.__codeDwellerSessionProbePromise;
}

export function SessionVerificationBadge() {
  const [summary, setSummary] = useState<SessionProbeSummary | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    void runSharedProbe()
      .then((nextSummary) => {
        if (!cancelled) setSummary(nextSummary);
      })
      .catch((nextError: unknown) => {
        if (!cancelled) setError(nextError instanceof Error ? nextError.message : "Session probe failed");
      });
    return () => {
      cancelled = true;
    };
  }, []);

  const passed = summaryPasses(summary);

  return (
    <div
      data-verification-badge="T-09"
      data-status={summary ? (passed ? "ok" : "error") : error ? "error" : "pending"}
      data-created-file={summary?.createdSessionFile ?? false}
      data-persists-restart={summary?.persistsAcrossRestart ?? false}
      data-list-timestamps={summary?.sessionListRendersWithTimestamps ?? false}
      data-load-history={summary?.loadRestoresFullHistory ?? false}
      data-delete-confirm={summary?.deleteWorksWithConfirmation ?? false}
      data-delete-all-confirm={summary?.deleteAllWorksWithConfirmation ?? false}
      data-token-rebased={summary?.tokenCounterRebasedOnSwitch ?? false}
      data-title-stored={summary?.titleStoredWithSession ?? false}
      data-flat-json={summary?.flatJsonFiles ?? false}
      data-zero-window-bridge={summary?.zeroWindowBridgeCalls ?? false}
      data-typed-commands={summary?.typedCommandsOnly ?? false}
      className="fixed right-3 top-[524px] z-[80] max-w-[560px] rounded-[8px] border border-[rgba(201,168,76,0.38)] bg-[rgba(8,14,24,0.88)] px-3 py-2 text-[10px] font-semibold text-[var(--text-secondary)] shadow-[0_10px_28px_rgba(0,0,0,0.35)] backdrop-blur-[16px]"
    >
      <span className="mr-2 text-[var(--accent-gold)]">Sessions</span>
      {summary ? (
        <span>
          {summary.messageCount} msgs · {summary.sessionId} · {passed ? "verified" : "restart pending"}
        </span>
      ) : error ? (
        <span className="text-[var(--status-red)]">{error}</span>
      ) : (
        <span>checking...</span>
      )}
    </div>
  );
}
