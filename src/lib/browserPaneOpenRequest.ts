import { listen } from "@tauri-apps/api/event";
import { openPanelDocked } from "../panels/panelController";
import { sessionUiSnapshotForSession, useSessionUiStore } from "../stores/sessionUiStore";

/**
 * The backend asking for the Browser panel.
 *
 * An agent browser tool needs the pane to exist before it can drive it. Failing
 * with "open the browser first" would make the agent relay an instruction the
 * user should never have to receive — the panel is part of the app, so the app
 * opens it. The tool waits a few seconds for the pane to come up and proceeds.
 */
export const BROWSER_PANE_OPEN_REQUESTED = "browser-pane-open-requested";

let subscribed = false;

export function ensureBrowserPaneOpenRequests(): void {
  if (subscribed) return;
  subscribed = true;
  void listen<{ sessionId?: string | null }>(BROWSER_PANE_OPEN_REQUESTED, (event) => {
    const sessionId = event.payload?.sessionId?.trim();
    if (!sessionId) return;
    // Already docked or detached: the pane exists, and the tool's own wait will
    // see it. Re-opening would tear down the tabs it is about to use.
    if (sessionUiSnapshotForSession(useSessionUiStore.getState(), sessionId).panels.browser.mode !== "closed") return;
    void openPanelDocked("browser", sessionId).catch(() => undefined);
  });
}
