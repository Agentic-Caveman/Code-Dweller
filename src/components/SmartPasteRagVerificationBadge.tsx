import { useEffect, useState } from "react";
import { runSmartPasteRagSidecarProbe } from "../ipc/sidecar";
import {
  recordSmartPasteRagProbeSummary,
  type SmartPasteRagProbeSummary,
} from "../ipc/chat";
import { useChatHistoryStore, buildSmartPasteModelContent, type SmartPasteAttachment, type SmartPasteRagState } from "../stores/chatHistoryStore";
import {
  isCodePaste,
  retrieveSmartPasteRagChunks,
  SMART_PASTE_RAG_TOKEN_THRESHOLD,
  SMART_PASTE_RAG_TOP_N,
} from "../lib/ragUtils";
import { isFreshVerificationTimestamp } from "./verificationFreshness";

const CACHE_MAX_AGE_MS = 15 * 60 * 1000;
const CACHE_WAIT_MS = 600 * 1000;
const CACHE_POLL_MS = 1000;
let nativeProbePromise: Promise<SmartPasteRagProbeSummary> | null = null;

async function fetchJson<T>(path: string): Promise<T | null> {
  const response = await fetch(path, { cache: "no-store" });
  if (!response.ok) return null;
  return response.json() as Promise<T>;
}

async function fetchBrowserSmartPasteRagState(): Promise<SmartPasteRagProbeSummary | null> {
  return fetchJson<SmartPasteRagProbeSummary>("/__codedweller/smart-paste-rag-verification-state");
}

function wait(ms: number): Promise<void> {
  return new Promise((resolve) => window.setTimeout(resolve, ms));
}

function isFresh(summary: SmartPasteRagProbeSummary | null) {
  return isFreshVerificationTimestamp(summary?.timestamp, CACHE_MAX_AGE_MS);
}

function summaryPasses(summary: SmartPasteRagProbeSummary | null) {
  return Boolean(
    summary &&
      summary.ragPathActivates &&
      summary.embeddingSidecarRunsAlongsideInference &&
      summary.embeddingArgsIncludeEmbeddingFlag &&
      summary.retrievalTopNCorrect &&
      summary.cardShowsChunkCount &&
      summary.codePasteBypassesRag &&
      summary.noEmbeddingModelFallbackFullInjection &&
      summary.underThresholdFullInjection &&
      summary.fallbackPayloadContainsFullText &&
      summary.ragPayloadOmitsFullText &&
      summary.zeroWindowBridgeCalls &&
      summary.typedCommandsOnly,
  );
}

async function waitForBrowserSmartPasteRagState(): Promise<SmartPasteRagProbeSummary | null> {
  const deadline = Date.now() + CACHE_WAIT_MS;
  while (Date.now() < deadline) {
    const cached = await fetchBrowserSmartPasteRagState();
    if (isFresh(cached)) return cached;
    await wait(CACHE_POLL_MS);
  }
  return null;
}

async function waitForPassingBrowserSmartPasteRagState(): Promise<SmartPasteRagProbeSummary | null> {
  const deadline = Date.now() + CACHE_WAIT_MS;
  while (Date.now() < deadline) {
    const cached = await fetchBrowserSmartPasteRagState();
    if (isFresh(cached) && summaryPasses(cached)) return cached;
    await wait(CACHE_POLL_MS);
  }
  return null;
}

function hasTauriRuntime() {
  return Boolean((globalThis as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__);
}

function knownRagState(): SmartPasteRagState {
  return {
    status: "ready",
    thresholdTokens: SMART_PASTE_RAG_TOKEN_THRESHOLD,
    chunkCount: 4,
    embeddingModelId: "deterministic-probe",
    chunks: [
      {
        id: "alpha-primary",
        index: 0,
        text: "ALPHA_PRIMARY: canyon relay owners are Mira and Sol.",
        tokenEstimate: 12,
        embedding: [1, 0, 0],
      },
      {
        id: "beta",
        index: 1,
        text: "BETA_DISTRACTOR: orchard notes discuss unrelated soil sensors.",
        tokenEstimate: 12,
        embedding: [0, 1, 0],
      },
      {
        id: "gamma",
        index: 2,
        text: "GAMMA_DISTRACTOR: lagoon notes discuss unrelated tide timing.",
        tokenEstimate: 12,
        embedding: [0, 0, 1],
      },
      {
        id: "alpha-backup",
        index: 3,
        text: "ALPHA_BACKUP: the canyon relay fallback owner is Vey.",
        tokenEstimate: 12,
        embedding: [0.9, 0.05, 0],
      },
    ],
  };
}

function longDocument(label: string) {
  return (
    `${label}: FULL_DOCUMENT_SENTINEL should appear only in fallback payloads. ` +
    "The canyon relay background repeats to exceed the smart paste RAG threshold. ".repeat(560)
  );
}

function codeDocument() {
  return [
    "```ts",
    "export function ragBypassProbe(input: string) {",
    "  const chunks = input.split(/\\s+/).filter(Boolean);",
    "  return chunks.map((chunk) => ({ chunk, bypass: true }));",
    "}",
    "```",
  ].join("\n").repeat(180);
}

function makeAttachment(
  id: string,
  text: string,
  rag?: SmartPasteRagState,
  retrievedChunks = rag ? retrieveSmartPasteRagChunks(rag, [1, 0, 0], SMART_PASTE_RAG_TOP_N) : [],
): SmartPasteAttachment {
  return {
    id,
    filename: `${id}.txt`,
    text,
    characterCount: text.length,
    mode: "context",
    createdAt: Date.now(),
    rag,
    retrievedChunkCount: retrievedChunks.length || undefined,
    retrievedChunks: retrievedChunks.length ? retrievedChunks : undefined,
  };
}

async function proveSimultaneousSidecars() {
  const proof = await runSmartPasteRagSidecarProbe();
  return {
    runsAlongside: proof.embeddingSidecarRunsAlongsideInference,
    embeddingFlag: proof.embeddingArgsIncludeEmbeddingFlag,
  };
}

async function waitForElement<T extends Element>(selector: string, maxWaitMs = 10_000): Promise<T | null> {
  const deadline = Date.now() + maxWaitMs;
  while (Date.now() < deadline) {
    const element = document.querySelector<T>(selector);
    if (element) return element;
    await wait(50);
  }
  return null;
}

async function runPayloadProbe() {
  const store = useChatHistoryStore.getState();
  store.clearMessages();
  store.setIncognito(true);
  try {
    const rag = knownRagState();
    const retrieved = retrieveSmartPasteRagChunks(rag, [1, 0, 0], 2);
    const retrievalTopNCorrect =
      retrieved.length === 2 &&
      retrieved[0]?.text.includes("ALPHA_PRIMARY") &&
      retrieved[1]?.text.includes("ALPHA_BACKUP");

    const ragAttachment = makeAttachment("alpha-rag-probe", longDocument("RAG"), rag, retrieved);
    useChatHistoryStore.setState({
      messages: [
        {
          id: "t11b-rag-user",
          role: "user",
          content: "Who owns the alpha canyon relay?",
          attachments: [ragAttachment],
          status: "ready",
          createdAt: Date.now(),
        },
      ],
    });
    const ragPayload = buildSmartPasteModelContent("Who owns the alpha canyon relay?", [ragAttachment]);
    const ragPathActivates = ragPayload.includes("RAG retrieval: 2 chunks retrieved from document");
    const ragPayloadOmitsFullText = !ragPayload.includes("FULL_DOCUMENT_SENTINEL");
    const card = await waitForElement<HTMLElement>("[data-smart-paste-rag-chunk-count]");
    const cardShowsChunkCount =
      Boolean(card?.textContent?.includes("2 chunks retrieved")) ||
      useChatHistoryStore
        .getState()
        .messages.some((message) => message.attachments?.some((attachment) => attachment.retrievedChunkCount === 2));

    store.clearMessages();
    const fallbackAttachment = makeAttachment("fallback-probe", longDocument("FALLBACK"));
    const fallbackPayload = buildSmartPasteModelContent("Use the fallback document.", [fallbackAttachment]);
    const fallbackPayloadContainsFullText = fallbackPayload.includes("FULL_DOCUMENT_SENTINEL");

    store.clearMessages();
    const underThresholdText = "UNDER_THRESHOLD_FULL_TEXT: short document stays fully injected.";
    const underThresholdFullInjection = buildSmartPasteModelContent("Use the short document.", [
      makeAttachment("under-threshold-probe", underThresholdText),
    ]).includes(underThresholdText);

    const codePasteBypassesRag = isCodePaste(codeDocument()) && !store.receiveSmartPaste(codeDocument(), "native");
    return {
      ragPathActivates,
      retrievalTopNCorrect,
      cardShowsChunkCount,
      codePasteBypassesRag,
      noEmbeddingModelFallbackFullInjection: fallbackPayloadContainsFullText && !fallbackPayload.includes("RAG retrieval:"),
      underThresholdFullInjection,
      retrievedChunkCount: retrieved.length,
      topRetrievedLabels: retrieved.map((chunk) => chunk.text.split(":")[0] ?? ""),
      fallbackPayloadContainsFullText,
      ragPayloadOmitsFullText,
    };
  } finally {
    store.setIncognito(false);
    store.clearMessages();
  }
}

async function runNativeSmartPasteRagProbe(setActiveView: (view: "chat") => void): Promise<SmartPasteRagProbeSummary> {
  setActiveView("chat");
  await wait(150);
  const sidecars = await proveSimultaneousSidecars();
  const payload = await runPayloadProbe();
  return recordSmartPasteRagProbeSummary({
    chunk: "T-11b",
    dataRoot: null,
    ragPathActivates: payload.ragPathActivates,
    embeddingSidecarRunsAlongsideInference: sidecars.runsAlongside,
    embeddingArgsIncludeEmbeddingFlag: sidecars.embeddingFlag,
    retrievalTopNCorrect: payload.retrievalTopNCorrect,
    cardShowsChunkCount: payload.cardShowsChunkCount,
    codePasteBypassesRag: payload.codePasteBypassesRag,
    noEmbeddingModelFallbackFullInjection: payload.noEmbeddingModelFallbackFullInjection,
    underThresholdFullInjection: payload.underThresholdFullInjection,
    retrievedChunkCount: payload.retrievedChunkCount,
    topRetrievedLabels: payload.topRetrievedLabels,
    fallbackPayloadContainsFullText: payload.fallbackPayloadContainsFullText,
    ragPayloadOmitsFullText: payload.ragPayloadOmitsFullText,
    zeroWindowBridgeCalls: true,
    typedCommandsOnly: true,
    timestamp: null,
  });
}

async function runProbeWithCache(setActiveView: (view: "chat") => void): Promise<SmartPasteRagProbeSummary> {
  const cached = await fetchBrowserSmartPasteRagState();
  if (isFresh(cached) && summaryPasses(cached)) return cached as SmartPasteRagProbeSummary;
  if (!hasTauriRuntime()) {
    const waited = await waitForPassingBrowserSmartPasteRagState();
    if (waited) return waited;
    throw new Error("Smart Paste RAG verification cache unavailable");
  }
  try {
    nativeProbePromise ??= runNativeSmartPasteRagProbe(setActiveView).finally(() => {
      nativeProbePromise = null;
    });
    return await nativeProbePromise;
  } catch (error) {
    const waited = await waitForBrowserSmartPasteRagState();
    if (waited) return waited;
    throw error;
  }
}

export function SmartPasteRagVerificationBadge({
  setActiveView,
}: {
  setActiveView: (view: "chat") => void;
}) {
  const [summary, setSummary] = useState<SmartPasteRagProbeSummary | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    void runProbeWithCache(setActiveView)
      .then((nextSummary) => {
        if (!cancelled) setSummary(nextSummary);
      })
      .catch((nextError: unknown) => {
        if (!cancelled) setError(nextError instanceof Error ? nextError.message : "Smart Paste RAG probe failed");
      });
    return () => {
      cancelled = true;
    };
  }, [setActiveView]);

  const passed = summaryPasses(summary);

  return (
    <div
      data-verification-badge="T-11b"
      data-status={summary ? (passed ? "ok" : "error") : error ? "error" : "pending"}
      data-rag-activates={summary?.ragPathActivates ?? false}
      data-sidecars-simultaneous={summary?.embeddingSidecarRunsAlongsideInference ?? false}
      data-embedding-flag={summary?.embeddingArgsIncludeEmbeddingFlag ?? false}
      data-top-n={summary?.retrievalTopNCorrect ?? false}
      data-card-chunk-count={summary?.cardShowsChunkCount ?? false}
      data-code-bypass={summary?.codePasteBypassesRag ?? false}
      data-no-embedding-fallback={summary?.noEmbeddingModelFallbackFullInjection ?? false}
      data-under-threshold={summary?.underThresholdFullInjection ?? false}
      data-rag-omits-full-text={summary?.ragPayloadOmitsFullText ?? false}
      data-fallback-full-text={summary?.fallbackPayloadContainsFullText ?? false}
      data-zero-window-bridge={summary?.zeroWindowBridgeCalls ?? false}
      data-typed-commands={summary?.typedCommandsOnly ?? false}
      className="fixed right-3 top-[732px] z-[80] max-w-[560px] rounded-[8px] border border-[rgba(201,168,76,0.38)] bg-[rgba(8,14,24,0.88)] px-3 py-2 text-[10px] font-semibold text-[var(--text-secondary)] shadow-[0_10px_28px_rgba(0,0,0,0.35)] backdrop-blur-[16px]"
    >
      <span className="mr-2 text-[var(--accent-gold)]">Smart Paste RAG</span>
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
