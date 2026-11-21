import { useEffect } from "react";
import { isTauri } from "@tauri-apps/api/core";
import { useAppUpdateStore } from "../stores/appUpdateStore";

export const APP_UPDATE_CHECK_INTERVAL_MS = 2 * 60 * 60 * 1000;
// Browser/OS sleep can suspend timers. Poll the clock cheaply while running
// and also check on return to the app, so missed intervals are caught up.
const APP_UPDATE_CHECK_POLL_MS = 60 * 1000;

function checkForUpdatesWhenDue() {
  const { lastCheckAt, checkForUpdates } = useAppUpdateStore.getState();
  const elapsed = lastCheckAt === null ? APP_UPDATE_CHECK_INTERVAL_MS : Date.now() - lastCheckAt;
  if (elapsed >= APP_UPDATE_CHECK_INTERVAL_MS || elapsed < 0) {
    void checkForUpdates(true);
  }
}

export function AppUpdateRuntime() {
  const phase = useAppUpdateStore((state) => state.phase);
  const version = useAppUpdateStore((state) => state.availableVersion);
  const dismissed = useAppUpdateStore((state) => state.dismissedVersion);
  const installUpdate = useAppUpdateStore((state) => state.installUpdate);
  const dismiss = useAppUpdateStore((state) => state.dismiss);

  useEffect(() => {
    if (!isTauri()) return;
    checkForUpdatesWhenDue();
    const interval = window.setInterval(checkForUpdatesWhenDue, APP_UPDATE_CHECK_POLL_MS);
    const onFocus = () => checkForUpdatesWhenDue();
    const onVisible = () => {
      if (!document.hidden) checkForUpdatesWhenDue();
    };
    window.addEventListener("focus", onFocus);
    document.addEventListener("visibilitychange", onVisible);
    return () => {
      window.clearInterval(interval);
      window.removeEventListener("focus", onFocus);
      document.removeEventListener("visibilitychange", onVisible);
    };
  }, []);

  if (!version || dismissed === version || !["available", "checking", "downloading", "installing"].includes(phase)) return null;
  const busy = phase !== "available";
  return (
    <aside
      data-app-update-notice
      role="status"
      className="fixed bottom-5 right-5 z-[65] w-[min(360px,calc(100vw-40px))] rounded-panel border border-[var(--glass-border-hi)] bg-[var(--bg-base)] p-4 shadow-lg"
    >
      <div className="text-body font-semibold text-[var(--text-primary)]">Code Dweller {version} is available</div>
      <p className="mt-1 text-ui text-[var(--text-secondary)]">Install when you're ready to close and restart Code Dweller.</p>
      <div className="mt-3 flex gap-2">
        <button
          type="button"
          data-app-update-install
          disabled={busy}
          onClick={() => void installUpdate()}
          className="rounded-panel border border-[var(--glass-border-hi)] px-3 py-1.5 text-ui font-semibold text-[var(--text-primary)] disabled:opacity-50"
        >
          {phase === "checking" ? "Checking…" : busy ? "Installing…" : "Install and restart"}
        </button>
        <button
          type="button"
          onClick={dismiss}
          disabled={busy}
          className="rounded-panel px-3 py-1.5 text-ui text-[var(--text-secondary)] disabled:opacity-50"
        >Later</button>
      </div>
    </aside>
  );
}

export function AppUpdateSettingsCard() {
  const { phase, currentVersion, availableVersion, error, downloaded, total, checkForUpdates, installUpdate } = useAppUpdateStore();
  const checking = phase === "checking";
  const busy = checking || phase === "downloading" || phase === "installing";
  const progress = total && total > 0 ? Math.min(100, Math.floor((downloaded / total) * 100)) : null;
  return (
    <section data-app-update-settings className="mt-4 rounded-panel border border-[var(--glass-border)] p-4">
      <h3 className="m-0 text-body font-semibold text-[var(--text-primary)]">Application updates</h3>
      <p className="mt-1 text-ui text-[var(--text-secondary)]">Signed updates are checked on startup, every two hours, and after waking when overdue. Installation requires your approval.</p>
      <div className="mt-3 flex flex-wrap items-center gap-2">
        <span className="text-ui text-[var(--text-secondary)]">Installed: {currentVersion ?? "Unknown"}</span>
        <button
          type="button"
          data-app-update-check
          disabled={busy}
          onClick={() => void checkForUpdates()}
          className="rounded-panel border border-[var(--glass-border-hi)] px-3 py-1.5 text-ui font-semibold text-[var(--text-primary)] disabled:opacity-50"
        >{checking ? "Checking…" : "Check for updates"}</button>
      </div>
      {phase === "current" && <p className="mt-2 text-ui text-[var(--text-secondary)]">You're up to date.</p>}
      {availableVersion && ["available", "checking", "downloading", "installing"].includes(phase) && (
        <div className="mt-2 flex flex-wrap items-center gap-2">
          <span className="text-ui text-[var(--text-secondary)]">Version {availableVersion} available{progress !== null ? ` · ${progress}% downloaded` : ""}</span>
          <button
            type="button"
            data-app-update-settings-install
            disabled={busy}
            onClick={() => void installUpdate()}
            className="rounded-panel border border-[var(--glass-border-hi)] px-3 py-1.5 text-ui font-semibold text-[var(--text-primary)] disabled:opacity-50"
          >{phase === "checking" ? "Checking…" : busy ? "Installing…" : "Install and restart"}</button>
        </div>
      )}
      {phase === "error" && <p role="alert" className="mt-2 text-ui text-[var(--status-red)]">Update failed: {error}</p>}
    </section>
  );
}
