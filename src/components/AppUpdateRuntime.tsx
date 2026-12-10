import { useEffect, useState } from "react";
import { checkDependencyUpdate, type DependencyUpdate } from "../ipc/deps";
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

export function AppUpdateRuntime({ onOpenRuntime }: { onOpenRuntime?: () => void } = {}) {
  const lastCheckAt = useAppUpdateStore((state) => state.lastCheckAt);
  const notes = useAppUpdateStore((state) => state.notes);
  const [runtimeUpdate, setRuntimeUpdate] = useState<DependencyUpdate | null>(null);
  const [dismissedRuntime, setDismissedRuntime] = useState<string | null>(null);

  // Reuse the runtime updater's hardware-aware comparison. This also checks
  // on the first launch after an app upgrade, without installing anything.
  useEffect(() => {
    if (!isTauri() || lastCheckAt === null) return;
    let disposed = false;
    void checkDependencyUpdate("llama-runtime").then((result) => {
      if (!disposed) setRuntimeUpdate(result);
    }).catch(() => {
      if (!disposed) setRuntimeUpdate(null);
    });
    return () => { disposed = true; };
  }, [lastCheckAt]);
  const runtimeKey = runtimeUpdate && [runtimeUpdate.status, runtimeUpdate.installedVersion, runtimeUpdate.availableVersion, runtimeUpdate.resolvedLane].join(":");
  const recommendRuntime = Boolean(runtimeUpdate && (runtimeUpdate.status === "update-available" || runtimeUpdate.status === "lane-changed") && runtimeKey !== dismissedRuntime);
  const runtimeRecommendation = recommendRuntime && (
    <div data-runtime-update-recommendation className="mt-3 border-t border-[var(--glass-border)] pt-3">
      <p className="m-0 text-ui font-semibold text-[var(--text-primary)]">llama.cpp runtime update recommended</p>
      <p className="mt-1 text-ui text-[var(--text-secondary)]">Update your local runtime separately through Model Control Center &gt; Integrations &gt; Local Runtime &amp; Engines.</p>
      <div className="mt-2 flex gap-2">
        <button type="button" data-runtime-update-open onClick={() => { onOpenRuntime?.(); setDismissedRuntime(runtimeKey); }} className="rounded-panel border border-[var(--glass-border-hi)] px-3 py-1.5 text-ui font-semibold text-[var(--text-primary)]">Open runtime updater</button>
        <button type="button" onClick={() => setDismissedRuntime(runtimeKey)} className="rounded-panel px-3 py-1.5 text-ui text-[var(--text-secondary)]">Later</button>
      </div>
    </div>
  );
  const updateMode = useAppUpdateStore((state) => state.updateMode);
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

  const showNotice = Boolean(version && dismissed !== version && ["available", "checking", "downloading", "installing"].includes(phase));
  if (!showNotice && !recommendRuntime) return null;
  const busy = phase !== "available";
  return (
    <>
    {showNotice && (
    <aside
      data-app-update-notice
      role="status"
      className="fixed bottom-5 right-5 z-[65] w-[min(360px,calc(100vw-40px))] rounded-panel border border-[var(--glass-border-hi)] bg-[var(--bg-base)] p-4 shadow-lg"
    >
      <div className="text-body font-semibold text-[var(--text-primary)]">Code Dweller {version} is available</div>
      <p className="mt-1 text-ui text-[var(--text-secondary)]" data-app-update-manual={updateMode === "source" ? true : undefined}>{updateMode === "source" ? "This is a source build. Update your source checkout to the newer release, preserving local changes, then rebuild." : "Install when you're ready to close and restart Code Dweller."}</p>
      {notes && <details className="mt-2 text-ui text-[var(--text-secondary)]"><summary className="cursor-pointer font-semibold">What's new</summary><div className="mt-2 max-h-48 overflow-auto whitespace-pre-wrap">{notes}</div></details>}
      <div className="mt-3 flex gap-2">
        {updateMode === "packaged" && <button
          type="button"
          data-app-update-install
          disabled={busy}
          onClick={() => void installUpdate()}
          className="rounded-panel border border-[var(--glass-border-hi)] px-3 py-1.5 text-ui font-semibold text-[var(--text-primary)] disabled:opacity-50"
        >
          {phase === "checking" ? "Checking…" : busy ? "Installing…" : "Install and restart"}
        </button>}
        <button
          type="button"
          onClick={dismiss}
          disabled={busy}
          className="rounded-panel px-3 py-1.5 text-ui text-[var(--text-secondary)] disabled:opacity-50"
        >Later</button>
      </div>
      {runtimeRecommendation}
    </aside>
    )}
    {!showNotice && recommendRuntime && (
      <aside role="status" className="fixed bottom-5 right-5 z-[65] w-[min(360px,calc(100vw-40px))] rounded-panel border border-[var(--glass-border-hi)] bg-[var(--bg-base)] p-4 shadow-lg">
        {runtimeRecommendation}
      </aside>
    )}
    </>
  );
}

export function AppUpdateSettingsCard() {
  const { updateMode, phase, currentVersion, availableVersion, notes, error, downloaded, total, checkForUpdates, installUpdate } = useAppUpdateStore();
  const checking = phase === "checking";
  const busy = checking || phase === "downloading" || phase === "installing";
  const progress = total && total > 0 ? Math.min(100, Math.floor((downloaded / total) * 100)) : null;
  return (
    <section data-app-update-settings className="mt-4 rounded-panel border border-[var(--glass-border)] p-4">
      <h3 className="m-0 text-body font-semibold text-[var(--text-primary)]">Application updates</h3>
      <p className="mt-1 text-ui text-[var(--text-secondary)]">{updateMode === "source" ? "Source build: new releases are checked on startup, every two hours, and after waking when overdue. Update your source checkout and rebuild manually." : "Signed updates are checked on startup, every two hours, and after waking when overdue. Installation requires your approval."}</p>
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
          {updateMode === "packaged" && <button
            type="button"
            data-app-update-settings-install
            disabled={busy}
            onClick={() => void installUpdate()}
            className="rounded-panel border border-[var(--glass-border-hi)] px-3 py-1.5 text-ui font-semibold text-[var(--text-primary)] disabled:opacity-50"
          >{phase === "checking" ? "Checking…" : busy ? "Installing…" : "Install and restart"}</button>}
          {updateMode === "source" && <span data-app-update-settings-manual className="text-ui text-[var(--text-secondary)]">Manual source update required.</span>}
        </div>
      )}
      {availableVersion && notes && <details className="mt-2 text-ui text-[var(--text-secondary)]"><summary className="cursor-pointer font-semibold">What's new</summary><div className="mt-2 whitespace-pre-wrap">{notes}</div></details>}
      {phase === "error" && <p role="alert" className="mt-2 text-ui text-[var(--status-red)]">Update failed: {error}</p>}
    </section>
  );
}
