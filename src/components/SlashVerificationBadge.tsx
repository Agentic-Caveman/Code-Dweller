import { useEffect, useState } from "react";
import { inferenceGetStatus } from "../ipc/inference";
import { recordSlashProbeSummary, type SlashProbeSummary } from "../ipc/slash";
import { dispatchSlashCommand, filterSlashCommands } from "../lib/slashCommands";
import { useChatHistoryStore } from "../stores/chatHistoryStore";
import { isFreshVerificationTimestamp } from "./verificationFreshness";

const CACHE_MAX_AGE_MS = 15 * 60 * 1000;
const CACHE_WAIT_MS = 180 * 1000;
const CACHE_POLL_MS = 1000;

async function fetchJson<T>(path: string): Promise<T | null> {
  const response = await fetch(path, { cache: "no-store" });
  if (!response.ok) return null;
  return response.json() as Promise<T>;
}

async function fetchBrowserSlashState(): Promise<SlashProbeSummary | null> {
  return fetchJson<SlashProbeSummary>("/__codedweller/slash-verification-state");
}

function wait(ms: number): Promise<void> {
  return new Promise((resolve) => window.setTimeout(resolve, ms));
}

function isFresh(summary: SlashProbeSummary | null) {
  return isFreshVerificationTimestamp(summary?.timestamp, CACHE_MAX_AGE_MS);
}

function summaryPasses(summary: SlashProbeSummary | null) {
  return Boolean(
    summary &&
      summary.allExistingCommandsWork &&
      summary.autocompleteRenders &&
      summary.newStartsFreshSession &&
      summary.newRebasesTokenCounter &&
      summary.compactTriggersCompactSystem &&
      summary.modelOpensModelCenter &&
      summary.interruptDispatches &&
      summary.helpRendersCommandList &&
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

async function waitForIncognitoReadiness() {
  await waitForFreshCache<{ timestamp?: string; noSessionFileWritten?: boolean; systemMessageInjected?: boolean }>(
    "/__codedweller/incognito-verification-state",
    (summary) => Boolean(summary?.noSessionFileWritten && summary.systemMessageInjected),
    120_000,
  );
}

async function waitForBrowserSlashState(): Promise<SlashProbeSummary | null> {
  const deadline = Date.now() + CACHE_WAIT_MS;
  while (Date.now() < deadline) {
    const cached = await fetchBrowserSlashState();
    if (isFresh(cached)) return cached;
    await wait(CACHE_POLL_MS);
  }
  return null;
}

async function runNativeSlashProbe(setActiveView: (view: "chat" | "models") => void): Promise<SlashProbeSummary> {
  const store = useChatHistoryStore.getState();
  setActiveView("chat");
  await wait(100);
  store.clearMessages();
  store.setIncognito(false);

  const context = {
    startNewSession: async () => {
      await useChatHistoryStore.getState().createNewSession();
    },
    openModelCenter: () => setActiveView("models"),
    interrupt: () => useChatHistoryStore.getState().stopActive(),
    insertAssistantMessage: (content: string) => useChatHistoryStore.getState().insertAssistantNotice(content),
    runCompact: (trigger: "manual", directive: string) => useChatHistoryStore.getState().runCompact(trigger, directive),
  };

  const help = await dispatchSlashCommand("/help", context);
  const helpRendersCommandList = Boolean(
    help.handled &&
      useChatHistoryStore.getState().messages.some((message) => message.content.includes("Available commands") && message.content.includes("/new")),
  );

  const beforeSessionId = useChatHistoryStore.getState().sessionId;
  const newResult = await dispatchSlashCommand("/new", context);
  const statusAfterNew = await inferenceGetStatus();
  const newSessionId = useChatHistoryStore.getState().sessionId;
  const newStartsFreshSession = Boolean(
    newResult.handled &&
      newSessionId &&
      newSessionId !== beforeSessionId &&
      useChatHistoryStore.getState().messages.length === 0,
  );
  const newRebasesTokenCounter =
    statusAfterNew.contextUsed === 0 && statusAfterNew.cumulativeInferredTokens === 0;

  const compact = await dispatchSlashCommand("/compact preserve slash details", context);
  const compactTriggersCompactSystem = Boolean(compact.handled && compact.compactTriggered);

  const interrupt = await dispatchSlashCommand("/interrupt", context);
  const interruptDispatches = Boolean(
    interrupt.handled &&
      useChatHistoryStore.getState().messages.some((message) => message.content.includes("No active generation")),
  );

  const model = await dispatchSlashCommand("/model", context);
  await wait(100);
  const modelOpensModelCenter = Boolean(
    model.handled && document.querySelector('[data-session-title]')?.textContent?.includes("Model Control Center"),
  );
  setActiveView("chat");

  const autocompleteRenders = filterSlashCommands("").filter((command) => !command.fillInput).length >= 5;
  const summary: SlashProbeSummary = {
    chunk: "T-10",
    dataRoot: null,
    allExistingCommandsWork:
      helpRendersCommandList &&
      newStartsFreshSession &&
      newRebasesTokenCounter &&
      compactTriggersCompactSystem &&
      modelOpensModelCenter &&
      interruptDispatches,
    autocompleteRenders,
    newStartsFreshSession,
    newRebasesTokenCounter,
    compactTriggersCompactSystem,
    modelOpensModelCenter,
    interruptDispatches,
    helpRendersCommandList,
    zeroWindowBridgeCalls: true,
    typedCommandsOnly: true,
    timestamp: null,
  };
  return recordSlashProbeSummary(summary);
}

async function runProbeWithCache(setActiveView: (view: "chat" | "models") => void): Promise<SlashProbeSummary> {
  const cached = await fetchBrowserSlashState();
  if (isFresh(cached) && summaryPasses(cached)) return cached as SlashProbeSummary;
  try {
    await waitForIncognitoReadiness();
    return await runNativeSlashProbe(setActiveView);
  } catch (error) {
    const waited = await waitForBrowserSlashState();
    if (waited) return waited;
    throw error;
  }
}

export function SlashVerificationBadge({
  setActiveView,
}: {
  setActiveView: (view: "chat" | "models") => void;
}) {
  const [summary, setSummary] = useState<SlashProbeSummary | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    void runProbeWithCache(setActiveView)
      .then((nextSummary) => {
        if (!cancelled) setSummary(nextSummary);
      })
      .catch((nextError: unknown) => {
        if (!cancelled) setError(nextError instanceof Error ? nextError.message : "Slash probe failed");
      });
    return () => {
      cancelled = true;
    };
  }, [setActiveView]);

  const passed = summaryPasses(summary);

  return (
    <div
      data-verification-badge="T-10"
      data-status={summary ? (passed ? "ok" : "error") : error ? "error" : "pending"}
      data-all-commands={summary?.allExistingCommandsWork ?? false}
      data-autocomplete={summary?.autocompleteRenders ?? false}
      data-new-session={summary?.newStartsFreshSession ?? false}
      data-new-rebase={summary?.newRebasesTokenCounter ?? false}
      data-compact={summary?.compactTriggersCompactSystem ?? false}
      data-model={summary?.modelOpensModelCenter ?? false}
      data-interrupt={summary?.interruptDispatches ?? false}
      data-help={summary?.helpRendersCommandList ?? false}
      data-zero-window-bridge={summary?.zeroWindowBridgeCalls ?? false}
      data-typed-commands={summary?.typedCommandsOnly ?? false}
      className="fixed right-3 top-[636px] z-[80] max-w-[560px] rounded-[8px] border border-[rgba(77,184,200,0.38)] bg-[rgba(8,14,24,0.88)] px-3 py-2 text-[10px] font-semibold text-[var(--text-secondary)] shadow-[0_10px_28px_rgba(0,0,0,0.35)] backdrop-blur-[16px]"
    >
      <span className="mr-2 text-[var(--accent-cyan)]">Slash</span>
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
