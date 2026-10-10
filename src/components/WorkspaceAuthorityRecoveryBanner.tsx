import { useEffect, useState } from "react";
import { AlertTriangle, ShieldCheck, X } from "lucide-react";
import { useFocusedSessionId } from "../stores/surfaceFocusStore";
import { describeError } from "../lib/describeError";
import {
  workspaceAuthorityRecoveryPreview,
  workspaceAuthorityRecoverMain,
  type WorkspaceAuthorityRecoveryPreview,
  type WorkspaceAuthorityRecoveryReceipt,
} from "../ipc/sessions";

/** User-controlled replacement of a destroyed authority identity, not a silent
 * fallback from an unreadable record to a directory with broader permissions. */
export function WorkspaceAuthorityRecoveryBanner() {
  const sessionId = useFocusedSessionId();
  const [preview, setPreview] = useState<WorkspaceAuthorityRecoveryPreview | null>(null);
  const [receipt, setReceipt] = useState<WorkspaceAuthorityRecoveryReceipt | null>(null);
  const [dismissedFor, setDismissedFor] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let mounted = true;
    setPreview(null);
    setReceipt(null);
    setError(null);
    if (sessionId) {
      void workspaceAuthorityRecoveryPreview(sessionId)
        .then((next) => { if (mounted) setPreview(next); })
        .catch((cause) => {
          // Never advertise recovery when the authority diagnosis itself fails.
          // The original execution error continues to fail closed.
          if (mounted) console.warn("Workspace recovery preview unavailable:", describeError(cause));
        });
    }
    return () => { mounted = false; };
  }, [sessionId]);

  const recover = async () => {
    if (!preview || busy || receipt) return;
    setBusy(true);
    setError(null);
    try {
      const next = await workspaceAuthorityRecoverMain(preview);
      setReceipt(next);
      setPreview(null);
    } catch (cause) {
      setError(describeError(cause));
    } finally {
      setBusy(false);
    }
  };

  if (!sessionId || dismissedFor === sessionId || (!preview && !receipt)) return null;
  return (
    <section
      data-workspace-authority-recovery="true"
      role="status"
      className="fixed right-5 top-20 z-[132] w-[min(480px,calc(100vw-40px))] rounded-panel border border-[var(--border)] bg-[var(--bg-elevated)] p-4 text-[var(--text-primary)] shadow-xl"
    >
      <div className="flex items-center gap-2 font-semibold">
        {preview ? <AlertTriangle size={18} className="text-[var(--status-amber)]" />
          : <ShieldCheck size={18} className="text-[var(--status-green)]" />}
        <span>{preview ? "Workspace record recovery available" : "Workspace authority renewed"}</span>
        <button
          type="button"
          aria-label="Dismiss workspace recovery notice"
          data-workspace-recovery-dismiss="true"
          disabled={busy}
          onClick={() => setDismissedFor(sessionId)}
          className="ml-auto rounded-panel p-1 text-[var(--text-secondary)] hover:bg-[var(--bg-hover)]"
        >
          <X size={18} />
        </button>
      </div>
      {preview ? (
        <>
          <p className="mt-2 break-words text-body text-[var(--text-secondary)]">
            The workspace's durable identity is corrupted. Recovery archives its exact bytes,
            {preview.recoveryKind === "main_direct"
              ? " verifies the project root and saved session policy"
              : " verifies the terminal worker's checkout, ownership and independent metadata"},
            then issues a new identity. Old execution permits remain invalid; no worker checkout is deleted.
            Existing integration-parent references are not silently rewritten.
          </p>
          <p className="mt-2 break-all text-body text-[var(--text-secondary)]">{preview.sourceRoot}</p>
          <button
            type="button"
            data-workspace-recovery-confirm="true"
            disabled={busy}
            onClick={() => void recover()}
            className="mt-3 rounded-panel border border-[var(--border)] px-3 py-2 text-body font-semibold"
          >
            {busy ? "Recovering…" : "Preserve evidence and renew workspace identity"}
          </button>
        </>
      ) : null}
      {receipt ? (
        <p data-workspace-recovery-success="true" className="mt-2 break-words text-body [overflow-wrap:anywhere]">
          A new workspace identity is recorded. Original evidence is preserved at {receipt.evidenceDirectory}.
          Reopen this session before running new commands. Existing worker integrations remain independently guarded.
        </p>
      ) : null}
      {error ? <p role="alert" className="mt-2 text-body text-[var(--status-red)]">{error}</p> : null}
    </section>
  );
}
