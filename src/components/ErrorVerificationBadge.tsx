import { useEffect, useState } from "react";
import {
  emitRapidTestErrors,
  recordErrorProbe,
  type ErrorBurstResult,
  type ErrorToastProbeSummary,
} from "../ipc/executionStream";

const T03_TOAST_SELECTOR = "[data-error-code^=\"T03_RAPID_ERROR_\"]";
const READY_EVENT = "codedweller:error-notification-ready";

async function fetchBrowserErrorState(): Promise<ErrorToastProbeSummary> {
  const response = await fetch("/__codedweller/error-verification-state", {
    cache: "no-store",
  });
  if (!response.ok) {
    throw new Error(`Error verification bridge returned ${response.status}`);
  }
  return response.json() as Promise<ErrorToastProbeSummary>;
}

function wait(ms: number) {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

async function waitForToastCount(expected: number, timeoutMs: number) {
  const started = Date.now();
  while (Date.now() - started < timeoutMs) {
    const count = document.querySelectorAll(T03_TOAST_SELECTOR).length;
    if (count === expected) return true;
    await wait(100);
  }
  return document.querySelectorAll(T03_TOAST_SELECTOR).length === expected;
}

async function waitForErrorNotificationReady(timeoutMs: number) {
  if (document.body.dataset.errorNotificationReady === "true") return true;
  return new Promise<boolean>((resolve) => {
    const timeout = window.setTimeout(() => {
      window.removeEventListener(READY_EVENT, onReady);
      resolve(document.body.dataset.errorNotificationReady === "true");
    }, timeoutMs);
    const onReady = () => {
      window.clearTimeout(timeout);
      window.removeEventListener(READY_EVENT, onReady);
      resolve(true);
    };
    window.addEventListener(READY_EVENT, onReady, { once: true });
  });
}

async function runTauriErrorProbe(): Promise<ErrorToastProbeSummary> {
  await waitForErrorNotificationReady(2500);
  const burst: ErrorBurstResult = await emitRapidTestErrors();
  const stackRendered = await waitForToastCount(3, 2500);
  const firstDismiss = document.querySelector<HTMLButtonElement>(`${T03_TOAST_SELECTOR} [data-error-dismiss]`);
  firstDismiss?.click();
  const manualDismissed = await waitForToastCount(2, 1500);
  await wait(8400);
  const autoDismissed = stackRendered && document.querySelectorAll(T03_TOAST_SELECTOR).length === 0;
  const independentDismiss = stackRendered && manualDismissed && autoDismissed;

  const summary: ErrorToastProbeSummary = {
    chunk: "T-03",
    dataRoot: burst.dataRoot,
    codes: burst.codes,
    executionLogMatches: burst.executionLogMatches,
    errorsLogMatches: burst.errorsLogMatches,
    errorsLogNonErrorEvents: burst.errorsLogNonErrorEvents,
    stackRendered,
    manualDismissed,
    autoDismissed,
    independentDismiss,
    eventSystem: "tauri:event",
    timestamp: new Date().toISOString(),
  };
  await recordErrorProbe(summary);
  return summary;
}

let errorProbePromise: Promise<ErrorToastProbeSummary> | null = null;

function runSharedErrorProbe(): Promise<ErrorToastProbeSummary> {
  errorProbePromise ??= runTauriErrorProbe().catch(() => fetchBrowserErrorState());
  return errorProbePromise;
}

export function ErrorVerificationBadge() {
  const [summary, setSummary] = useState<ErrorToastProbeSummary | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    void runSharedErrorProbe()
      .then((nextSummary) => {
        if (!cancelled) setSummary(nextSummary);
      })
      .catch((nextError: unknown) => {
        if (!cancelled) setError(nextError instanceof Error ? nextError.message : "Error probe failed");
      });
    return () => {
      cancelled = true;
    };
  }, []);

  return (
    <div
      data-verification-badge="T-03"
      data-status={summary ? "ok" : error ? "error" : "pending"}
      data-stack-rendered={summary?.stackRendered ?? false}
      data-manual-dismissed={summary?.manualDismissed ?? false}
      data-auto-dismissed={summary?.autoDismissed ?? false}
      data-errors-log-matches={summary?.errorsLogMatches ?? 0}
      data-execution-log-matches={summary?.executionLogMatches ?? 0}
      className="fixed right-3 top-[112px] z-[80] max-w-[380px] rounded-[8px] border border-[rgba(217,85,85,0.38)] bg-[rgba(8,14,24,0.88)] px-3 py-2 text-[10px] font-semibold text-[var(--text-secondary)] shadow-[0_10px_28px_rgba(0,0,0,0.35)] backdrop-blur-[16px]"
    >
      <span className="mr-2 text-[var(--status-red)]">Errors</span>
      {summary ? (
        <span>
          toasts {summary.stackRendered ? "yes" : "no"} · manual {summary.manualDismissed ? "yes" : "no"} · auto{" "}
          {summary.autoDismissed ? "yes" : "no"} · logs {summary.executionLogMatches}/{summary.errorsLogMatches}
        </span>
      ) : error ? (
        <span className="text-[var(--status-red)]">{error}</span>
      ) : (
        <span>checking...</span>
      )}
    </div>
  );
}
