import { useCallback, useEffect, useState } from "react";
import { ShieldAlert, KeyRound, Trash2 } from "lucide-react";
import { listenExecutionEvents, type ExecutionEvent } from "../ipc/executionStream";
import { useChatHistoryStore } from "../stores/chatHistoryStore";
import {
  secretSessionGetState,
  secretRevaultHandle,
  secretDiscardHandle,
  type SessionSecurityView,
  type VaultedHandleView,
} from "../ipc/secrets";

// F3 session-security surface: a tainted-session indicator plus the
// unresolved-handle recovery path (re-provide or discard). Taint reflects an
// explicit Tier-3 plaintext grant; it clears only via `/new` or a successful
// sanitized compact (backend-owned), never by dismissing this banner.
function refreshesOn(event: ExecutionEvent): boolean {
  return (
    event.type === "chatSecretVaulted" ||
    event.type === "chatPlaintextSecretApproved" ||
    event.type === "compactCheckpointInstalled"
  );
}

export function SessionSecurityBanner() {
  const sessionId = useChatHistoryStore((state) => state.sessionId);
  const [view, setView] = useState<SessionSecurityView | null>(null);

  const reload = useCallback(async () => {
    if (!sessionId) {
      setView(null);
      return;
    }
    try {
      setView(await secretSessionGetState(sessionId));
    } catch {
      // A transient backend error must not surface as a security claim.
      setView(null);
    }
  }, [sessionId]);

  useEffect(() => {
    void reload();
    let unlisten: (() => void) | null = null;
    void listenExecutionEvents((event) => {
      if (refreshesOn(event)) void reload();
    }).then((next) => {
      unlisten = next;
    });
    return () => unlisten?.();
  }, [reload]);

  if (!view || (!view.tainted && view.unresolvedHandles.length === 0)) {
    return null;
  }

  return (
    <div
      data-session-security-banner="true"
      data-tainted={view.tainted}
      className="mx-auto mt-2 w-full max-w-[1280px] rounded-[10px] border border-[rgba(217,160,85,0.4)] bg-[rgba(45,32,10,0.92)] px-4 py-2.5 text-[var(--text-primary)]"
    >
      {view.tainted ? (
        <div className="flex items-center gap-2">
          <ShieldAlert size={16} className="shrink-0 text-[var(--status-amber,#d9a055)]" />
          <div className="min-w-0">
            <div className="mono text-[10px] font-semibold uppercase tracking-[1.2px] text-[var(--status-amber,#d9a055)]">
              Context Tainted — Plaintext Secret Exposed
            </div>
            <div className="text-[12px] text-[var(--text-secondary)]">
              A raw secret was sent to the model in this session. Clears on{" "}
              <span className="mono">/new</span> or a successful <span className="mono">/compact</span>.
            </div>
          </div>
        </div>
      ) : null}

      {view.unresolvedHandles.length > 0 ? (
        <div className={view.tainted ? "mt-2 border-t border-[rgba(217,160,85,0.25)] pt-2" : ""}>
          <div className="mono mb-1 text-[10px] font-semibold uppercase tracking-[1.2px] text-[var(--status-amber,#d9a055)]">
            Unresolved Vaulted Secrets
          </div>
          <div className="flex flex-col gap-1.5">
            {view.unresolvedHandles.map((handle) => (
              <UnresolvedHandleRow key={handle.handle} handle={handle} onChanged={() => void reload()} />
            ))}
          </div>
        </div>
      ) : null}
    </div>
  );
}

function UnresolvedHandleRow({
  handle,
  onChanged,
}: {
  handle: VaultedHandleView;
  onChanged: () => void;
}) {
  const [value, setValue] = useState("");
  const [busy, setBusy] = useState(false);

  const reprovide = async () => {
    if (!value.trim()) return;
    setBusy(true);
    try {
      await secretRevaultHandle(handle.handle, value);
      setValue("");
      onChanged();
    } finally {
      setBusy(false);
    }
  };

  const discard = async () => {
    setBusy(true);
    try {
      await secretDiscardHandle(handle.handle);
      onChanged();
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="flex items-center gap-2" data-unresolved-handle={handle.handle}>
      <span className="mono shrink-0 text-[11px] text-[var(--text-secondary)]">
        {handle.kind} ({handle.preview})
      </span>
      <input
        type="password"
        value={value}
        disabled={busy}
        placeholder="Re-provide value…"
        onChange={(event) => setValue(event.target.value)}
        className="min-w-0 flex-1 rounded-[6px] border border-[rgba(255,255,255,0.12)] bg-[rgba(0,0,0,0.3)] px-2 py-1 text-[12px] text-[var(--text-primary)]"
      />
      <button
        type="button"
        disabled={busy || !value.trim()}
        onClick={() => void reprovide()}
        className="flex h-7 shrink-0 items-center gap-1 rounded-[6px] border border-[rgba(120,170,255,0.4)] bg-[rgba(120,170,255,0.12)] px-2 text-[11px] font-semibold hover:bg-[rgba(120,170,255,0.2)] disabled:opacity-40"
      >
        <KeyRound size={12} />
        Re-provide
      </button>
      <button
        type="button"
        disabled={busy}
        onClick={() => void discard()}
        className="flex h-7 shrink-0 items-center gap-1 rounded-[6px] border border-[rgba(217,85,85,0.4)] bg-[rgba(217,85,85,0.12)] px-2 text-[11px] font-semibold hover:bg-[rgba(217,85,85,0.2)] disabled:opacity-40"
      >
        <Trash2 size={12} />
        Discard
      </button>
    </div>
  );
}
