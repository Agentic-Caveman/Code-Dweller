import { beforeEach, describe, expect, test } from "bun:test";
import { supportsQuotaReset, useQuotaResetRetryStore } from "../src/stores/quotaResetRetryStore";
import { eligibleQuotaRetry } from "../src/components/QuotaResetRetryRuntime";
import type { ChatTimelineMessage } from "../src/stores/chatHistoryStore";

const retry = {
  sessionId: "test-session", assistantMessageId: "failed-answer",
  providerId: "chatgpt", modelId: "gpt-6.1-sol", resetAt: "2026-10-27T01:37:34Z",
};

describe("opt-in usage reset retry", () => {
  beforeEach(() => useQuotaResetRetryStore.setState({ enabled: {}, observed: [], pending: {} }));

  test("default off and only a single claim is possible", () => {
    const store = useQuotaResetRetryStore.getState();
    store.schedule(retry);
    expect(useQuotaResetRetryStore.getState().pending).toEqual({});
    store.setEnabled("chatgpt", true);
    store.schedule(retry);
    expect(useQuotaResetRetryStore.getState().claim(retry.sessionId, "other")).toBe(false);
    expect(useQuotaResetRetryStore.getState().claim(retry.sessionId, retry.assistantMessageId)).toBe(true);
    expect(useQuotaResetRetryStore.getState().claim(retry.sessionId, retry.assistantMessageId)).toBe(false);
  });

  test("turning provider off withdraws a scheduled retry", () => {
    const store = useQuotaResetRetryStore.getState();
    store.setEnabled("chatgpt", true);
    store.schedule(retry);
    store.setEnabled("chatgpt", false);
    expect(useQuotaResetRetryStore.getState().pending).toEqual({});
  });

  test("providers with confirmed reset signals offer the setting", () => {
    expect(supportsQuotaReset("chatgpt", [])).toBe(true);
    expect(supportsQuotaReset("cline-pass", [])).toBe(true);
    expect(supportsQuotaReset("unverified", [])).toBe(false);
    expect(supportsQuotaReset("unverified", ["unverified"])).toBe(true);
  });

  test("only the latest failed turn without side effects may replay", () => {
    const failed = {
      id: retry.assistantMessageId, role: "assistant", status: "error",
      content: "Usage limit reached.", createdAt: 1,
      quotaRetry: { providerId: retry.providerId, modelId: retry.modelId, resetAt: retry.resetAt },
    } as ChatTimelineMessage;
    expect(eligibleQuotaRetry([failed], retry)).toBe(true);
    expect(eligibleQuotaRetry([{ ...failed, status: "ready" }], retry)).toBe(false);
    expect(eligibleQuotaRetry([failed, { ...failed, id: "later" }], retry)).toBe(false);
    expect(eligibleQuotaRetry([{ ...failed, quotaRetry: { ...failed.quotaRetry!, modelId: "different" } }], retry)).toBe(false);
    expect(eligibleQuotaRetry([{ ...failed, toolTimeline: { version: 1, items: [{ type: "unknown" }] } as unknown as ChatTimelineMessage["toolTimeline"] }], retry)).toBe(false);
    expect(eligibleQuotaRetry([{ ...failed, nativeToolTranscript: [{ role: "tool", content: "executed" }] }], retry)).toBe(false);
  });
});
