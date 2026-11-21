import { useEffect, useState } from "react";
import { AlertTriangle, Globe, Lock } from "lucide-react";
import { useDismissableOverlay } from "../lib/useDismissableOverlay";
import { releaseOverlayFocus } from "../lib/overlayFocus";
import type { GrantRequirements } from "../ipc/secrets";
import type { PlaintextSecretConfirmRequest } from "../stores/plaintextSecretConfirmStore";
import {
  registerPlaintextSecretConfirmHost,
  settlePlaintextSecretConfirmation,
  settlePlaintextSecretNonsecret,
  usePlaintextSecretConfirmStore,
} from "../stores/plaintextSecretConfirmStore";

// Mounted once at the app root. Shows whatever step the send flow is waiting
// on and answers it; see plaintextSecretConfirmStore for why every exit other
// than the confirm button is a denial.
export function PlaintextSecretConfirmHost() {
  const pending = usePlaintextSecretConfirmStore((state) => state.pending);
  useEffect(() => registerPlaintextSecretConfirmHost(), []);
  if (!pending) {
    return null;
  }
  return (
    <PlaintextSecretConfirm
      key={pending.id}
      open
      step={pending.step}
      secretCount={pending.secretCount}
      requirements={pending.requirements}
      origin={pending.origin}
      originName={pending.originName}
      locations={pending.locations}
      revealLocalMatch={pending.revealLocalMatch}
      onConfirm={() => settlePlaintextSecretConfirmation(pending.id, true)}
      onDeny={() => settlePlaintextSecretConfirmation(pending.id, false)}
      onNotSecret={() => settlePlaintextSecretNonsecret(pending.id)}
    />
  );
}

const DETECTOR_LABELS: Record<string, string> = {
  "high-entropy": "Long random-looking text",
  "aws-access-key": "AWS-style access key",
  "stripe-secret-key": "Stripe-style secret key",
  "anthropic-token": "Anthropic-style token",
  "google-api-key": "Google API key pattern",
  "github-token": "GitHub token pattern",
  "slack-token": "Slack token pattern",
  "jwt": "JWT pattern",
  "private-key-block": "Private-key block",
  "url-userinfo-password": "Credentials in a URL",
  "keyword-assignment": "Credential-like assignment",
};

function safeDetectorLabel(kind: string): string {
  return DETECTOR_LABELS[kind] ?? "Other credential-like pattern";
}

function originLabel(origin: PlaintextSecretConfirmRequest["origin"]): string {
  switch (origin) {
    case "agent": return "Message received from another agent";
    case "workflow": return "Message from an automated workflow";
    default: return "Message you're sending";
  }
}

function simpleReason(kind: string): string {
  if (kind === "high-entropy") {
    return "This looks like a long, random code. It might be a password or access key, but it could also be a harmless file hash or log ID.";
  }
  if (kind === "keyword-assignment") {
    return "The message contains something written like a password or access key. Code Dweller cannot tell whether it is real.";
  }
  return "The text matches a format commonly used for passwords or access keys. That does not prove it is a real secret.";
}

// F3 secret confirmation. Tier-3 Share requires one or two explicit grants;
// Not a secret is a separate single-message human review, with no taint.
// Dismissal/escape/outside click/initial focus all mean Keep hidden.
export function PlaintextSecretConfirm({
  open,
  secretCount,
  step,
  requirements,
  origin,
  originName,
  locations,
  revealLocalMatch,
  busy,
  onConfirm,
  onDeny,
  onNotSecret,
}: {
  open: boolean;
  secretCount: number;
  step: 1 | 2;
  requirements: GrantRequirements;
  origin?: PlaintextSecretConfirmRequest["origin"];
  originName?: PlaintextSecretConfirmRequest["originName"];
  locations?: PlaintextSecretConfirmRequest["locations"];
  revealLocalMatch?: PlaintextSecretConfirmRequest["revealLocalMatch"];
  busy?: boolean;
  onConfirm: () => void;
  onDeny: () => void;
  onNotSecret?: () => void;
}) {
  const [revealed, setRevealed] = useState<Record<number, string>>({});
  const releaseFocus = () => releaseOverlayFocus("[data-plaintext-secret-confirm]");
  const confirmWithoutStealingScroll = () => { releaseFocus(); onConfirm(); };
  const denyWithoutStealingScroll = () => { releaseFocus(); onDeny(); };
  const notSecretWithoutStealingScroll = () => { releaseFocus(); onNotSecret?.(); };
  const overlayRef = useDismissableOverlay<HTMLDivElement>(open, denyWithoutStealingScroll, { disabled: busy });

  if (!open) {
    return null;
  }
  const isSecond = step === 2;
  const warning = isSecond ? requirements.secondWarning ?? "" : requirements.firstWarning;
  const title = isSecond
    ? `Send the unhidden text to ${requirements.provider ?? "the model provider"}?`
    : "Code Dweller found a possible secret";
  const source = originLabel(origin);
  const sender = origin === "agent" && originName?.trim()
    ? ` (${originName.trim().slice(0, 48)})`
    : "";

  return (
    <div
      ref={overlayRef}
      data-plaintext-secret-confirm="true"
      data-step={step}
      className="fixed inset-0 z-[150] flex items-center justify-center bg-[rgba(0,0,0,0.55)] p-4"
    >
      <div
        role="alertdialog"
        aria-modal="true"
        aria-label={title}
        className="w-full max-w-[520px] rounded-surface border border-[rgba(217,160,85,0.5)] bg-[rgba(28,22,12,0.98)] p-5 shadow-[0_24px_64px_rgba(0,0,0,0.55)]">
        <div className="flex items-center gap-2">
          {isSecond ? (
            <Globe size={18} className="text-[var(--status-red)]" />
          ) : (
            <AlertTriangle size={18} className="text-[var(--status-amber,#d9a055)]" />
          )}
          <div className="text-subhead font-semibold text-[var(--text-primary)]">{title}</div>
        </div>

        <p className="mt-3 text-body leading-relaxed text-[var(--text-secondary)]">
          {isSecond ? warning : "Before this message goes to the model, choose whether to keep the suspicious text hidden."}
        </p>

        <div data-plaintext-secret-detection-details="true" className="mt-3 rounded-control border border-[var(--glass-border)] p-3 text-body text-[var(--text-secondary)]">
          <p><strong>Where:</strong> {source}{sender}</p>
          {locations && locations.length > 0 ? (
            <div className="mt-3 max-h-52 space-y-3 overflow-y-auto">
              {locations.map((location, index) => (
                <div key={`${location.kind}-${location.line}-${location.column}-${index}`}>
                  <p>{simpleReason(location.kind)}</p>
                  {location.redactedContext && (
                    <div className="mt-2">
                      <div className="text-label font-semibold">Around the suspicious text:</div>
                      <div data-redacted-secret-context="true" className="mt-1 break-words rounded-control bg-[rgba(0,0,0,0.28)] p-2 font-mono text-label text-[var(--text-primary)] whitespace-pre-wrap">
                        {location.redactedContext}
                      </div>
                    </div>
                  )}
                  {revealLocalMatch && (
                    <div className="mt-2">
                      <button
                        type="button"
                        data-local-secret-reveal={index}
                        className="text-label underline underline-offset-2 hover:text-[var(--text-primary)]"
                        onClick={() => {
                          if (revealed[index] !== undefined) {
                            setRevealed((previous) => {
                              const next = { ...previous };
                              delete next[index];
                              return next;
                            });
                            return;
                          }
                          const value = revealLocalMatch(index);
                          if (value !== null && value !== undefined) {
                            setRevealed((previous) => ({ ...previous, [index]: value }));
                          }
                        }}
                      >
                        {revealed[index] !== undefined ? "Hide detected text" : "Show detected text on this screen only"}
                      </button>
                      {revealed[index] !== undefined && (
                        <div data-locally-revealed-match={index} className="mt-1 max-h-28 overflow-auto break-all rounded-control border border-[var(--status-amber)] p-2 font-mono text-label text-[var(--text-primary)]">
                          {revealed[index].length > 240 ? `${revealed[index].slice(0, 240)}… (truncated on screen)` : revealed[index]}
                        </div>
                      )}
                      <p className="mt-1 text-label">Looking here does not share it with the AI. Others viewing your screen could see it.</p>
                    </div>
                  )}
                </div>
              ))}
              {secretCount > locations.length && <p>+{secretCount - locations.length} other possible secrets not shown</p>}
            </div>
          ) : <p className="mt-2">A suspicious value was detected, but a safe preview is not available.</p>}
          <p className="mt-2 text-label">[hidden] is the text Code Dweller is protecting. No detected secret values are shown here.</p>
          {!isSecond && secretCount <= 5 && locations?.length === secretCount ? (
            <p className="mt-2 text-label">
              Checked each marked value and found no credential? Choose <strong>This is not a secret</strong>.
              Only this message is allowed through unhidden, without tainting the session or revealing other stored secrets.
            </p>
          ) : null}
          <details className="mt-3 text-label">
            <summary className="cursor-pointer">Technical details</summary>
            <div className="mt-2 space-y-1">
              <p>{secretCount} possible secret{secretCount === 1 ? "" : "s"} · confirmation {step}{requirements.requiresSecondConfirmation ? " of 2" : " of 1"}</p>
              {locations?.map((location, index) => (
                <p key={`${location.line}-${location.column}-${index}`}>{safeDetectorLabel(location.kind)} · line {location.line}, column {location.column} of the outgoing message</p>
              ))}
            </div>
          </details>
        </div>

        <div className="mt-4 flex flex-wrap items-center justify-end gap-2">
          {!isSecond && onNotSecret && secretCount <= 5 && locations?.length === secretCount ? (
            <button
              type="button"
              data-plaintext-not-secret="true"
              disabled={busy}
              onClick={notSecretWithoutStealingScroll}
              className="mr-auto flex h-9 items-center rounded-panel border border-[rgba(95,168,220,0.35)] bg-[rgba(95,168,220,0.1)] px-3 text-body font-semibold hover:bg-[rgba(95,168,220,0.2)] disabled:opacity-40"
              title="I reviewed every marked value and confirm none is a credential. This applies only to this message."
            >
              This is not a secret
            </button>
          ) : null}
          <button
            type="button"
            data-plaintext-secret-deny="true"
            disabled={busy}
            autoFocus
            onClick={denyWithoutStealingScroll}
            className="flex h-9 items-center gap-2 rounded-panel border border-[rgba(95,168,220,0.4)] bg-[rgba(95,168,220,0.12)] px-3 text-body font-semibold hover:bg-[rgba(95,168,220,0.2)] disabled:opacity-40"
          >
            <Lock size={14} />
            Keep hidden (recommended)
          </button>
          <button
            type="button"
            data-plaintext-secret-confirm-button="true"
            disabled={busy}
            onClick={confirmWithoutStealingScroll}
            className="flex h-9 items-center gap-2 rounded-panel border border-[rgba(217,85,85,0.5)] bg-[rgba(217,85,85,0.16)] px-3 text-body font-semibold hover:bg-[rgba(217,85,85,0.24)] disabled:opacity-40"
          >
            {isSecond ? `Send to ${requirements.provider ?? "provider"}` : "Share original text"}
          </button>
        </div>
      </div>
    </div>
  );
}
