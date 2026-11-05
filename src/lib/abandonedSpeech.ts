import type { SpokenSentinelRouter } from "./spokenSentinel";

/**
 * Discard spoken state that belongs to an ABANDONED model pass.
 *
 * Used by the chat lane for two mid-stream recovery surfaces:
 *  1. the `streamReset` pseudo-token (a retry was scheduled), and
 *  2. the typed exhausted-failure path, which does NOT emit streamReset but
 *     abandons the failed pass's partial content all the same.
 *
 * Both surfaces call this single helper so their semantics cannot drift.
 *
 * IMPORTANT scope boundary: this discards. It is intentionally NOT used for
 * user-STOPPED partials — that path keeps the user's partial output and
 * finishes the router normally (`finish()`), so `chatTtsStreamAbort`/`reset`
 * are never called for it.
 *
 * @param router the sentinel router holding the abandoned pass's speech state
 * @param abort  the audio-stream abort to run only when a spoken block had
 *               actually been opened (so a plain-text pass never touches the
 *               audio pipeline)
 */
export function discardAbandonedSpokenState(
  router: SpokenSentinelRouter | null,
  abort: () => void,
): void {
  if (router?.sawSpokenBlock()) abort();
  router?.reset();
}
