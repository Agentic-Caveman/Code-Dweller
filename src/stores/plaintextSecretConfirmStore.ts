import { create } from "zustand";
import type { GrantRequirements } from "../ipc/secrets";

// F3 Tier-3 plaintext-grant confirmation, as a promise the send flow awaits.
//
// Explicitly reviewed false positives have their own answer and exact-text
// backend authorization. Every dismissal, superseded request or missing host
// is still a denial; only deliberate Share or Not a secret clicks grant anything.

export interface PlaintextSecretConfirmRequest {
  step: 1 | 2;
  secretCount: number;
  requirements: GrantRequirements;
  origin?: "chat" | "agent" | "workflow";
  originName?: string | null;
  locations?: Array<{ kind: string; line: number; column: number; redactedContext?: string; startUtf16?: number; endUtf16?: number }>;
  /** Only called after the user explicitly chooses local inspection. This is
   * never serialized, persisted, logged, or sent to a model by this dialog. */
  revealLocalMatch?: (index: number) => string | null;
}

interface PendingConfirmation extends PlaintextSecretConfirmRequest {
  id: number;
  resolve: (choice: PlaintextSecretChoice) => void;
}

export type PlaintextSecretChoice = "share" | "hidden" | "not-secret";

interface PlaintextSecretConfirmState {
  pending: PendingConfirmation | null;
  hosts: number;
}

export const usePlaintextSecretConfirmStore = create<PlaintextSecretConfirmState>(() => ({
  pending: null,
  hosts: 0,
}));

let nextId = 1;

/** Ask the user one confirmation step. Resolves `true` only on an explicit
 *  confirm; every other outcome resolves `false`. Never rejects. */
export function requestPlaintextSecretConfirmation(
  request: PlaintextSecretConfirmRequest,
): Promise<PlaintextSecretChoice> {
  const { pending, hosts } = usePlaintextSecretConfirmStore.getState();
  // Nothing on screen can show the warning, so nothing can be confirmed.
  if (hosts === 0) {
    return Promise.resolve("hidden");
  }
  // Only one question at a time; an unanswered older one is a denial.
  pending?.resolve("hidden");
  return new Promise<PlaintextSecretChoice>((resolve) => {
    usePlaintextSecretConfirmStore.setState({
      pending: { ...request, id: nextId++, resolve },
    });
  });
}

/** Answer the pending step. A stale id (already answered or superseded) is
 *  ignored, so a late click can never approve a different request. */
export function settlePlaintextSecretConfirmation(id: number, confirmed: boolean): void {
  const { pending } = usePlaintextSecretConfirmStore.getState();
  if (!pending || pending.id !== id) {
    return;
  }
  usePlaintextSecretConfirmStore.setState({ pending: null });
  pending.resolve(confirmed === true ? "share" : "hidden");
}

/** Only the explicit Not a secret button selects this path. A modal dismissal,
 * stale click, missing host or superseding request still denies by default. */
export function settlePlaintextSecretNonsecret(id: number): void {
  const { pending } = usePlaintextSecretConfirmStore.getState();
  if (!pending || pending.id !== id || pending.step !== 1
    || pending.secretCount < 1 || pending.secretCount > 5
    || pending.locations?.length !== pending.secretCount) return;
  usePlaintextSecretConfirmStore.setState({ pending: null });
  pending.resolve("not-secret");
}

/** Called by the modal host on mount; the returned function on unmount. The
 *  last host leaving denies whatever it was showing. */
export function registerPlaintextSecretConfirmHost(): () => void {
  usePlaintextSecretConfirmStore.setState((state) => ({ hosts: state.hosts + 1 }));
  let registered = true;
  return () => {
    if (!registered) return;
    registered = false;
    const { hosts, pending } = usePlaintextSecretConfirmStore.getState();
    const remaining = Math.max(0, hosts - 1);
    if (remaining === 0 && pending) {
      usePlaintextSecretConfirmStore.setState({ hosts: 0, pending: null });
      pending.resolve("hidden");
      return;
    }
    usePlaintextSecretConfirmStore.setState({ hosts: remaining });
  };
}
