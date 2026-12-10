import { useCallback, useEffect, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import {
  checkDependencyUpdate,
  dependencyState,
  installDependency,
  uninstallDependency,
  DEPS_INSTALL_PROGRESS_EVENT,
  type DepInstallProgress,
  type DependencyState,
  type DependencyUpdate,
} from "../ipc/deps";
import { describeError } from "../lib/describeError";

/**
 * Tracks opt-in install state for a single dependency component
 * (messaging-bridge, llama-runtime, …). Mirrors the
 * install-progress subscription in `useTts`: fetch state on mount, stream
 * progress over `deps-install:progress`, and refetch state when an install
 * reaches a terminal phase so a card flips not-installed → installed without a
 * manual reload.
 */
export function useDependencyInstall(componentId: string) {
  const [state, setState] = useState<DependencyState | null>(null);
  const [stateLoading, setStateLoading] = useState(true);
  const [progress, setProgress] = useState<DepInstallProgress | null>(null);
  const [update, setUpdate] = useState<DependencyUpdate | null>(null);

  const refresh = useCallback(async () => {
    setStateLoading(true);
    try {
      const next = await dependencyState(componentId);
      setState(next);
      return next;
    } catch {
      return null;
    } finally {
      setStateLoading(false);
    }
  }, [componentId]);

  useEffect(() => {
    void refresh();
  }, [refresh]);

  /**
   * Ask the published manifest whether this install is still current.
   *
   * Not called on mount: it is a network round trip per component, and the card
   * renders fine without it. Callers trigger it when a user is actually looking
   * at dependencies. It DOES run after an install completes, so a card that just
   * updated stops advertising the update it just applied.
   */
  const checkUpdate = useCallback(async () => {
    try {
      const next = await checkDependencyUpdate(componentId);
      setUpdate(next);
      return next;
    } catch (error) {
      const unknown: DependencyUpdate = {
        id: componentId,
        status: "unknown",
        installedVersion: state?.version ?? null,
        availableVersion: null,
        installedLane: null,
        resolvedLane: null,
        detail: describeError(error),
      };
      setUpdate(unknown);
      return unknown;
    }
  }, [componentId, state?.version]);

  useEffect(() => {
    let disposed = false;
    let unlisten: (() => void) | null = null;
    void listen<DepInstallProgress>(DEPS_INSTALL_PROGRESS_EVENT, (event) => {
      const payload = event.payload;
      if (payload.component !== componentId) return;
      setProgress(payload);
      if (payload.phase === "ready" || payload.phase === "failed") {
        void refresh();
        // Re-check after a completed install so the card stops offering an
        // update it has just applied.
        if (payload.phase === "ready") void checkUpdate();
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
  }, [componentId, refresh, checkUpdate]);

  const installing = Boolean(progress && progress.phase !== "ready" && progress.phase !== "failed");
  const installed = state?.installed ?? null;
  /** True only when we positively know a newer artifact is published. */
  const updateAvailable =
    update?.status === "update-available" || update?.status === "lane-changed";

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

  /** The same lifecycle action for every registered managed component.
   * Installer-specific steps stay in Rust; no card chooses a package manager.
   * A rejected command has to terminate the optimistic spinner immediately. */
  const install = useCallback(async (runtimeVendorTermsAcceptedSha256?: string) => {
    beginInstall();
    try {
      if (runtimeVendorTermsAcceptedSha256 === undefined) await installDependency(componentId);
      else await installDependency(componentId, runtimeVendorTermsAcceptedSha256);
    } catch (error) {
      setProgress({
        component: componentId,
        phase: "failed",
        downloadedBytes: 0,
        totalBytes: null,
        file: null,
        message: describeError(error),
      });
      throw error;
    }
  }, [beginInstall, componentId]);

  const uninstall = useCallback(async () => {
    await uninstallDependency(componentId);
    setUpdate(null);
    await refresh();
  }, [componentId, refresh]);

  return {
    installed,
    stateLoading,
    installing,
    progress,
    state,
    update,
    updateAvailable,
    refresh,
    checkUpdate,
    beginInstall,
    install,
    uninstall,
  };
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
