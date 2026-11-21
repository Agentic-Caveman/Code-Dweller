import { useCallback, useEffect, useState } from "react";
import { ShieldAlert, KeyRound, Trash2, RefreshCw, ChevronDown, X } from "lucide-react";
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

// F3 session-security surface: a compact status notice plus the unresolved
// handle recovery path. Tier-3 approval means the detector found a *possible*
// secret and the user permitted unhidden text; it does not prove the detected
// value was actually a credential. Hiding this UI does NOT clear backend taint
// or relax egress protection.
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

/** Security state and notice presentation are separate: a minimized notice
 * never changes the backend taint flag or strict egress mode. */
export function SessionTaintNotice({
  reason,
  minimized,
  details,
  onMinimize,
  onRestore,
  onToggleDetails,
}: {
  reason: string | null | undefined;
  minimized: boolean;
  details: boolean;
  onMinimize: () => void;
  onRestore: () => void;
  onToggleDetails: () => void;
}) {
  // An unreadable taint store must not be presented as a false-positive
  // detector result. It is a different, fail-closed security condition.
  const possibleSecret = reason === "tier3-plaintext-grant";
  const heading = possibleSecret
    ? "Possible sensitive text approved for sharing"
    : "Session security state needs attention";

  if (minimized && possibleSecret) {
    return (
      <button
        type="button"
        data-taint-notice-minimized="true"
        onClick={onRestore}
        title="Security protections remain active. Show session notice."
        className="flex items-center gap-1.5 rounded-control px-2 py-1 text-meta text-[var(--status-amber,#d9a055)] hover:bg-[rgba(217,160,85,0.10)]"
      >
        <ShieldAlert size={13} />
        <span>Security notice</span>
        <ChevronDown size={12} />
      </button>
    );
  }

  return (
    <div className="min-w-0" data-taint-notice="true">
      <div className="flex flex-wrap items-center gap-x-2 gap-y-1">
        <ShieldAlert size={14} className="shrink-0 text-[var(--status-amber,#d9a055)]" />
        <span className="text-meta font-medium text-[var(--status-amber,#d9a055)]">{heading}</span>
        <button
          type="button"
          aria-expanded={details}
          onClick={onToggleDetails}
          className="text-meta underline underline-offset-2 hover:text-[var(--text-primary)]"
        >
          {details ? "Less" : "Details"}
        </button>
        {possibleSecret ? (
          <button
            type="button"
            data-taint-notice-minimize="true"
            onClick={onMinimize}
            aria-label="Minimize security notice without clearing session protection"
            title="Minimize notice (security protections stay active)"
            className="ml-auto flex items-center gap-1 rounded-control px-1.5 py-0.5 text-meta text-[var(--text-secondary)] hover:bg-[rgba(217,160,85,0.12)]"
          >
            <X size={13} />
            <span>Minimize</span>
          </button>
        ) : null}
      </div>
      {details ? (
        <p className="mt-1 text-meta text-[var(--text-secondary)]">
          {possibleSecret
            ? "Code Dweller detected a possible credential and you approved sending the original text. The detection may have been a false positive; it is not proof that a real secret was exposed. Backend protections remain strict until a new session or successful sanitized /compact. Minimizing only hides this notice."
            : "Code Dweller cannot verify this session's secret-protection history, so it is keeping strict protections active. A new session or a proven sanitized /compact may restore a clean context."}
        </p>
      ) : null}
    </div>
  );
}

export function SessionSecurityBanner() {
  // App-level banner, rendered outside every surface: it describes the session
  // on screen. Presentation only.
  const sessionId = useFocusedSessionId();
  const [view, setView] = useState<SessionSecurityView | null>(null);
  const [minimized, setMinimized] = useState(false);
  const [details, setDetails] = useState(false);

  useEffect(() => {
    setMinimized(false);
    setDetails(false);
  }, [sessionId]);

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
      if (
        event.type === "chatPlaintextSecretApproved"
        && event.confirmationResult === "approved"
        && event.sessionId === sessionId
      ) {
        // A subsequent approved send needs a fresh visible notice, even if
        // an earlier false-positive notice was minimized.
        setMinimized(false);
      }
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
      className={`mx-auto mt-1 rounded-control border border-[rgba(217,160,85,0.3)] bg-[rgba(45,32,10,0.93)] text-[var(--text-primary)] ${groups.length ? "w-full max-w-[1280px] px-3 py-2" : "w-fit max-w-[calc(100%-20px)] px-2 py-1"}`}
    >
      {view.tainted ? (
        <SessionTaintNotice
          reason={view.taintReason}
          minimized={minimized}
          details={details}
          onMinimize={() => { setMinimized(true); setDetails(false); }}
          onRestore={() => setMinimized(false)}
          onToggleDetails={() => setDetails((current) => !current)}
        />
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
