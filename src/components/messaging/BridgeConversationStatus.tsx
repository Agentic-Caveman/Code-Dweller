import { useEffect, useState } from "react";
import type { MessagingBridgeId } from "../../ipc/messaging";
import { useMessagingStore } from "../../stores/messagingStore";
import { listSessionCatalog } from "../../stores/sessionCatalog";

export function BridgeConversationStatus({ bridge }: { bridge: MessagingBridgeId }) {
  const sessionId = useMessagingStore((store) => store.state?.sessionBindings?.find((entry) => entry.bridge === bridge)?.sessionId);
  const unbindSession = useMessagingStore((store) => store.unbindSession);
  const [title, setTitle] = useState<string | null>(null);
  const [unbinding, setUnbinding] = useState(false);
  const [error, setError] = useState<string | null>(null);
  useEffect(() => {
    let cancelled = false;
    setTitle(null);
    if (sessionId) void listSessionCatalog().then((sessions) => {
      if (!cancelled) setTitle(sessions.find((session) => session.sessionId === sessionId)?.title ?? null);
    }).catch(() => undefined);
    return () => { cancelled = true; };
  }, [sessionId]);
  return <div className="mt-4 rounded-panel bg-[rgba(255,255,255,0.035)] px-3 py-2.5" data-messaging-session-connection={bridge}>
    <div className="flex min-w-0 flex-wrap items-center justify-between gap-2">
      <div className="min-w-0 text-ui font-semibold text-[var(--text-primary)]">
        {sessionId ? title ? "Conversation: " + title : "Conversation selected" : "No conversation selected"}
      </div>
      {sessionId && (
        <button
          type="button"
          data-bridge-conversation-unbind={bridge}
          disabled={unbinding}
          onClick={() => {
            setUnbinding(true);
            setError(null);
            void unbindSession(bridge, sessionId)
              .catch((caught) => setError(caught instanceof Error ? caught.message : String(caught)))
              .finally(() => setUnbinding(false));
          }}
          className="rounded-control border border-[var(--glass-border-hi)] px-2.5 py-1.5 text-ui text-[var(--text-secondary)] hover:text-[var(--text-primary)] disabled:opacity-50"
        >
          {unbinding ? "Disconnecting…" : "Disconnect from this session"}
        </button>
      )}
    </div>
    <p className="m-0 mt-1 text-ui leading-5 text-[var(--text-secondary)]">
      Send <code className="text-[var(--mode-accent)]">/{bridge}</code> in {sessionId ? "another" : "a"} Code Dweller conversation to {sessionId ? "move the connection" : "connect it"}.
      {" "}That conversation uses its own model and project.
    </p>
    {sessionId && <p className="m-0 mt-1 text-meta text-[var(--text-muted)]">Disconnecting this conversation leaves the bridge account, authentication, and allowed senders intact.</p>}
    {error && <p role="alert" className="m-0 mt-2 break-words text-ui text-[var(--status-red)]">{error}</p>}
  </div>;
}
