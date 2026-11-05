import { useEffect } from "react";
import { useChatHistoryStoreForSurface } from "../stores/chatHistoryContext";
import { useCodeModeStoreForSurface } from "../stores/codeModeContext";
import type { CodeModeStoreHook } from "../stores/codeModeStore";
import { sameWorkspacePath, workspacePathIdentity } from "../lib/workspacePathIdentity";
import { codeModeAcquireWorkspaceWatch, codeModeReleaseWorkspaceWatch } from "../ipc/codeMode";

/**
 * Hydrates a surface's Code Mode workspace from its chat session's root.
 *
 * Shared rather than owned by one surface: Code and Live Diff can each be open
 * without the other, and whichever mounts first must be
 * able to bring the workspace up. Hydrations are serialized per session:
 * switching A -> B while A is still loading cannot let A finish late and
 * overwrite B, and two mounted consumers requesting the same root still
 * collapse to one load.
 */
const workspaceHydrationQueue = new Map<string, Promise<void>>();
const workspaceHydrationDesiredRoot = new Map<string, string | null>();
const workspaceLastHydratedRoot = new Map<string, string | null>();
const workspaceWatchConsumers = new Map<string, number>();
const workspaceWatchAcquireQueue = new Map<string, Promise<void>>();
const rendererWatchId =
  typeof globalThis.crypto?.randomUUID === "function"
    ? globalThis.crypto.randomUUID()
    : `renderer-${Date.now()}-${Math.random().toString(36).slice(2)}`;

function workspaceWatchConsumerId(sessionId: string): string {
  return `${rendererWatchId}:${sessionId}`;
}

function releaseWorkspaceWatchWhenIdle(sessionId: string) {
  if ((workspaceWatchConsumers.get(sessionId) ?? 0) > 0) return;
  const consumerId = workspaceWatchConsumerId(sessionId);
  const acquire = workspaceWatchAcquireQueue.get(consumerId);
  if (acquire) {
    void acquire.finally(() => releaseWorkspaceWatchWhenIdle(sessionId));
    return;
  }
  const pending = workspaceHydrationQueue.get(sessionId);
  if (pending) {
    void pending.finally(() => releaseWorkspaceWatchWhenIdle(sessionId));
    return;
  }
  workspaceHydrationDesiredRoot.delete(sessionId);
  workspaceLastHydratedRoot.delete(sessionId);
  void codeModeReleaseWorkspaceWatch(sessionId, consumerId).catch((error) => {
    console.warn("[workspace-code] failed to release workspace watch", error);
  });
}

/** The same hydration barrier for mounted workspace panels and citation
 * navigation. Opening Files first and then calling selectFile raced the Files
 * panel's mount hydration: setWorkspaceRoot cleared the selected file before
 * the user saw it. Complete (or join) the session's hydration first, then
 * select the file and open the surface. Never use a timer or a global store. */
export function ensureSessionWorkspaceCodeHydration(
  sessionId: string,
  sessionWorkspaceRoot: string | null,
  activeTakeoverRunId: string | null,
  codeMode: CodeModeStoreHook,
): Promise<void> {
  const resolvedRoot = sessionWorkspaceRoot;
  const resolvedRootIdentity = resolvedRoot ? workspacePathIdentity(resolvedRoot) : null;
  const hydrationKey = `${resolvedRootIdentity ?? "<none>"}|takeover:${activeTakeoverRunId ?? "none"}`;
  const current = codeMode.getState();
  const existingTask = workspaceHydrationQueue.get(sessionId);
  if (workspaceHydrationDesiredRoot.get(sessionId) === hydrationKey && existingTask) {
    return existingTask;
  }
  if (resolvedRoot) {
    if (workspaceLastHydratedRoot.get(sessionId) === hydrationKey
        && sameWorkspacePath(current.workspaceRoot, resolvedRoot)
        && current.tree) return Promise.resolve();
  } else if (!current.workspaceRoot && !current.tree) {
    return Promise.resolve();
  }

  workspaceHydrationDesiredRoot.set(sessionId, hydrationKey);
  let task!: Promise<void>;
  task = (existingTask ?? Promise.resolve())
    .catch(() => undefined)
    .then(async () => {
      if (workspaceHydrationDesiredRoot.get(sessionId) !== hydrationKey) return;
      // During takeover the selected project root stays R while the
      // authoritative effective root is W. A no-argument refresh preserves
      // the picker root and asks the backend for the current effective tree.
      await codeMode.getState().loadWorkspace(activeTakeoverRunId ? undefined : resolvedRoot);
      if (workspaceHydrationDesiredRoot.get(sessionId) === hydrationKey) {
        workspaceLastHydratedRoot.set(sessionId, hydrationKey);
      }
    })
    .finally(() => {
      if (workspaceHydrationQueue.get(sessionId) === task) {
        workspaceHydrationQueue.delete(sessionId);
      }
    });
  workspaceHydrationQueue.set(sessionId, task);
  return task;
}

export function useWorkspaceCodeHydration(enabled: boolean) {
  const chatStore = useChatHistoryStoreForSurface();
  const codeMode = useCodeModeStoreForSurface();
  const sessionId = chatStore((state) => state.sessionId);
  const sessionWorkspaceRoot = chatStore((state) => state.workspaceRoot);
  const activeTakeoverRunId = chatStore((state) => state.activeTakeoverRunId);
  const workspaceRoot = codeMode((state) => state.workspaceRoot);
  const workspaceTree = codeMode((state) => state.tree);
  const loadWorkspace = codeMode((state) => state.loadWorkspace);

  useEffect(() => {
    if (!enabled || !sessionId) return;
    workspaceWatchConsumers.set(sessionId, (workspaceWatchConsumers.get(sessionId) ?? 0) + 1);
    return () => {
      const remaining = Math.max(0, (workspaceWatchConsumers.get(sessionId) ?? 1) - 1);
      if (remaining === 0) {
        workspaceWatchConsumers.delete(sessionId);
        releaseWorkspaceWatchWhenIdle(sessionId);
      } else {
        workspaceWatchConsumers.set(sessionId, remaining);
      }
    };
  }, [enabled, sessionId]);

  useEffect(() => {
    if (!enabled || !sessionId || !sessionWorkspaceRoot) return;
    // Watch ownership is independent from hydration. A background/composer
    // snapshot may already have populated the tree before this surface mounts;
    // the visible surface still explicitly acquires realtime updates.
    let cancelled = false;
    const consumerId = workspaceWatchConsumerId(sessionId);
    const previousAcquire = workspaceWatchAcquireQueue.get(consumerId) ?? Promise.resolve();
    let task!: Promise<void>;
    task = previousAcquire.catch(() => undefined).then(async () => {
      let lastError: unknown = null;
      for (let attempt = 0; attempt < 3 && !cancelled; attempt += 1) {
        try {
          await codeModeAcquireWorkspaceWatch(sessionId, consumerId);
          return;
        } catch (error) {
          lastError = error;
          if (attempt < 2) {
            await new Promise((resolve) => window.setTimeout(resolve, 200 * (attempt + 1)));
          }
        }
      }
      if (!cancelled) {
        console.warn("[workspace-code] live workspace watch unavailable", lastError);
        codeMode.setState({
          lastError: "Live workspace updates are unavailable. Reopen the workspace surface to retry.",
        });
      }
    }).finally(() => {
      if (workspaceWatchAcquireQueue.get(consumerId) === task) {
        workspaceWatchAcquireQueue.delete(consumerId);
      }
    });
    workspaceWatchAcquireQueue.set(consumerId, task);
    return () => {
      cancelled = true;
    };
  }, [activeTakeoverRunId, codeMode, enabled, sessionId, sessionWorkspaceRoot, workspaceTree?.root]);

  useEffect(() => {
    if (!enabled) return;
    if (!sessionId) return;
    void ensureSessionWorkspaceCodeHydration(
      sessionId, sessionWorkspaceRoot ?? null, activeTakeoverRunId, codeMode,
    ).catch((error) => console.warn("[workspace-code] workspace hydration failed", error));
  }, [activeTakeoverRunId, codeMode, enabled, loadWorkspace, sessionId, sessionWorkspaceRoot, workspaceRoot, workspaceTree]);
}
