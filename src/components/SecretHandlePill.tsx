import { Fragment, type ReactNode } from "react";
import { Lock } from "lucide-react";
import { splitSecretHandles } from "../ipc/secrets";

// Renders a vaulted-secret handle as a compact pill. The raw value is never
// available to the renderer — only the opaque handle token — so this can never
// display a real secret. An optional preview (e.g. "AKI…23") may be supplied
// from the vault metadata when known.
export function SecretHandlePill({ handle, preview }: { handle: string; preview?: string }) {
  return (
    <span
      data-secret-handle={handle}
      title={`Vaulted secret (${handle})`}
      className="mono inline-flex items-center gap-1 rounded-[6px] border border-[rgba(120,170,255,0.4)] bg-[rgba(120,170,255,0.12)] px-1.5 py-0.5 align-middle text-[11px] font-semibold text-[var(--text-primary)]"
    >
      <Lock size={11} className="shrink-0 opacity-80" />
      {preview ? preview : "Vaulted Secret"}
    </span>
  );
}

// Render arbitrary message text, replacing every `{{secret:ref-...}}` handle
// token with a pill. Non-handle text passes through unchanged.
export function renderTextWithSecretPills(text: string): ReactNode {
  const segments = splitSecretHandles(text);
  if (segments.length === 1 && segments[0].type === "text") {
    return text;
  }
  return (
    <>
      {segments.map((segment, index) =>
        segment.type === "handle" ? (
          <SecretHandlePill key={`s-${index}`} handle={segment.value} />
        ) : (
          <Fragment key={`t-${index}`}>{segment.value}</Fragment>
        ),
      )}
    </>
  );
}
