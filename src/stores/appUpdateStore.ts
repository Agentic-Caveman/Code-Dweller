import { getVersion } from "@tauri-apps/api/app";
import { isTauri } from "@tauri-apps/api/core";
import { relaunch } from "@tauri-apps/plugin-process";
import { check, type Update } from "@tauri-apps/plugin-updater";
import { create } from "zustand";

export type UpdatePhase = "idle" | "checking" | "current" | "available" | "downloading" | "installing" | "error";

type AppUpdateState = {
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
      const found = await check({ timeout: 15_000 });
      const previous = pendingUpdate;
      pendingUpdate = found;
      if (previous && previous !== found) {
        try { await previous.close(); } catch { /* Resource may already have been released. */ }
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
        // must not erase the offer (or its retained signed update handle).
        phase: silent
          ? previousPhase === "available" && pendingUpdate ? "available"
            : "idle"
          : "error",
        error: silent ? null : String(error),
      });
    }
  },
  async installUpdate() {
    if (get().phase !== "available" || !pendingUpdate) return;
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
