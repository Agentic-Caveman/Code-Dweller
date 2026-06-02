import { useEffect, useState } from "react";
import {
  createInferenceRequestId,
  guardInferenceGenerate,
  inferenceClearFrontierProbeRoute,
  inferenceGenerate,
  inferenceGetStatus,
  inferencePrepareFrontierProbeRoute,
  inferenceSetContextUsed,
  listenTokenCount,
  recordTokenCounterProbeSummary,
  type TokenCountPayload,
  type TokenCounterProbeSummary,
} from "../ipc/inference";
import { listenExecutionEvents, type ExecutionEvent } from "../ipc/executionStream";
import { isFreshVerificationTimestamp } from "./verificationFreshness";

const CACHE_MAX_AGE_MS = 15 * 60 * 1000;
const CACHE_WAIT_MS = 180 * 1000;
const CACHE_POLL_MS = 1000;

type ChatCompletionProbeState = {
  timestamp?: string | null;
  copyEditRegenerateWork?: boolean;
  incognitoToggleWorks?: boolean;
  systemMessageInjected?: boolean;
  memoryBlockingActive?: boolean;
  sessionTitleAppearedImmediately?: boolean;
  titleInferenceCalls?: number;
  rightClickPasteSameSink?: boolean;
  smartPasteSinkHits?: number;
  zeroWindowBridgeCalls?: boolean;
  typedCommandsOnly?: boolean;
};

type CounterDomState = {
  contextSize: number;
  max: number;
  current: number;
  warning80: boolean;
  warning90: boolean;
  warningEvents: string;
  autoCompact: boolean;
  text: string;
};

async function fetchBrowserTokenCounterState(): Promise<TokenCounterProbeSummary | null> {
  const response = await fetch("/__codedweller/token-counter-verification-state", {
    cache: "no-store",
  });
  if (!response.ok) return null;
  return response.json() as Promise<TokenCounterProbeSummary>;
}

async function fetchChatCompletionState(): Promise<ChatCompletionProbeState | null> {
  const response = await fetch("/__codedweller/chat-completion-verification-state", {
    cache: "no-store",
  });
  if (!response.ok) return null;
  return response.json() as Promise<ChatCompletionProbeState>;
}

function wait(ms: number): Promise<void> {
  return new Promise((resolve) => window.setTimeout(resolve, ms));
}

function isFresh(summary: TokenCounterProbeSummary | null) {
  return isFreshVerificationTimestamp(summary?.timestamp, CACHE_MAX_AGE_MS);
}

function chatCompletionReady(summary: ChatCompletionProbeState | null) {
  return Boolean(
    summary &&
      isFreshVerificationTimestamp(summary.timestamp, CACHE_MAX_AGE_MS) &&
      summary.copyEditRegenerateWork &&
      summary.incognitoToggleWorks &&
      summary.systemMessageInjected &&
      summary.memoryBlockingActive &&
      summary.sessionTitleAppearedImmediately &&
      summary.titleInferenceCalls === 0 &&
      summary.rightClickPasteSameSink &&
      (summary.smartPasteSinkHits ?? 0) >= 2 &&
      summary.zeroWindowBridgeCalls &&
      summary.typedCommandsOnly,
  );
}

function summaryPasses(summary: TokenCounterProbeSummary | null) {
  return Boolean(
    summary &&
      summary.eventPayloadShapeCorrect &&
      summary.primaryDisplayKnownPayload &&
      summary.secondaryDisplayCumulativeSpend &&
      summary.warning80Fired &&
      summary.warning90Fired &&
      summary.warningsIndependent &&
      summary.guardBlocksOversizedPayload &&
      summary.autoCompactFiredAt75 &&
      summary.tokenCountPercentAbsent &&
      summary.reasoningExcludedFromAuthoritative &&
      summary.imageAccountingFixed &&
      summary.knownContextSize > 0 &&
      summary.knownContextMax > summary.knownContextSize &&
      summary.cumulativeSpend > 0,
  );
}

async function waitForBrowserTokenCounterState(): Promise<TokenCounterProbeSummary | null> {
  const deadline = Date.now() + CACHE_WAIT_MS;
  while (Date.now() < deadline) {
    const cached = await fetchBrowserTokenCounterState();
    if (isFresh(cached)) return cached;
    await wait(CACHE_POLL_MS);
  }
  return null;
}

async function waitForChatCompletionReadiness(): Promise<void> {
  const deadline = Date.now() + CACHE_WAIT_MS;
  while (Date.now() < deadline) {
    if (chatCompletionReady(await fetchChatCompletionState())) return;
    await wait(CACHE_POLL_MS);
  }
}

function readCounterDom(): CounterDomState | null {
  const counter = document.querySelector<HTMLElement>('[data-token-counter="composer"]');
  if (!counter) return null;
  return {
    contextSize: Number(counter.dataset.contextSize ?? 0),
    max: Number(counter.dataset.max ?? 0),
    current: Number(counter.dataset.current ?? 0),
    warning80: counter.getAttribute("data-warning-80") === "true",
    warning90: counter.getAttribute("data-warning-90") === "true",
    warningEvents: counter.dataset.warningEvents ?? "",
    autoCompact: counter.dataset.autoCompact === "true",
    text: counter.textContent ?? "",
  };
}

async function waitForCounterDom(
  predicate: (state: CounterDomState) => boolean,
  timeoutMs = 8000,
): Promise<CounterDomState | null> {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    const state = readCounterDom();
    if (state && predicate(state)) return state;
    await wait(100);
  }
  return readCounterDom();
}

async function runNativeTokenCounterProbe(): Promise<TokenCounterProbeSummary> {
  const tokenEvents: TokenCountPayload[] = [];
  const compactEvents: ExecutionEvent[] = [];
  let unlistenToken: (() => void) | null = null;
  let unlistenExecution: (() => void) | null = null;
  let frontierPrepared = false;
  let doneContentLength = 0;
  let doneFinishReason: string | null = null;

  try {
    await waitForChatCompletionReadiness();
    unlistenToken = await listenTokenCount((payload) => {
      tokenEvents.push(payload);
    });
    unlistenExecution = await listenExecutionEvents((event) => {
      if (event.type === "compactFired" && event.trigger === "auto") compactEvents.push(event);
    });

    await inferencePrepareFrontierProbeRoute();
    frontierPrepared = true;
    const status = await inferenceGetStatus();
    const contextMax = status.contextMax;

    const done = await inferenceGenerate(
      [{ role: "user", content: "Return frontier-ok." }],
      { maxTokens: 8, temperature: 0 },
      createInferenceRequestId("t08-spend"),
    );
    doneContentLength = done.contentLength;
    doneFinishReason = done.finishReason ?? null;

    const spendEvent = await waitForTokenEvent((event) => event.current > 0 && event.max === contextMax);
    const knownGuard = await guardInferenceGenerate(
      [{ role: "user", content: "T-08 known payload for context display." }],
      0,
      contextMax,
    );

    await inferenceSetContextUsed(knownGuard.payloadTokens);
    const knownEvent = await waitForTokenEvent(
      (event) => event.context_size === knownGuard.payloadTokens && event.max === contextMax,
    );
    const knownDom = await waitForCounterDom(
      (state) => state.contextSize === knownGuard.payloadTokens && state.max === contextMax,
    );

    const compactBefore = compactEvents.length;
    await inferenceSetContextUsed(Math.floor(contextMax * 0.7));
    await waitForCounterDom((state) => state.contextSize === Math.floor(contextMax * 0.7));
    await inferenceSetContextUsed(Math.floor(contextMax * 0.75));
    const autoCompactDom = await waitForCounterDom((state) => state.autoCompact);
    await wait(250);

    await inferenceSetContextUsed(Math.floor(contextMax * 0.7));
    await waitForCounterDom((state) => !state.warning80 && !state.warning90);
    await inferenceSetContextUsed(Math.floor(contextMax * 0.9));
    const warningDom = await waitForCounterDom(
      (state) => state.warning80 && state.warning90 && state.warningEvents.includes("80") && state.warningEvents.includes("90"),
    );

    const oversizedGuard = await guardInferenceGenerate(
      [{ role: "user", content: "x".repeat(contextMax * 4 + 32) }],
      0,
      contextMax,
    );
    const baseReasoningGuard = await guardInferenceGenerate(
      [{ role: "assistant", content: "visible answer" }],
      0,
      contextMax,
    );
    const reasoningGuard = await guardInferenceGenerate(
      [{ role: "assistant", content: "visible answer", reasoningContent: "r".repeat(4000) }],
      0,
      contextMax,
    );
    const textOnlyGuard = await guardInferenceGenerate([{ role: "user", content: "look" }], 0, contextMax);
    const imageGuard = await guardInferenceGenerate(
      [
        {
          role: "user",
          content: [
            { type: "text", text: "look" },
            { type: "image_url", image_url: { url: "data:image/png;base64,abc" } },
          ],
        },
      ],
      0,
      contextMax,
    );

    await inferenceSetContextUsed(0).catch(() => undefined);

    return recordTokenCounterProbeSummary({
      chunk: "T-08",
      dataRoot: null,
      eventPayloadShapeCorrect: Boolean(
        knownEvent &&
          typeof knownEvent.current === "number" &&
          typeof knownEvent.max === "number" &&
          typeof knownEvent.context_size === "number" &&
          typeof knownEvent.frontier_cost_usd === "number",
      ),
      primaryDisplayKnownPayload: Boolean(
        knownDom &&
          knownDom.contextSize === knownGuard.payloadTokens &&
          knownDom.max === contextMax &&
          knownDom.text.includes(`${knownGuard.payloadTokens.toLocaleString()} / ${contextMax.toLocaleString()}`),
      ),
      secondaryDisplayCumulativeSpend: Boolean(
        knownEvent &&
          knownDom &&
          knownDom.current === knownEvent.current &&
          knownDom.current > 0 &&
          knownDom.text.includes("processed"),
      ),
      warning80Fired: Boolean(warningDom?.warning80),
      warning90Fired: Boolean(warningDom?.warning90),
      warningsIndependent: Boolean(
        warningDom?.warningEvents.split(",").filter(Boolean).join(",") === "80,90",
      ),
      guardBlocksOversizedPayload: !oversizedGuard.allowed && oversizedGuard.payloadTokens >= contextMax,
      autoCompactFiredAt75: Boolean(
        autoCompactDom?.autoCompact && compactEvents.length > compactBefore,
      ),
      tokenCountPercentAbsent: tokenEvents.every((event) => !Object.prototype.hasOwnProperty.call(event, "percent")),
      reasoningExcludedFromAuthoritative:
        baseReasoningGuard.payloadTokens === reasoningGuard.payloadTokens,
      imageAccountingFixed: imageGuard.payloadTokens >= textOnlyGuard.payloadTokens + 500,
      knownContextSize: knownGuard.payloadTokens,
      knownContextMax: contextMax,
      cumulativeSpend: knownEvent?.current ?? spendEvent?.current ?? status.cumulativeInferredTokens ?? 0,
      timestamp: null,
    });
  } finally {
    unlistenToken?.();
    unlistenExecution?.();
    if (frontierPrepared) {
      await inferenceClearFrontierProbeRoute({
        requestId: createInferenceRequestId("t08-frontier-cleanup"),
        tokenCount: doneContentLength,
        content: doneContentLength > 0 ? "frontier-ok" : "",
        finishReason: doneFinishReason,
      }).catch(() => undefined);
    }
  }

  async function waitForTokenEvent(
    predicate: (event: TokenCountPayload) => boolean,
    timeoutMs = 8000,
  ): Promise<TokenCountPayload | null> {
    const deadline = Date.now() + timeoutMs;
    while (Date.now() < deadline) {
      const match = tokenEvents.find(predicate);
      if (match) return match;
      await wait(100);
    }
    return tokenEvents.find(predicate) ?? null;
  }
}

async function runTokenCounterProbeWithCache(): Promise<TokenCounterProbeSummary> {
  const cached = await fetchBrowserTokenCounterState();
  if (isFresh(cached) && summaryPasses(cached)) return cached as TokenCounterProbeSummary;
  try {
    return await runNativeTokenCounterProbe();
  } catch (error) {
    const waited = await waitForBrowserTokenCounterState();
    if (waited) return waited;
    throw error;
  }
}

type TokenCounterProbeGlobal = typeof globalThis & {
  __codeDwellerTokenCounterProbePromise?: Promise<TokenCounterProbeSummary> | null;
  __codeDwellerTokenCounterProbeStartedAt?: number;
};

async function runSharedTokenCounterProbe(): Promise<TokenCounterProbeSummary> {
  const cached = await fetchBrowserTokenCounterState();
  const host = globalThis as TokenCounterProbeGlobal;
  if (isFresh(cached) && summaryPasses(cached)) return cached as TokenCounterProbeSummary;
  if (
    host.__codeDwellerTokenCounterProbePromise &&
    Date.now() - (host.__codeDwellerTokenCounterProbeStartedAt ?? 0) < CACHE_WAIT_MS
  ) {
    return host.__codeDwellerTokenCounterProbePromise;
  }
  host.__codeDwellerTokenCounterProbeStartedAt = Date.now();
  const promise = runTokenCounterProbeWithCache().catch(async (error: unknown) => {
    const cached = await waitForBrowserTokenCounterState();
    if (cached) return cached;
    throw error;
  });
  host.__codeDwellerTokenCounterProbePromise = promise.catch((error: unknown) => {
    host.__codeDwellerTokenCounterProbePromise = null;
    host.__codeDwellerTokenCounterProbeStartedAt = 0;
    throw error;
  });
  return host.__codeDwellerTokenCounterProbePromise;
}

export function TokenCounterVerificationBadge() {
  const [summary, setSummary] = useState<TokenCounterProbeSummary | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    void runSharedTokenCounterProbe()
      .then((nextSummary) => {
        if (!cancelled) setSummary(nextSummary);
      })
      .catch((nextError: unknown) => {
        if (!cancelled) {
          setError(nextError instanceof Error ? nextError.message : "Token counter probe failed");
        }
      });
    return () => {
      cancelled = true;
    };
  }, []);

  const passed = summaryPasses(summary);

  return (
    <div
      data-verification-badge="T-08"
      data-status={summary ? (passed ? "ok" : "error") : error ? "error" : "pending"}
      data-primary-display={summary?.primaryDisplayKnownPayload ?? false}
      data-secondary-spend={summary?.secondaryDisplayCumulativeSpend ?? false}
      data-warning-80={summary?.warning80Fired ?? false}
      data-warning-90={summary?.warning90Fired ?? false}
      data-warnings-independent={summary?.warningsIndependent ?? false}
      data-guard-block={summary?.guardBlocksOversizedPayload ?? false}
      data-auto-compact={summary?.autoCompactFiredAt75 ?? false}
      data-percent-absent={summary?.tokenCountPercentAbsent ?? false}
      data-reasoning-excluded={summary?.reasoningExcludedFromAuthoritative ?? false}
      data-image-accounting={summary?.imageAccountingFixed ?? false}
      className="fixed right-3 top-[468px] z-[80] max-w-[540px] rounded-[8px] border border-[rgba(61,186,110,0.38)] bg-[rgba(8,14,24,0.88)] px-3 py-2 text-[10px] font-semibold text-[var(--text-secondary)] shadow-[0_10px_28px_rgba(0,0,0,0.35)] backdrop-blur-[16px]"
    >
      <span className="mr-2 text-[var(--status-green)]">Tokens</span>
      {summary ? (
        <span>
          {summary.knownContextSize}/{summary.knownContextMax} · spend {summary.cumulativeSpend} ·{" "}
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
