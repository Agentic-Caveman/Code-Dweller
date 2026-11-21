import { useState } from "react";
import type { MessagingBridgeId } from "../../ipc/messaging";
import { useMessagingStore } from "../../stores/messagingStore";
import { BRAND_MARKS, BrandIcon } from "../mcc/brandMarks";

/** Session list rows contain their own button; only the actual chat header
 * enables this menu, avoiding nested interactive controls in session lists. */
export function SessionBridgeTags({ sessionId, interactive = false }: { sessionId: string | null; interactive?: boolean }) {
  const state = useMessagingStore((store) => store.state);
  const unbindSession = useMessagingStore((store) => store.unbindSession);
  const [busyBridge, setBusyBridge] = useState<MessagingBridgeId | null>(null);
  const [error, setError] = useState<string | null>(null);
  const bindings = state?.sessionBindings?.filter((binding) => binding.sessionId === sessionId) ?? [];
  if (!bindings.length) return null;
  const unlink = async (bridge: MessagingBridgeId) => {
    if (!sessionId || busyBridge) return;
    setBusyBridge(bridge);
    setError(null);
    try {
      await unbindSession(bridge, sessionId);
    } catch (caught) {
      setError(caught instanceof Error ? caught.message : String(caught));
    } finally {
      setBusyBridge(null);
    }
  };
  const tags = bindings.map(({ bridge }) => interactive ? (
      <details key={bridge} className="relative" data-bridge-session-tag={bridge}>
        <summary
          className="flex cursor-pointer list-none items-center rounded-control p-1 hover:bg-[rgba(255,255,255,0.08)] focus-visible:outline focus-visible:outline-2 focus-visible:outline-[var(--mode-accent)] [&::-webkit-details-marker]:hidden"
          title={BRAND_MARKS[bridge].title + " connected — connection options"}
          aria-label={BRAND_MARKS[bridge].title + " session connection options"}
        >
          <BrandIcon brand={bridge} size={14} />
        </summary>
        <div className="absolute right-0 top-full z-[70] mt-2 w-max max-w-[min(290px,calc(100vw-24px))] rounded-panel border border-[var(--glass-border-hi)] bg-[var(--panel-bg,#202126)] p-2 shadow-xl">
          <button
            type="button"
            data-bridge-session-disconnect={bridge}
            disabled={busyBridge !== null}
            className="block rounded-control px-3 py-2 text-left text-ui text-[var(--text-primary)] hover:bg-[rgba(255,255,255,0.08)] disabled:opacity-50"
            onClick={(event) => { event.stopPropagation(); void unlink(bridge); }}
          >
            {busyBridge === bridge ? "Disconnecting…" : "Disconnect from this session"}
          </button>
          {error && <span role="alert" className="block max-w-64 break-words px-3 text-meta text-[var(--status-red)]">{error}</span>}
        </div>
      </details>
    ) : (
      <span key={bridge} data-bridge-session-tag={bridge} title={BRAND_MARKS[bridge].title + " connected"}>
        <BrandIcon brand={bridge} size={14} />
      </span>
    ));
  // Session list rows contain a wrapping button, so only the chat header may
  // render a flow-content menu. Keep the list-row variant phrasing-only.
  return interactive
    ? <div className="inline-flex shrink-0 items-center gap-1.5" role="group" aria-label="Connected messaging bridges" data-session-bridge-tags>{tags}</div>
    : <span className="inline-flex shrink-0 items-center gap-1.5" role="group" aria-label="Connected messaging bridges" data-session-bridge-tags>{tags}</span>;
}
