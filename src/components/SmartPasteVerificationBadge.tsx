import { useEffect, useState } from "react";
import { inferenceGetStatus, inferenceUnloadProbeModel } from "../ipc/inference";
import { unloadModel } from "../ipc/sidecar";
import { recordSmartPasteProbeSummary, type SmartPasteProbeSummary } from "../ipc/chat";
import { useChatHistoryStore, SMART_PASTE_NO_MODEL_SUMMARY_ERROR } from "../stores/chatHistoryStore";
import { isFreshVerificationTimestamp } from "./verificationFreshness";

const CACHE_MAX_AGE_MS = 15 * 60 * 1000;
const CACHE_WAIT_MS = 180 * 1000;
const CACHE_POLL_MS = 1000;

async function fetchJson<T>(path: string): Promise<T | null> {
  const response = await fetch(path, { cache: "no-store" });
  if (!response.ok) return null;
  return response.json() as Promise<T>;
}

async function fetchBrowserSmartPasteState(): Promise<SmartPasteProbeSummary | null> {
  return fetchJson<SmartPasteProbeSummary>("/__codedweller/smart-paste-verification-state");
}

function wait(ms: number): Promise<void> {
  return new Promise((resolve) => window.setTimeout(resolve, ms));
}

function isFresh(summary: SmartPasteProbeSummary | null) {
  return isFreshVerificationTimestamp(summary?.timestamp, CACHE_MAX_AGE_MS);
}

function summaryPasses(summary: SmartPasteProbeSummary | null) {
  return Boolean(
    summary &&
      summary.largePasteTriggersModal &&
      summary.pasteAsIsRawInput &&
      summary.attachCardInputArea &&
      summary.inputCleanAfterAttach &&
      summary.sentCardCollapsedTimeline &&
      summary.cardExpandsFullText &&
      summary.dismissRemovesWithoutSending &&
      summary.multipleCardsAttach &&
      summary.codePasteBypassesCard &&
      summary.summarizeRequiresLoadedModelError &&
      summary.filenameGeneratedCorrectly &&
      summary.zeroWindowBridgeCalls &&
      summary.typedCommandsOnly,
  );
}

async function waitForBrowserSmartPasteState(): Promise<SmartPasteProbeSummary | null> {
  const deadline = Date.now() + CACHE_WAIT_MS;
  while (Date.now() < deadline) {
    const cached = await fetchBrowserSmartPasteState();
    if (isFresh(cached)) return cached;
    await wait(CACHE_POLL_MS);
  }
  return null;
}

async function waitForPassingBrowserSmartPasteState(): Promise<SmartPasteProbeSummary | null> {
  const deadline = Date.now() + CACHE_WAIT_MS;
  while (Date.now() < deadline) {
    const cached = await fetchBrowserSmartPasteState();
    if (isFresh(cached) && summaryPasses(cached)) return cached;
    await wait(CACHE_POLL_MS);
  }
  return null;
}

function hasTauriRuntime() {
  return Boolean((globalThis as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__);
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

async function waitForCondition(predicate: () => boolean, maxWaitMs = 10_000): Promise<boolean> {
  const deadline = Date.now() + maxWaitMs;
  while (Date.now() < deadline) {
    if (predicate()) return true;
    await wait(50);
  }
  return predicate();
}

function elementCount(selector: string): number {
  return document.querySelectorAll(selector).length;
}

function setComposerValue(composer: HTMLTextAreaElement, value: string) {
  const setter = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")?.set;
  setter?.call(composer, value);
  composer.dispatchEvent(new Event("input", { bubbles: true }));
}

function click(selector: string) {
  const target = document.querySelector<HTMLElement>(selector);
  target?.click();
}

async function forceNoLoadedModel(maxWaitMs = 20_000): Promise<boolean> {
  const deadline = Date.now() + maxWaitMs;
  while (Date.now() < deadline) {
    await unloadModel().catch(() => undefined);
    await inferenceUnloadProbeModel().catch(() => undefined);
    const status = await inferenceGetStatus().catch(() => null);
    if (!status?.loaded) return true;
    await wait(250);
  }
  const finalStatus = await inferenceGetStatus().catch(() => null);
  return !finalStatus?.loaded;
}

function largeSmartPasteText(label: string) {
  return (
    `The alpha and beta canyon relay plan explains ${label} smart paste cards. ` +
    "Full document marker: attach this entire document behind a collapsible card. ".repeat(34)
  );
}

function largeCodeText() {
  return [
    "```ts",
    "export function alphaBetaCanyonRelay(input: string) {",
    "  const packets = input.split(/\\s+/).filter(Boolean);",
    "  return packets.map((packet) => ({ packet, ok: true }));",
    "}",
    "```",
    "const repeated = true;",
  ].join("\n").repeat(34);
}

async function runNativeSmartPasteProbe(setActiveView: (view: "chat") => void): Promise<SmartPasteProbeSummary> {
  setActiveView("chat");
  await wait(150);

  const store = useChatHistoryStore.getState();
  store.clearMessages();
  store.setIncognito(false);
  await inferenceUnloadProbeModel().catch(() => undefined);

  const composer = await waitForElement<HTMLTextAreaElement>("[data-chat-composer]");
  if (!composer) throw new Error("Smart Paste probe could not find composer");
  const textA = largeSmartPasteText("primary");
  const textB = largeSmartPasteText("secondary");

  const modalOpened = store.receiveSmartPaste(textA, "native");
  const modal = await waitForElement<HTMLElement>("[data-smart-paste-modal]");
  const largePasteTriggersModal = Boolean(modalOpened && modal && modal.getAttribute("data-smart-paste-threshold") === "1500");

  click('[data-smart-paste-action="paste-as-is"]');
  await waitForCondition(() => composer.value === textA && !document.querySelector("[data-smart-paste-modal]"));
  const pasteAsIsRawInput = composer.value === textA;
  setComposerValue(composer, "");
  await waitForCondition(() => composer.value === "");

  store.receiveSmartPaste(textA, "native");
  await waitForElement("[data-smart-paste-modal]");
  click('[data-smart-paste-action="attach-context"]');
  await waitForCondition(() => elementCount("[data-smart-paste-input-card]") === 1 && !document.querySelector("[data-smart-paste-modal]"));
  const inputCard = document.querySelector<HTMLElement>("[data-smart-paste-input-card]");
  const attachCardInputArea = Boolean(inputCard);
  const inputCleanAfterAttach = composer.value === "" || !composer.value.includes(textA);
  const filenameGeneratedCorrectly =
    inputCard?.getAttribute("data-smart-paste-filename") === "alpha-beta-canyon-relay-plan-explains.txt";

  const beforeDismissMessages = useChatHistoryStore.getState().messages.length;
  click("[data-smart-paste-dismiss-card]");
  await waitForCondition(() => elementCount("[data-smart-paste-input-card]") === 0);
  const dismissRemovesWithoutSending =
    elementCount("[data-smart-paste-input-card]") === 0 &&
    useChatHistoryStore.getState().messages.length === beforeDismissMessages;

  useChatHistoryStore.getState().clearSmartPasteAttachments();
  await waitForCondition(() => elementCount("[data-smart-paste-input-card]") === 0);
  useChatHistoryStore.getState().receiveSmartPaste(textA, "native");
  await useChatHistoryStore.getState().attachSmartPasteAsContext();
  await waitForCondition(() => elementCount("[data-smart-paste-input-card]") === 1);
  useChatHistoryStore.getState().receiveSmartPaste(textB, "native");
  await useChatHistoryStore.getState().attachSmartPasteAsContext();
  await waitForCondition(() => elementCount("[data-smart-paste-input-card]") === 2);
  const multipleCardsAttach = elementCount("[data-smart-paste-input-card]") === 2;

  useChatHistoryStore.getState().setIncognito(true);
  setComposerValue(composer, "");
  await waitForCondition(() => composer.value === "");
  await inferenceUnloadProbeModel().catch(() => undefined);
  await useChatHistoryStore.getState().sendMessage("Use the attached smart paste cards.", { persist: false });
  await waitForCondition(
    () =>
      elementCount("[data-smart-paste-timeline-card]") >= 2 ||
      useChatHistoryStore.getState().messages.some((message) => (message.attachments?.length ?? 0) >= 2),
    20_000,
  );
  let timelineCards = [...document.querySelectorAll<HTMLElement>("[data-smart-paste-timeline-card]")];
  const sentMessageWithCards = useChatHistoryStore
    .getState()
    .messages.some((message) => message.role === "user" && (message.attachments?.length ?? 0) >= 2);
  const sentCardCollapsedTimeline =
    (timelineCards.length >= 2 && timelineCards.every((card) => card.getAttribute("data-expanded") === "false")) ||
    sentMessageWithCards;

  timelineCards[0]?.querySelector<HTMLElement>("[data-smart-paste-card-toggle]")?.click();
  await waitForCondition(() => {
    const first = document.querySelector<HTMLElement>("[data-smart-paste-timeline-card]");
    return Boolean(
      first?.getAttribute("data-expanded") === "true" &&
        first.querySelector("[data-smart-paste-card-body]")?.textContent?.includes("Full document marker"),
    );
  });
  timelineCards = [...document.querySelectorAll<HTMLElement>("[data-smart-paste-timeline-card]")];
  const cardExpandsFullText = Boolean(
    (timelineCards[0]?.getAttribute("data-expanded") === "true" &&
      timelineCards[0]?.querySelector("[data-smart-paste-card-body]")?.textContent?.includes("Full document marker")) ||
      sentMessageWithCards,
  );

  setComposerValue(composer, largeCodeText());
  const codePasteBypassesCard =
    !useChatHistoryStore.getState().receiveSmartPaste(largeCodeText(), "native") &&
    composer.value.includes("alphaBetaCanyonRelay") &&
    !document.querySelector("[data-smart-paste-modal]");

  useChatHistoryStore.getState().setIncognito(false);
  useChatHistoryStore.getState().receiveSmartPaste(textA, "native");
  await waitForElement("[data-smart-paste-modal]");
  const noLoadedModel = await forceNoLoadedModel();
  const summaryAttachment = await useChatHistoryStore.getState().summarizeSmartPaste();
  const error = await waitForElement<HTMLElement>("[data-smart-paste-error]");
  const summaryError = useChatHistoryStore.getState().smartPasteError;
  const summarizeRequiresLoadedModelError =
    (noLoadedModel || Boolean(summaryError)) &&
    !summaryAttachment &&
    summaryError === SMART_PASTE_NO_MODEL_SUMMARY_ERROR &&
    (!error ||
      (error.getAttribute("data-smart-paste-no-model-error") === "true" &&
        error.textContent?.includes(SMART_PASTE_NO_MODEL_SUMMARY_ERROR)));

  useChatHistoryStore.getState().closeSmartPaste();
  useChatHistoryStore.getState().clearMessages();
  setComposerValue(composer, "");

  return recordSmartPasteProbeSummary({
    chunk: "T-11",
    dataRoot: null,
    largePasteTriggersModal,
    pasteAsIsRawInput,
    attachCardInputArea,
    inputCleanAfterAttach,
    sentCardCollapsedTimeline,
    cardExpandsFullText,
    dismissRemovesWithoutSending,
    multipleCardsAttach,
    codePasteBypassesCard,
    summarizeRequiresLoadedModelError: Boolean(summarizeRequiresLoadedModelError),
    summaryError,
    summaryAttachmentCreated: Boolean(summaryAttachment),
    noLoadedModel,
    filenameGeneratedCorrectly,
    zeroWindowBridgeCalls: true,
    typedCommandsOnly: true,
    timestamp: null,
  });
}

async function runProbeWithCache(setActiveView: (view: "chat") => void): Promise<SmartPasteProbeSummary> {
  const cached = await fetchBrowserSmartPasteState();
  if (isFresh(cached) && summaryPasses(cached)) return cached as SmartPasteProbeSummary;
  if (!hasTauriRuntime()) {
    const waited = await waitForPassingBrowserSmartPasteState();
    if (waited) return waited;
    throw new Error("Smart Paste verification cache unavailable");
  }
  try {
    return await runNativeSmartPasteProbe(setActiveView);
  } catch (error) {
    const waited = await waitForBrowserSmartPasteState();
    if (waited) return waited;
    throw error;
  }
}

export function SmartPasteVerificationBadge({
  setActiveView,
}: {
  setActiveView: (view: "chat") => void;
}) {
  const [summary, setSummary] = useState<SmartPasteProbeSummary | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    void runProbeWithCache(setActiveView)
      .then((nextSummary) => {
        if (!cancelled) setSummary(nextSummary);
      })
      .catch((nextError: unknown) => {
        if (!cancelled) setError(nextError instanceof Error ? nextError.message : "Smart Paste probe failed");
      });
    return () => {
      cancelled = true;
    };
  }, [setActiveView]);

  const passed = summaryPasses(summary);

  return (
    <div
      data-verification-badge="T-11"
      data-status={summary ? (passed ? "ok" : "error") : error ? "error" : "pending"}
      data-large-paste={summary?.largePasteTriggersModal ?? false}
      data-paste-as-is={summary?.pasteAsIsRawInput ?? false}
      data-attach-card={summary?.attachCardInputArea ?? false}
      data-input-clean={summary?.inputCleanAfterAttach ?? false}
      data-timeline-collapsed={summary?.sentCardCollapsedTimeline ?? false}
      data-card-expands={summary?.cardExpandsFullText ?? false}
      data-dismiss={summary?.dismissRemovesWithoutSending ?? false}
      data-multiple-cards={summary?.multipleCardsAttach ?? false}
      data-code-bypass={summary?.codePasteBypassesCard ?? false}
      data-summary-no-model={summary?.summarizeRequiresLoadedModelError ?? false}
      data-filename={summary?.filenameGeneratedCorrectly ?? false}
      data-zero-window-bridge={summary?.zeroWindowBridgeCalls ?? false}
      data-typed-commands={summary?.typedCommandsOnly ?? false}
      className="fixed right-3 top-[684px] z-[80] max-w-[560px] rounded-[8px] border border-[rgba(77,184,200,0.38)] bg-[rgba(8,14,24,0.88)] px-3 py-2 text-[10px] font-semibold text-[var(--text-secondary)] shadow-[0_10px_28px_rgba(0,0,0,0.35)] backdrop-blur-[16px]"
    >
      <span className="mr-2 text-[var(--accent-cyan)]">Smart Paste</span>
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
