import { create } from "zustand";
import type { GrantRequirements } from "../ipc/secrets";

// F3 Tier-3 plaintext-grant confirmation, as a promise the send flow awaits.
//
// Every path out of here except an explicit click on the confirm button is a
// denial: dismissing the modal, a newer request superseding this one, the
// modal host unmounting, or no host being mounted at all. The send flow keeps
// the backend grant protocol exactly as it was; this only replaces the two
// window.confirm() prompts that used to answer it.

export interface PlaintextSecretConfirmRequest {
  step: 1 | 2;
  secretCount: number;
  requirements: GrantRequirements;
}

interface PendingConfirmation extends PlaintextSecretConfirmRequest {
  id: number;
  resolve: (confirmed: boolean) => void;
}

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
): Promise<boolean> {
  const { pending, hosts } = usePlaintextSecretConfirmStore.getState();
  // Nothing on screen can show the warning, so nothing can be confirmed.
  if (hosts === 0) {
    return Promise.resolve(false);
  }
  // Only one question at a time; an unanswered older one is a denial.
  pending?.resolve(false);
  return new Promise<boolean>((resolve) => {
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
  pending.resolve(confirmed === true);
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
      pending.resolve(false);
      return;
    }
    usePlaintextSecretConfirmStore.setState({ hosts: remaining });
  };
}
