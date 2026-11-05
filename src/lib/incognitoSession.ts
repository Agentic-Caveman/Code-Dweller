/**
 * Runtime identity for incognito chats.
 *
 * An incognito chat is a session. It has a model, it streams, it owns tool
 * calls, and it can be cancelled — the only thing it lacks is a durable record
 * on disk. Treating "nothing to save" as "nobody to own it" is what produced
 * ownerless runs: the backend registered them with `session_id: None`, the
 * active-runs list rendered them with a disabled Stop, and a kill-every-session
 * control had to exist so they could be stopped at all.
 *
 * So incognito gets a real runtime id and keeps a null *persistence* owner. The
 * two were the same value before and had to be split; anything that decides
 * whether to write to disk must keep using the persistence owner.
 *
 * Ids are allocated lowest-free, so the first is `incognito-1` and a second
 * concurrent one is `incognito-2` rather than colliding.
 */

const INCOGNITO_PREFIX = "incognito-";

const active = new Set<string>();

/** Claim the lowest free incognito runtime id. */
export function acquireIncognitoSessionId(): string {
  for (let index = 1; ; index += 1) {
    const candidate = `${INCOGNITO_PREFIX}${index}`;
    if (!active.has(candidate)) {
      active.add(candidate);
      return candidate;
    }
  }
}

/** Give an id back when its chat leaves incognito or is cleared. */
export function releaseIncognitoSessionId(sessionId: string | null | undefined): void {
  if (sessionId) active.delete(sessionId);
}

/** True for a runtime id minted here — i.e. a session that must never persist. */
export function isIncognitoSessionId(sessionId: string | null | undefined): boolean {
  return typeof sessionId === "string" && sessionId.startsWith(INCOGNITO_PREFIX);
}

/** Test seam: forget every claimed id. Never called by app code. */
export function __resetIncognitoSessionsForTests(): void {
  active.clear();
}
