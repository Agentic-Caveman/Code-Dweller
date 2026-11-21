import type { UnlistenFn } from "@tauri-apps/api/event";

/**
 * Register a Tauri listener into an in-progress ownership group. A later
 * registration can fail while earlier event callbacks already exist; keeping
 * the group explicit makes rollback reliable in both chat stream paths.
 */
export async function acquireEventListener(
  owned: UnlistenFn[],
  subscribe: () => Promise<UnlistenFn>,
): Promise<UnlistenFn> {
  const unlisten = await subscribe();
  owned.push(unlisten);
  return unlisten;
}

export function releaseEventListeners(owned: UnlistenFn[]): void {
  for (const unlisten of owned.splice(0)) {
    try {
      unlisten();
    } catch {
      // Do not mask the original registration error or prevent the remaining
      // listeners from being released when one cleanup callback throws.
    }
  }
}
