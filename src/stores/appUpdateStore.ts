import { getVersion } from "@tauri-apps/api/app";
import { invoke, isTauri } from "@tauri-apps/api/core";
import { relaunch } from "@tauri-apps/plugin-process";
import { check, type Update } from "@tauri-apps/plugin-updater";
import { create } from "zustand";

export type UpdatePhase = "idle" | "checking" | "current" | "available" | "downloading" | "installing" | "error";

type AppUpdateState = {
  updateMode: "source" | "packaged" | null;
  phase: UpdatePhase;
  currentVersion: string | null;
  availableVersion: string | null;
  notes: string | null;
  error: string | null;
  downloaded: number;
  total: number | null;
  dismissedVersion: string | null;
  /** Time of the last actual update check attempt (manual or automatic). */
  lastCheckAt: number | null;
  checkForUpdates: (silent?: boolean) => Promise<void>;
  installUpdate: () => Promise<void>;
  dismiss: () => void;
};

let pendingUpdate: Update | null = null;

export const useAppUpdateStore = create<AppUpdateState>((set, get) => ({
  phase: "idle",
  updateMode: null,
  currentVersion: null,
  availableVersion: null,
  notes: null,
  error: null,
  downloaded: 0,
  total: null,
  dismissedVersion: null,
  lastCheckAt: null,
  async checkForUpdates(silent = false) {
    if (!isTauri()) return;
    const previousPhase = get().phase;
    if (["checking", "downloading", "installing"].includes(previousPhase)) return;
    // A periodic refresh is allowed after a successful first check, too.
    // Counting attempts avoids hammering the feed on repeated wake/focus
    // events when the network is offline.
    set({ phase: "checking", error: null, lastCheckAt: Date.now() });
    try {
      const currentVersion = await getVersion();
      const updateMode = await invoke<unknown>("app_update_mode");
      if (updateMode !== "source" && updateMode !== "packaged") {
        throw new Error("Application update mode could not be determined");
      }
      set({ currentVersion, updateMode });
      // Tauri compares the embedded application version with the official feed.
      // Source builds check the same feed but never retain an installer handle.
      const found = await check({ timeout: 15_000 });
      const previous = pendingUpdate;
      pendingUpdate = updateMode === "packaged" ? found : null;
      for (const unused of new Set([previous, found])) {
        if (unused && unused !== pendingUpdate) {
          try { await unused.close(); } catch { /* Resource may already have been released. */ }
        }
      }
      set({
        phase: found ? "available" : "current",
        currentVersion,
        availableVersion: found?.version ?? null,
        notes: found?.body ?? null,
      });
    } catch (error) {
      set({
        // If an update was already offered, a background network failure
        // must not erase the offer (including source-only release notices).
        phase: silent
          ? previousPhase === "available" && get().availableVersion && (pendingUpdate || get().updateMode === "source") ? "available"
            : "idle"
          : "error",
        error: silent ? null : String(error),
      });
    }
  },
  async installUpdate() {
    if (get().updateMode !== "packaged" || get().phase !== "available" || !pendingUpdate) return;
    const update = pendingUpdate;
    set({ phase: "downloading", error: null, downloaded: 0, total: null });
    try {
      await update.downloadAndInstall((progress) => {
        if (progress.event === "Started") {
          set({ total: progress.data.contentLength ?? null, downloaded: 0 });
        } else if (progress.event === "Progress") {
          set((state) => ({ downloaded: state.downloaded + progress.data.chunkLength }));
        } else if (progress.event === "Finished") {
          set({ phase: "installing" });
        }
      });
      // The Windows updater exits and relaunches Code Dweller itself.
      // macOS/Linux require an explicit relaunch after the installation.
      if (!navigator.userAgent.includes("Windows")) await relaunch();
    } catch (error) {
      set({ phase: "error", error: String(error) });
    }
  },
  dismiss() {
    set((state) => ({ dismissedVersion: state.availableVersion }));
  },
}));
