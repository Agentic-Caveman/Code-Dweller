import { useCallback, useEffect, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import {
  dependencyState,
  DEPS_INSTALL_PROGRESS_EVENT,
  type DepInstallProgress,
  type DependencyState,
} from "../ipc/deps";

/**
 * Tracks opt-in install state for a single dependency component
 * (messaging-bridge, llama-runtime, chrome-headless, …). Mirrors the
 * install-progress subscription in `useTts`: fetch state on mount, stream
 * progress over `deps-install:progress`, and refetch state when an install
 * reaches a terminal phase so a card flips not-installed → installed without a
 * manual reload.
 */
export function useDependencyInstall(componentId: string) {
  const [state, setState] = useState<DependencyState | null>(null);
  const [progress, setProgress] = useState<DepInstallProgress | null>(null);

  const refresh = useCallback(async () => {
    try {
      const next = await dependencyState(componentId);
      setState(next);
      return next;
    } catch {
      return null;
    }
  }, [componentId]);

  useEffect(() => {
    void refresh();
  }, [refresh]);

  useEffect(() => {
    let disposed = false;
    let unlisten: (() => void) | null = null;
    void listen<DepInstallProgress>(DEPS_INSTALL_PROGRESS_EVENT, (event) => {
      const payload = event.payload;
      if (payload.component !== componentId) return;
      setProgress(payload);
      if (payload.phase === "ready" || payload.phase === "failed") {
        void refresh();
      }
    })
      .then((dispose) => {
        if (disposed) dispose();
        else unlisten = dispose;
      })
      .catch(() => {
        // Dev-server fallback has no event bridge.
      });
    return () => {
      disposed = true;
      unlisten?.();
    };
  }, [componentId, refresh]);

  const installing = Boolean(progress && progress.phase !== "ready" && progress.phase !== "failed");
  const installed = Boolean(state?.installed);

  /** Optimistically show a starting frame before the backend emits its first. */
  const beginInstall = useCallback(() => {
    setProgress({
      component: componentId,
      phase: "resolving",
      downloadedBytes: 0,
      totalBytes: null,
      file: null,
      message: "Starting install…",
    });
  }, [componentId]);

  return { installed, installing, progress, state, refresh, beginInstall };
}

/** Human-readable one-liner for a dependency install progress frame. */
export function formatDepProgress(progress: DepInstallProgress): string {
  if (progress.phase === "downloading") {
    const mb = (progress.downloadedBytes / (1024 * 1024)).toFixed(0);
    const total = progress.totalBytes ? ` / ${(progress.totalBytes / (1024 * 1024)).toFixed(0)} MB` : " MB";
    const file = progress.file ? `${progress.file}: ` : "";
    return `${file}Downloading ${mb}${total}`;
  }
  if (progress.message) return progress.message;
  return progress.phase;
}
