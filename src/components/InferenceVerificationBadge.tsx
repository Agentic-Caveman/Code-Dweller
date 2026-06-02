import { useEffect, useState } from "react";
import {
  createInferenceRequestId,
  inferenceClearFrontierProbeRoute,
  inferenceGetStatus,
  inferencePrepareFrontierProbeRoute,
  inferencePrepareProbeModel,
  inferenceSetContextUsed,
  inferenceUnloadProbeModel,
  recordInferenceProbeSummary,
  type InferenceProbeSummary,
} from "../ipc/inference";
import { useInferenceStreamStore, type InferenceStreamRun } from "../stores/inferenceStreamStore";

const CACHE_MAX_AGE_MS = 15 * 60 * 1000;
const CACHE_WAIT_MS = 180 * 1000;
const CACHE_POLL_MS = 1000;

type SidecarProbeState = {
  timestamp?: string | null;
  randomPorts?: boolean;
  healthReadyBeforeModelLoaded?: boolean;
  unloadKilledSidecar?: boolean;
  orphanProcessRunning?: boolean;
  processCrashEmitted?: boolean;
  modelLoadFailedEmitted?: boolean;
};

async function fetchBrowserInferenceState(): Promise<InferenceProbeSummary | null> {
  const response = await fetch("/__codedweller/inference-verification-state", {
    cache: "no-store",
  });
  if (!response.ok) return null;
  return response.json() as Promise<InferenceProbeSummary>;
}

async function fetchBrowserSidecarState(): Promise<SidecarProbeState | null> {
  const response = await fetch("/__codedweller/sidecar-verification-state", {
    cache: "no-store",
  });
  if (!response.ok) return null;
  return response.json() as Promise<SidecarProbeState>;
}

function isFresh(summary: InferenceProbeSummary | null) {
  if (!summary?.timestamp) return false;
  const timestamp = Date.parse(summary.timestamp);
  return Number.isFinite(timestamp) && Date.now() - timestamp < CACHE_MAX_AGE_MS;
}

function sidecarStateIsReady(summary: SidecarProbeState | null) {
  if (!summary?.timestamp) return false;
  const timestamp = Date.parse(summary.timestamp);
  return Boolean(
    Number.isFinite(timestamp) &&
      Date.now() - timestamp < CACHE_MAX_AGE_MS &&
      summary.randomPorts &&
      summary.healthReadyBeforeModelLoaded &&
      summary.unloadKilledSidecar &&
      !summary.orphanProcessRunning &&
      summary.processCrashEmitted &&
      summary.modelLoadFailedEmitted,
  );
}

function summaryPasses(summary: InferenceProbeSummary | null) {
  return Boolean(
    summary &&
      summary.statusBeforeLoadedCorrect &&
      summary.statusAfterLoadedCorrect &&
      summary.streamedTokensProgressively &&
      summary.localDoneReceived &&
      summary.cancelClean &&
      summary.partialResponsePreserved &&
      summary.noErrorOnCancel &&
      summary.requestIdSubscribedBeforeCommand &&
      summary.frontierRouteUsed &&
      summary.modelLoadedEventInLog &&
      summary.contextSetCorrect &&
      summary.localTokenCount > 0 &&
      summary.cancelTokenCount > 0 &&
      summary.frontierTokenCount > 0,
  );
}

function wait(ms: number): Promise<void> {
  return new Promise((resolve) => window.setTimeout(resolve, ms));
}

async function waitForBrowserInferenceState(): Promise<InferenceProbeSummary | null> {
  const deadline = Date.now() + CACHE_WAIT_MS;
  while (Date.now() < deadline) {
    const cached = await fetchBrowserInferenceState();
    if (isFresh(cached)) return cached;
    await wait(CACHE_POLL_MS);
  }
  return null;
}

async function waitForSidecarProbeReadiness(): Promise<void> {
  const deadline = Date.now() + CACHE_WAIT_MS;
  while (Date.now() < deadline) {
    if (sidecarStateIsReady(await fetchBrowserSidecarState())) return;
    await wait(CACHE_POLL_MS);
  }
}

function localRunPassed(run: InferenceStreamRun) {
  return Boolean(
    run.done &&
      run.done.route === "local" &&
      run.tokenCount > 0 &&
      run.firstTokenAt &&
      run.doneAt &&
      run.firstTokenAt <= run.doneAt,
  );
}

async function runNativeInferenceProbe(): Promise<InferenceProbeSummary> {
  const stream = useInferenceStreamStore.getState();
  let modelId: string | null = null;
  let frontierPrepared = false;

  try {
    await waitForSidecarProbeReadiness();
    await inferenceUnloadProbeModel().catch(() => undefined);
    const before = await inferenceGetStatus();
    const statusBeforeLoadedCorrect = !before.loaded && before.contextMax === 0;

    const prepared = await inferencePrepareProbeModel();
    modelId = prepared.modelId;
    const after = await inferenceGetStatus();
    const statusAfterLoadedCorrect =
      after.loaded &&
      after.route === "local" &&
      after.contextMax === prepared.contextMax &&
      after.contextMax > 0;

    const localRun = await stream.startStream(
      [{ role: "user", content: "Reply with a short sentence about a cave." }],
      { maxTokens: 24, temperature: 0 },
      createInferenceRequestId("t05b-local"),
    );

    const cancelRun = await stream.startStream(
      [{ role: "user", content: "Count from one to fifty, one number per phrase, and keep going." }],
      { maxTokens: 96, temperature: 0 },
      createInferenceRequestId("t05b-cancel"),
      { cancelOnFirstToken: true },
    );

    const contextStatus = await inferenceSetContextUsed(123);

    await inferencePrepareFrontierProbeRoute();
    frontierPrepared = true;
    const frontierRun = await stream.startStream(
      [{ role: "user", content: "Return frontier-ok." }],
      { maxTokens: 8, temperature: 0 },
      createInferenceRequestId("t05b-frontier"),
    );
    const frontierResult = await inferenceClearFrontierProbeRoute({
      requestId: frontierRun.requestId,
      tokenCount: frontierRun.tokenCount,
      content: frontierRun.content,
      finishReason: frontierRun.done?.finishReason ?? null,
    });
    frontierPrepared = false;

    const summary = await recordInferenceProbeSummary({
      chunk: "T-05b",
      dataRoot: null,
      modelId,
      statusBeforeLoadedCorrect,
      statusAfterLoadedCorrect,
      streamedTokensProgressively: localRunPassed(localRun),
      localDoneReceived: Boolean(localRun.done && localRun.done.route === "local"),
      cancelClean: cancelRun.done?.finishReason === "abort",
      partialResponsePreserved:
        cancelRun.tokenCount > 0 ||
        (cancelRun.done?.contentLength ?? 0) > 0 ||
        (cancelRun.done?.reasoningLength ?? 0) > 0,
      noErrorOnCancel: cancelRun.errors.length === 0 && !cancelRun.error,
      requestIdSubscribedBeforeCommand:
        localRun.subscribedBeforeCommand &&
        cancelRun.subscribedBeforeCommand &&
        frontierRun.subscribedBeforeCommand,
      frontierRouteUsed:
        frontierRun.done?.route === "frontier" &&
        frontierResult.frontierRouteUsed &&
        frontierResult.providerHit &&
        frontierResult.content.includes("frontier-ok"),
      modelLoadedEventInLog: false,
      contextSetCorrect: contextStatus.contextUsed === 123 && contextStatus.contextMax === after.contextMax,
      localTokenCount: localRun.tokenCount,
      cancelTokenCount: cancelRun.tokenCount,
      frontierTokenCount: frontierRun.tokenCount,
      timestamp: null,
    });

    return summary;
  } finally {
    if (frontierPrepared) {
      await inferenceClearFrontierProbeRoute({
        requestId: createInferenceRequestId("t05b-frontier-cleanup"),
        tokenCount: 0,
        content: "",
        finishReason: null,
      }).catch(() => undefined);
    }
    await inferenceUnloadProbeModel().catch(() => undefined);
  }
}

async function runInferenceProbeWithCache(): Promise<InferenceProbeSummary> {
  const cached = await fetchBrowserInferenceState();
  if (isFresh(cached) && summaryPasses(cached)) return cached as InferenceProbeSummary;
  try {
    return await runNativeInferenceProbe();
  } catch (error) {
    const waited = await waitForBrowserInferenceState();
    if (waited) return waited;
    throw error;
  }
}

type InferenceProbeGlobal = typeof globalThis & {
  __codeDwellerInferenceProbePromise?: Promise<InferenceProbeSummary> | null;
  __codeDwellerInferenceProbeStartedAt?: number;
};

async function runSharedInferenceProbe(): Promise<InferenceProbeSummary> {
  const cached = await fetchBrowserInferenceState();
  const host = globalThis as InferenceProbeGlobal;
  if (isFresh(cached) && summaryPasses(cached)) return cached as InferenceProbeSummary;
  if (
    host.__codeDwellerInferenceProbePromise &&
    Date.now() - (host.__codeDwellerInferenceProbeStartedAt ?? 0) < CACHE_WAIT_MS
  ) {
    return host.__codeDwellerInferenceProbePromise;
  }
  host.__codeDwellerInferenceProbeStartedAt = Date.now();
  const promise = runInferenceProbeWithCache().catch(async (error: unknown) => {
    const cached = await waitForBrowserInferenceState();
    if (cached) return cached;
    throw error;
  });
  host.__codeDwellerInferenceProbePromise = promise.catch((error: unknown) => {
    host.__codeDwellerInferenceProbePromise = null;
    host.__codeDwellerInferenceProbeStartedAt = 0;
    throw error;
  });
  return host.__codeDwellerInferenceProbePromise;
}

export function InferenceVerificationBadge() {
  const [summary, setSummary] = useState<InferenceProbeSummary | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    void runSharedInferenceProbe()
      .then((nextSummary) => {
        if (!cancelled) setSummary(nextSummary);
      })
      .catch((nextError: unknown) => {
        if (!cancelled) {
          setError(nextError instanceof Error ? nextError.message : "Inference probe failed");
        }
      });
    return () => {
      cancelled = true;
    };
  }, []);

  const passed = summaryPasses(summary);

  return (
    <div
      data-verification-badge="T-05b"
      data-status={summary ? (passed ? "ok" : "error") : error ? "error" : "pending"}
      data-progressive={summary?.streamedTokensProgressively ?? false}
      data-cancel-clean={summary?.cancelClean ?? false}
      data-no-error-on-cancel={summary?.noErrorOnCancel ?? false}
      data-status-before={summary?.statusBeforeLoadedCorrect ?? false}
      data-status-after={summary?.statusAfterLoadedCorrect ?? false}
      data-request-race={summary?.requestIdSubscribedBeforeCommand ?? false}
      data-frontier-route={summary?.frontierRouteUsed ?? false}
      data-model-loaded-log={summary?.modelLoadedEventInLog ?? false}
      data-context-set={summary?.contextSetCorrect ?? false}
      className="fixed right-3 top-[248px] z-[80] max-w-[460px] rounded-[8px] border border-[rgba(201,168,76,0.38)] bg-[rgba(8,14,24,0.88)] px-3 py-2 text-[10px] font-semibold text-[var(--text-secondary)] shadow-[0_10px_28px_rgba(0,0,0,0.35)] backdrop-blur-[16px]"
    >
      <span className="mr-2 text-[var(--accent-gold)]">Inference</span>
      {summary ? (
        <span>
          local {summary.localTokenCount} · cancel {summary.cancelTokenCount} · frontier {summary.frontierTokenCount} ·{" "}
          {passed ? "verified" : "incomplete"}
        </span>
      ) : error ? (
        <span className="text-[var(--status-red)]">{error}</span>
      ) : (
        <span>checking...</span>
      )}
    </div>
  );
}
