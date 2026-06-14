import { AlertTriangle, Globe, Lock } from "lucide-react";
import type { GrantRequirements } from "../ipc/secrets";

// F3 Tier-3 plaintext-grant confirmation. A controlled, presentational modal:
// the parent owns the step (1 = first confirmation, 2 = provider-named second
// confirmation for a remote destination) and calls the backend grant commands.
// Denying leaves the content vaulted (the default, safe path).
export function PlaintextSecretConfirm({
  open,
  secretCount,
  step,
  requirements,
  busy,
  onConfirm,
  onDeny,
}: {
  open: boolean;
  secretCount: number;
  step: 1 | 2;
  requirements: GrantRequirements;
  busy?: boolean;
  onConfirm: () => void;
  onDeny: () => void;
}) {
  if (!open) {
    return null;
  }
  const isSecond = step === 2;
  const warning = isSecond ? requirements.secondWarning ?? "" : requirements.firstWarning;
  const title = isSecond
    ? `This secret will leave your machine to ${requirements.provider ?? "the provider"}`
    : "Expose this raw secret to the model?";

  return (
    <div
      data-plaintext-secret-confirm="true"
      data-step={step}
      className="fixed inset-0 z-[150] flex items-center justify-center bg-[rgba(0,0,0,0.55)] p-4"
    >
      <div className="w-full max-w-[440px] rounded-[12px] border border-[rgba(217,160,85,0.5)] bg-[rgba(28,22,12,0.98)] p-5 shadow-[0_24px_64px_rgba(0,0,0,0.55)]">
        <div className="flex items-center gap-2">
          {isSecond ? (
            <Globe size={18} className="text-[var(--status-red)]" />
          ) : (
            <AlertTriangle size={18} className="text-[var(--status-amber,#d9a055)]" />
          )}
          <div className="text-[13px] font-semibold text-[var(--text-primary)]">{title}</div>
        </div>

        <p className="mt-3 text-[12px] leading-relaxed text-[var(--text-secondary)]">{warning}</p>

        <div className="mono mt-3 text-[10px] uppercase tracking-[1.2px] text-[var(--text-secondary)]">
          {secretCount} secret{secretCount === 1 ? "" : "s"} · step {step}
          {requirements.requiresSecondConfirmation ? " of 2" : " of 1"}
        </div>

        <div className="mt-4 flex items-center justify-end gap-2">
          <button
            type="button"
            data-plaintext-secret-deny="true"
            disabled={busy}
            onClick={onDeny}
            className="flex h-9 items-center gap-2 rounded-[8px] border border-[rgba(120,170,255,0.4)] bg-[rgba(120,170,255,0.12)] px-3 text-[12px] font-semibold hover:bg-[rgba(120,170,255,0.2)] disabled:opacity-40"
          >
            <Lock size={14} />
            Keep vaulted
          </button>
          <button
            type="button"
            data-plaintext-secret-confirm-button="true"
            disabled={busy}
            onClick={onConfirm}
            className="flex h-9 items-center gap-2 rounded-[8px] border border-[rgba(217,85,85,0.5)] bg-[rgba(217,85,85,0.16)] px-3 text-[12px] font-semibold hover:bg-[rgba(217,85,85,0.24)] disabled:opacity-40"
          >
            {isSecond ? `Send to ${requirements.provider ?? "provider"}` : "Expose raw secret"}
          </button>
        </div>
      </div>
    </div>
  );
}
