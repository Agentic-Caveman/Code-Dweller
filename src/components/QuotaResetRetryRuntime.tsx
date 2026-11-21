import { useEffect } from "react";
import { inferenceGetStatus } from "../ipc/inference";
import { loadSession } from "../ipc/sessions";
import { chatHistoryStoreForSessionId, type ChatTimelineMessage } from "../stores/chatHistoryStore";
import { useQuotaResetRetryStore, type PendingQuotaRetry } from "../stores/quotaResetRetryStore";

export function eligibleQuotaRetry(messages: ChatTimelineMessage[], retry: PendingQuotaRetry): boolean {
  const last = messages[messages.length - 1];
  return Boolean(last && last.id === retry.assistantMessageId && last.status === "error"
    && last.quotaRetry?.resetAt === retry.resetAt
    && last.quotaRetry?.providerId === retry.providerId
    && last.quotaRetry?.modelId === retry.modelId
    && (last.toolTimeline?.items.length ?? 0) === 0
    && (last.nativeToolTranscript?.length ?? 0) === 0
    && (last.producedArtifactPaths?.length ?? 0) === 0
    && !last.reasoningContent);
}

/** Resume an explicitly opted-in failed turn once, only if nothing has superseded it. */
export function QuotaResetRetryRuntime() {
  useEffect(() => {
    let busy = false;
    const check = async () => {
      if (busy) return;
      busy = true;
      try {
        for (const retry of Object.values(useQuotaResetRetryStore.getState().pending)) {
          const state = useQuotaResetRetryStore.getState();
          if (!state.enabled[retry.providerId]) { state.cancel(retry.sessionId); continue; }
          if (Date.parse(retry.resetAt) > Date.now()) continue;
          const session = await loadSession(retry.sessionId).catch(() => null);
          if (!session) continue; // Retry after the saved session is accessible.
          if (session.executionHold?.kind === "user_stopped") {
            state.cancel(retry.sessionId);
            continue;
          }
          const messages = session.messages;
          if (!eligibleQuotaRetry(messages, retry)) {
            state.cancel(retry.sessionId);
            continue;
          }
          const store = chatHistoryStoreForSessionId(retry.sessionId);
          if (store.getState().liveRuns[retry.sessionId]) continue;
          if (!store.getState().messages.some((m) => m.id === retry.assistantMessageId)) {
            await store.getState().loadSessionById(retry.sessionId).catch(() => undefined);
          }
          if (store.getState().sessionId !== retry.sessionId ||
              !eligibleQuotaRetry(store.getState().messages, retry)) continue;
          const active = await inferenceGetStatus(retry.sessionId).catch(() => null);
          if (!active?.loaded) continue;
          if (active.modelId !== retry.modelId || active.providerId !== retry.providerId) {
            state.cancel(retry.sessionId);
            continue;
          }
          if (!useQuotaResetRetryStore.getState().claim(retry.sessionId, retry.assistantMessageId)) continue;
          // One retry, consumed durably before the request starts. A new failure
          // cannot reschedule itself; tool-backed partial turns are never replayed.
          void store.getState().regenerateAssistantMessage(retry.assistantMessageId, { quotaResetRetry: true })
            .catch((error) => console.error("[quota-reset] opted-in retry failed:", error));
        }
      } finally { busy = false; }
    };
    void check();
    const timer = setInterval(() => void check(), 5000);
    return () => clearInterval(timer);
  }, []);
  return null;
}
