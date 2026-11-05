import { useSyncExternalStore } from "react";
import { createPortal } from "react-dom";
import {
  type ChatHistoryStoreHook,
} from "../../stores/chatHistoryStore";
import {
  allLiveChatHistoryStores,
  subscribeToLiveChatHistoryStores,
} from "../../stores/surfaceFocusStore";

interface GateSnapshot {
  store: ChatHistoryStoreHook | null;
  pending: ReturnType<ChatHistoryStoreHook["getState"]>["pendingModelChange"];
}

let cachedSnapshot: GateSnapshot = { store: null, pending: null };

function readGateSnapshot(): GateSnapshot {
  const store = allLiveChatHistoryStores().find((candidate) => candidate.getState().pendingModelChange) ?? null;
  const pending = store?.getState().pendingModelChange ?? null;
  if (store === cachedSnapshot.store && pending === cachedSnapshot.pending) return cachedSnapshot;
  cachedSnapshot = { store, pending };
  return cachedSnapshot;
}

function subscribeToChatHistoryStores(onStoreChange: () => void): () => void {
  let unsubs = allLiveChatHistoryStores().map((store) => store.subscribe(onStoreChange));
  // Re-subscribe when the set of live stores changes: a session opened after
  // this mounted could otherwise raise a gate and wake nobody.
  const unsubRegistry = subscribeToLiveChatHistoryStores(() => {
    unsubs.forEach((unsubscribe) => unsubscribe());
    unsubs = allLiveChatHistoryStores().map((store) => store.subscribe(onStoreChange));
    onStoreChange();
  });
  return () => {
    unsubRegistry();
    unsubs.forEach((unsubscribe) => unsubscribe());
  };
}

function useModelChangeGate(): GateSnapshot {
  return useSyncExternalStore(subscribeToChatHistoryStores, readGateSnapshot, readGateSnapshot);
}

/**
 * Chat Run Ownership and Save Integrity §6.2 — the model-change gate.
 *
 * Raised at send, after payload assembly, when the open session's accounting
 * was recorded under a different model than the one about to serve the turn.
 *
 * The distinctions this has to make clear, because none of them are guessable
 * from the outside:
 *
 * - Context is **reset**, because occupancy recorded under another model is not
 *   a meaningful quantity here — different window, and (different tokenizer)
 *   different numerator too.
 * - Spend **continues**, attributed per model. Tokens already burned are a
 *   historical fact; discarding them would lose real money from the record.
 * - Compaction is stated as fact or not mentioned. Never "may compact" — a
 *   warning that fires when nothing happens teaches people to dismiss it on the
 *   occasions that matter.
 *
 * Cancel selects nothing, which is what keeps a deleted or unavailable recorded
 * model from being a dead end.
 */
export function ModelChangeGateModal() {
  const { store, pending } = useModelChangeGate();

  if (!pending || !store) return null;

  const recordedWindow = pending.recorded.contextMax;
  const formatWindow = (tokens: number | null) =>
    tokens && tokens > 0 ? `${Math.round(tokens / 1000)}k context` : "context window not recorded";

  return createPortal(
    <div
      data-model-change-gate
      role="dialog"
      aria-modal="true"
      aria-label="This session was recorded under a different model"
      className="fixed inset-0 z-[180] flex items-center justify-center bg-[rgba(10,10,12,0.66)] p-3 sm:p-5"
    >
      <div className="flex w-[min(520px,calc(100vw-24px))] flex-col overflow-hidden rounded-surface border border-[var(--glass-border-hi)] bg-[rgba(22,22,25,0.97)] shadow-[0_24px_70px_rgba(0,0,0,0.54)]">
        <div className="border-b border-[var(--glass-border)] px-4 py-3">
          <span className="mono text-ui font-semibold uppercase tracking-[1.2px] text-[var(--text-secondary)]">
            Different model for this session
          </span>
        </div>

        <div className="flex flex-col gap-3 px-4 py-4">
          <div className="flex flex-col gap-1.5">
            <Row label="Recorded under" value={pending.recorded.modelId} detail={formatWindow(recordedWindow)} />
            <Row label="Sending with" value={pending.current.modelId} detail={formatWindow(pending.current.contextMax)} />
          </div>

          <p className="text-body font-semibold leading-[1.55] text-[var(--text-secondary)]">
            Continuing resets this session&rsquo;s <strong className="text-[var(--text-primary)]">context counter</strong>:
            what it recorded was measured against a different model and does not carry over.{" "}
            <strong className="text-[var(--text-primary)]">Spend is kept</strong> and continues to be tracked per model.
          </p>

          {pending.willCompact === true && (
            <p
              data-model-change-will-compact
              className="rounded-panel border border-[rgba(var(--mode-accent-rgb),0.3)] bg-[rgba(var(--mode-accent-rgb),0.06)] px-3 py-2 text-body font-semibold leading-[1.5] text-[var(--text-primary)]"
            >
              This conversation will be compacted before the message is sent — it does not fit
              the new model&rsquo;s context window.
            </p>
          )}

          <p className="text-ui font-semibold leading-[1.5] text-[var(--text-muted)]">
            Cancel leaves the session open and unchanged. To keep the original counters, switch
            back to {pending.recorded.modelId} before sending.
          </p>
        </div>

        <div className="flex shrink-0 items-center justify-end gap-2 border-t border-[var(--glass-border)] px-4 py-3">
          <button
            data-model-change-cancel
            onClick={store.getState().dismissModelChange}
            className="rounded-panel border border-[var(--glass-border)] px-3 py-1.5 text-ui font-bold text-[var(--text-secondary)] hover:text-[var(--text-primary)]"
          >
            Cancel
          </button>
          <button
            data-model-change-continue
            onClick={() => void store.getState().acknowledgeModelChange()}
            className="rounded-panel border border-[rgba(var(--mode-accent-rgb),0.4)] bg-[rgba(var(--mode-accent-rgb),0.12)] px-3 py-1.5 text-ui font-bold text-[var(--text-primary)] hover:bg-[rgba(var(--mode-accent-rgb),0.2)]"
          >
            Continue with {pending.current.modelId}
          </button>
        </div>
      </div>
    </div>,
    document.body,
  );
}

function Row({ label, value, detail }: { label: string; value: string; detail: string }) {
  return (
    <div className="flex items-baseline gap-2">
      <span className="mono w-[104px] shrink-0 text-label font-bold uppercase tracking-[1.1px] text-[var(--text-muted)]">
        {label}
      </span>
      <span className="mono break-all text-ui font-semibold text-[var(--text-primary)]">{value}</span>
      <span className="mono ml-auto shrink-0 text-label font-semibold text-[var(--text-muted)]">{detail}</span>
    </div>
  );
}
