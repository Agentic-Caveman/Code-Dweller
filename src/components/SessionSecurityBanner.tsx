import { useCallback, useEffect, useState } from "react";
import { ShieldAlert, KeyRound, Trash2, RefreshCw } from "lucide-react";
import { listenExecutionEvents, type ExecutionEvent } from "../ipc/executionStream";
import { useFocusedSessionId } from "../stores/surfaceFocusStore";
import {
  secretSessionGetState,
  secretRevaultHandle,
  secretDiscardHandle,
  type SessionSecurityView,
  type UnresolvedHandleView,
  type UnresolvedReason,
} from "../ipc/secrets";

// F3 session-security surface: a tainted-session indicator plus the
// unresolved-handle recovery path. Taint reflects an explicit Tier-3 plaintext
// grant; it clears only via `/new` or a successful sanitized compact
// (backend-owned), never by dismissing this banner.
//
// Unresolved handles (F3-6) are grouped by cause and given honest, per-reason
// copy. None of these reasons detects tampering — three of the four are
// mundane. Actions are gated by reason: a transient store error
// (`credentialUnreadable`) offers retry only, never a destructive discard,
// because the value is probably intact.
const REASON_META: Record<
  UnresolvedReason,
  {
    title: string;
    body: string;
    allowReprovide: boolean;
    allowDiscard: boolean;
    allowRetry: boolean;
  }
> = {
  fingerprintMismatch: {
    title: "A stored secret no longer matches what was recorded",
    body: "The stored value doesn't match its recorded fingerprint — an interrupted write, a restored backup, or a hand edit. The value can't be trusted; re-provide it rather than relying on what's stored.",
    allowReprovide: true,
    allowDiscard: true,
    allowRetry: false,
  },
  indexUnreadable: {
    title: "Couldn't read the secret index",
    body: "The index file is unreadable or corrupted — usually antivirus, a sync tool, or an interrupted write, not anything malicious. Secrets in the secure store were not exposed. Restart Code Dweller; if it persists, re-provide or discard.",
    allowReprovide: true,
    allowDiscard: true,
    allowRetry: true,
  },
  credentialUnreadable: {
    title: "Couldn't reach the secure store",
    body: "Reading these secrets returned an error — usually transient. The values are likely intact, so don't discard them. Retry, or restart Code Dweller.",
    allowReprovide: false,
    allowDiscard: false,
    allowRetry: true,
  },
  credentialMissing: {
    title: "Vaulted secrets missing from the secure store",
    body: "Their entries were removed outside Code Dweller. The values are unrecoverable but were never exposed. Re-provide the ones you still need, or discard the rest.",
    allowReprovide: true,
    allowDiscard: true,
    allowRetry: false,
  },
};

// Fixed display order: most worth attention first.
const REASON_ORDER: UnresolvedReason[] = [
  "fingerprintMismatch",
  "indexUnreadable",
  "credentialUnreadable",
  "credentialMissing",
];

function refreshesOn(event: ExecutionEvent): boolean {
  return (
    event.type === "chatPlaintextSecretApproved" ||
    event.type === "compactCheckpointInstalled"
  );
}

export function SessionSecurityBanner() {
  // App-level banner, rendered outside every surface: it describes the session
  // on screen. Presentation only.
  const sessionId = useFocusedSessionId();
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

  const groups = REASON_ORDER.map((reason) => ({
    reason,
    handles: view.unresolvedHandles.filter((handle) => handle.reason === reason),
  })).filter((group) => group.handles.length > 0);

  return (
    <div
      data-session-security-banner="true"
      data-tainted={view.tainted}
      className="mx-auto mt-2 w-full max-w-[1280px] rounded-surface border border-[rgba(217,160,85,0.4)] bg-[rgba(45,32,10,0.92)] px-4 py-2.5 text-[var(--text-primary)]"
    >
      {view.tainted ? (
        <div className="flex items-center gap-2">
          <ShieldAlert size={16} className="shrink-0 text-[var(--status-amber,#d9a055)]" />
          <div className="min-w-0">
            <div className="mono text-meta font-semibold uppercase tracking-[1.2px] text-[var(--status-amber,#d9a055)]">
              Context Tainted — Plaintext Secret Exposed
            </div>
            <div className="text-body text-[var(--text-secondary)]">
              A raw secret was sent to the model in this session. Clears on{" "}
              <span className="mono">/new</span> or a successful <span className="mono">/compact</span>.
            </div>
          </div>
        </div>
      ) : null}

      {groups.map((group, index) => (
        <UnresolvedGroup
          key={group.reason}
          reason={group.reason}
          handles={group.handles}
          separated={view.tainted || index > 0}
          onChanged={() => void reload()}
        />
      ))}
    </div>
  );
}

function UnresolvedGroup({
  reason,
  handles,
  separated,
  onChanged,
}: {
  reason: UnresolvedReason;
  handles: UnresolvedHandleView[];
  separated: boolean;
  onChanged: () => void;
}) {
  const meta = REASON_META[reason];
  const [busy, setBusy] = useState(false);

  const discardAll = async () => {
    setBusy(true);
    try {
      for (const handle of handles) {
        await secretDiscardHandle(handle.handle);
      }
      onChanged();
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className={separated ? "mt-2 border-t border-[rgba(217,160,85,0.25)] pt-2" : ""}>
      <div className="flex items-center justify-between gap-2">
        <div className="mono text-meta font-semibold uppercase tracking-[1.2px] text-[var(--status-amber,#d9a055)]">
          {meta.title} ({handles.length})
        </div>
        <div className="flex shrink-0 items-center gap-1.5">
          {meta.allowRetry ? (
            <button
              type="button"
              disabled={busy}
              onClick={() => onChanged()}
              className="flex h-6 items-center gap-1 rounded-control border border-[rgba(95,168,220,0.4)] bg-[rgba(95,168,220,0.12)] px-2 text-meta font-semibold hover:bg-[rgba(95,168,220,0.2)] disabled:opacity-40"
            >
              <RefreshCw size={11} />
              Retry
            </button>
          ) : null}
          {meta.allowDiscard && handles.length > 1 ? (
            <button
              type="button"
              disabled={busy}
              onClick={() => void discardAll()}
              className="flex h-6 items-center gap-1 rounded-control border border-[rgba(217,85,85,0.4)] bg-[rgba(217,85,85,0.12)] px-2 text-meta font-semibold hover:bg-[rgba(217,85,85,0.2)] disabled:opacity-40"
            >
              <Trash2 size={11} />
              Discard all {handles.length}
            </button>
          ) : null}
        </div>
      </div>
      <div className="mt-0.5 mb-1.5 text-body text-[var(--text-secondary)]">{meta.body}</div>
      <div className="flex flex-col gap-1.5">
        {handles.map((handle) => (
          <UnresolvedHandleRow
            key={handle.handle}
            handle={handle}
            allowReprovide={meta.allowReprovide}
            allowDiscard={meta.allowDiscard}
            onChanged={onChanged}
          />
        ))}
      </div>
    </div>
  );
}

function formatCreatedAt(iso: string): string {
  const date = new Date(iso);
  return Number.isNaN(date.getTime()) ? iso : date.toLocaleString();
}

function UnresolvedHandleRow({
  handle,
  allowReprovide,
  allowDiscard,
  onChanged,
}: {
  handle: UnresolvedHandleView;
  allowReprovide: boolean;
  allowDiscard: boolean;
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
      <span
        className="mono shrink-0 text-ui text-[var(--text-secondary)]"
        title={`vaulted ${formatCreatedAt(handle.createdAt)}`}
      >
        {handle.kind} ({handle.preview})
      </span>
      {allowReprovide ? (
        <>
          <input
            type="password"
            value={value}
            disabled={busy}
            placeholder="Re-provide value…"
            onChange={(event) => setValue(event.target.value)}
            className="min-w-0 flex-1 rounded-control border border-[rgba(255,255,255,0.12)] bg-[rgba(0,0,0,0.3)] px-2 py-1 text-body text-[var(--text-primary)]"
          />
          <button
            type="button"
            disabled={busy || !value.trim()}
            onClick={() => void reprovide()}
            className="flex h-7 shrink-0 items-center gap-1 rounded-control border border-[rgba(95,168,220,0.4)] bg-[rgba(95,168,220,0.12)] px-2 text-ui font-semibold hover:bg-[rgba(95,168,220,0.2)] disabled:opacity-40"
          >
            <KeyRound size={12} />
            Re-provide
          </button>
        </>
      ) : (
        <span className="min-w-0 flex-1 text-ui text-[var(--text-tertiary,var(--text-secondary))]">
          vaulted {formatCreatedAt(handle.createdAt)}
        </span>
      )}
      {allowDiscard ? (
        <button
          type="button"
          disabled={busy}
          onClick={() => void discard()}
          className="flex h-7 shrink-0 items-center gap-1 rounded-control border border-[rgba(217,85,85,0.4)] bg-[rgba(217,85,85,0.12)] px-2 text-ui font-semibold hover:bg-[rgba(217,85,85,0.2)] disabled:opacity-40"
        >
          <Trash2 size={12} />
          Discard
        </button>
      ) : null}
    </div>
  );
}
