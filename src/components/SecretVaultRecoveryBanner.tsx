import { useEffect, useState } from "react";
import { AlertTriangle, CheckCircle2, X } from "lucide-react";
import {
  secretVaultRecoveryStatus,
  secretVaultRecoverIndex,
  type SecretVaultRecoveryReceipt,
  type SecretVaultRecoveryStatus,
} from "../ipc/secretVaultRecovery";
import { describeError } from "../lib/describeError";

export function SecretVaultRecoveryBanner() {
  const [status, setStatus] = useState<SecretVaultRecoveryStatus | null>(null);
  const [busy, setBusy] = useState(false);
  const [confirmReset, setConfirmReset] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [receipt, setReceipt] = useState<SecretVaultRecoveryReceipt | null>(null);
  const [dismissed, setDismissed] = useState(false);

  useEffect(() => {
    let active = true;
    void secretVaultRecoveryStatus().then((next) => {
      if (active) setStatus(next);
    }).catch(() => {});
    return () => { active = false; };
  }, []);

  const recover = async (allowUnverified: boolean) => {
    if (busy || !status?.indexUntrusted || !status.indexFingerprint) return;
    if (allowUnverified && !confirmReset) return;
    setBusy(true);
    setError(null);
    try {
      const result = await secretVaultRecoverIndex(status.indexFingerprint, allowUnverified);
      setReceipt(result);
      // The recovery command only returns a receipt after publishing the new
      // index. Do not leave the old red 'required' state displayed if the
      // follow-up status refresh happens to fail.
      setStatus((current) => current ? { ...current, indexUntrusted: false } : null);
      void secretVaultRecoveryStatus().then(setStatus).catch(() => undefined);
      setConfirmReset(false);
    } catch (cause) {
      setError(describeError(cause));
    } finally {
      setBusy(false);
    }
  };

  if (dismissed || (!status?.indexUntrusted && !receipt)) return null;
  const recoveryRequired = status?.indexUntrusted === true;
  return (
    <section
      data-secret-vault-recovery="true"
      role="status"
      className="fixed right-5 top-16 z-[135] max-h-[min(65vh,520px)] w-[min(540px,calc(100vw-40px))] overflow-y-auto rounded-panel border border-[var(--border)] bg-[var(--bg-elevated)] p-4 text-[var(--text-primary)] shadow-xl"
    >
      <div className={`flex items-center gap-2 font-semibold ${recoveryRequired ? "text-[var(--status-red)]" : "text-[var(--status-green)]"}`}>
        {recoveryRequired ? <AlertTriangle size={18} /> : <CheckCircle2 size={18} />}
        <span>{recoveryRequired ? "Secret vault recovery required" : "Secret vault recovery completed"}</span>
        <button
          type="button"
          aria-label="Dismiss secret vault recovery notice"
          data-vault-recovery-dismiss="true"
          disabled={busy}
          onClick={() => setDismissed(true)}
          className="ml-auto rounded-panel p-1 text-[var(--text-secondary)] hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)] disabled:opacity-50"
        >
          <X size={18} />
        </button>
      </div>
      {recoveryRequired ? (
        <>
          <p className="mt-2 text-body text-[var(--text-secondary)]">
            Existing sessions can be opened with detected credentials masked, but are read-only until the vault is recovered. No conversation files have been discarded.
          </p>
          <p className="mt-2 text-body text-[var(--text-secondary)]">
            Verified recovery reconstructs the index from the encrypted credential store. Both choices preserve the original index and encrypted store in an evidence directory before changing anything.
          </p>
          <button
            type="button"
            data-vault-recover-verified="true"
            disabled={busy || !status.encryptedStorePresent || !status.indexFingerprint}
            onClick={() => void recover(false)}
            className="mt-3 rounded-panel border border-[var(--border)] px-3 py-2 text-body font-semibold"
          >
            Recover index from encrypted store
          </button>
          <label className="mt-3 flex items-start gap-2 text-body text-[var(--text-secondary)]">
            <input
              type="checkbox"
              data-vault-confirm-reset="true"
              checked={confirmReset}
              onChange={(event) => setConfirmReset(event.target.checked)}
            />
            I understand a new empty index will leave old credential handles unresolved. The encrypted store and original index will be preserved for later recovery.
          </label>
          <button
            type="button"
            data-vault-recover-unverified="true"
            disabled={busy || !confirmReset || !status.indexFingerprint}
            onClick={() => void recover(true)}
            className="mt-2 rounded-panel border border-[rgba(217,85,85,0.48)] px-3 py-2 text-body font-semibold"
          >
            Preserve evidence & reset index
          </button>
          {error ? <p role="alert" className="mt-2 text-body text-[var(--status-red)]">{error}</p> : null}
        </>
      ) : null}
      {receipt ? (
        <p data-vault-recovery-success="true" className="mt-2 break-words text-body [overflow-wrap:anywhere]">
          {receipt.verifiedFromEncryptedStore ? `Recovered ${receipt.recoveredHandles} credential handles.` : "Created a new empty index."}
          {" "}Original evidence preserved at {receipt.evidenceDirectory}. Reload the affected session to exit read-only mode.
        </p>
      ) : null}
    </section>
  );
}
