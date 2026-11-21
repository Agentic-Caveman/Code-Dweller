import { invoke } from "../diagnostics/transitionInstrumentation";

// F3 secret-handling IPC surface. The backend owns all secret state; these
// typed wrappers never receive or transmit a raw secret value — only opaque
// handles, masked previews, detector kinds, and confirmation state.

export const SECRET_COMMANDS = {
  detectText: "secret_detect_text",
  sessionGetState: "secret_session_get_state",
  requestPlaintextGrant: "secret_request_plaintext_grant",
  confirmPlaintextGrant: "secret_confirm_plaintext_grant",
  confirmNonsecretReview: "secret_confirm_nonsecret_review",
  revaultHandle: "secret_revault_handle",
  discardHandle: "secret_discard_handle",
} as const;

export type SecretDestinationKind = "local" | "frontier" | "subscription";

export interface SecretScanSummary {
  hadSecrets: boolean;
  count: number;
  kinds: string[];
  /** Value-free locations in the outgoing message; the backend never sends
   * raw matching substrings to the renderer for this diagnostic. */
  locations?: Array<{ kind: string; line: number; column: number; redactedContext?: string; startUtf16?: number; endUtf16?: number }>;
}

export interface VaultedHandleView {
  handle: string;
  token: string;
  kind: string;
  preview: string;
  fingerprint: string;
}

export type UnresolvedReason =
  | "credentialMissing"
  | "credentialUnreadable"
  | "indexUnreadable"
  | "fingerprintMismatch";

export interface UnresolvedHandleView extends VaultedHandleView {
  createdAt: string;
  reason: UnresolvedReason;
}

export interface SessionSecurityView {
  sessionId: string;
  tainted: boolean;
  taintReason?: string | null;
  unresolvedHandles: UnresolvedHandleView[];
}

export interface GrantRequirements {
  requestId: string;
  requiresSecondConfirmation: boolean;
  provider?: string | null;
  firstWarning: string;
  secondWarning?: string | null;
}

export interface GrantStateView {
  authorized: boolean;
  requiresSecondConfirmation: boolean;
  provider?: string | null;
  tainted: boolean;
}

/** Detect-only scan — no durable side effects. Returns counts/kinds, never the
 * raw value. Safe to call on draft/preview text before commit. */
export async function secretDetectText(text: string): Promise<SecretScanSummary> {
  return invoke<SecretScanSummary>(SECRET_COMMANDS.detectText, { text });
}

export async function secretSessionGetState(
  sessionId: string,
): Promise<SessionSecurityView> {
  return invoke<SessionSecurityView>(SECRET_COMMANDS.sessionGetState, { sessionId });
}

/** Record a pending Tier-3 plaintext grant bound to this exact request and
 * destination. Returns the confirmation requirements (one step for local, two
 * for a remote provider). Does not yet authorize anything. */
export async function secretRequestPlaintextGrant(input: {
  sessionId: string;
  requestId: string;
  secretCount: number;
  destinationKind: SecretDestinationKind;
  provider?: string | null;
}): Promise<GrantRequirements> {
  return invoke<GrantRequirements>(SECRET_COMMANDS.requestPlaintextGrant, {
    sessionId: input.sessionId,
    requestId: input.requestId,
    secretCount: input.secretCount,
    destinationKind: input.destinationKind,
    provider: input.provider ?? null,
  });
}

/** Apply a confirmation step (1 = first, 2 = provider-named second). A denial
 * (confirmed=false) removes the grant so the content stays vaulted. */
export async function secretConfirmPlaintextGrant(input: {
  sessionId: string;
  requestId: string;
  step: 1 | 2;
  confirmed: boolean;
}): Promise<GrantStateView> {
  return invoke<GrantStateView>(SECRET_COMMANDS.confirmPlaintextGrant, {
    sessionId: input.sessionId,
    requestId: input.requestId,
    step: input.step,
    confirmed: input.confirmed,
  });
}

/** Explicit human false-positive review for the exact outgoing user text.
 * Does not mark session tainted and does not approve rehydrating existing
 * vaulted secrets. Backend re-scans, checks the pending request and binds an
 * exact text digest + destination before permitting that one message. */
export async function secretConfirmNonsecretReview(input: {
  sessionId: string;
  requestId: string;
  text: string;
}): Promise<void> {
  return invoke<void>(SECRET_COMMANDS.confirmNonsecretReview, input);
}

/** Re-provide a value for an unresolved handle (recovery). */
export async function secretRevaultHandle(
  handle: string,
  value: string,
): Promise<VaultedHandleView> {
  return invoke<VaultedHandleView>(SECRET_COMMANDS.revaultHandle, { handle, value });
}

/** Permanently discard an unresolved handle (recovery). */
export async function secretDiscardHandle(handle: string): Promise<void> {
  return invoke<void>(SECRET_COMMANDS.discardHandle, { handle });
}

const SECRET_HANDLE_RE = /\{\{secret:(ref-[0-9a-f-]+)\}\}/g;

export interface TextSegment {
  type: "text" | "handle";
  value: string;
}

/** Split text into plain segments and `{{secret:ref-...}}` handle segments so a
 * renderer can show a pill for each handle. The raw secret is never present —
 * only the opaque handle token. */
export function splitSecretHandles(text: string): TextSegment[] {
  const segments: TextSegment[] = [];
  let lastIndex = 0;
  SECRET_HANDLE_RE.lastIndex = 0;
  let match: RegExpExecArray | null;
  while ((match = SECRET_HANDLE_RE.exec(text)) !== null) {
    if (match.index > lastIndex) {
      segments.push({ type: "text", value: text.slice(lastIndex, match.index) });
    }
    segments.push({ type: "handle", value: match[1] });
    lastIndex = match.index + match[0].length;
  }
  if (lastIndex < text.length) {
    segments.push({ type: "text", value: text.slice(lastIndex) });
  }
  return segments;
}
