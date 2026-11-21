import { browserPaneNavigate, browserPaneNewTab, browserPaneState } from "../ipc/browserPane";
import { openPanelDocked } from "../panels/panelController";

/** Opens an answer's web link in the session-owned Code Dweller Browser,
 * matching the existing source-citation navigation instead of launching the
 * system default browser. */
export async function openUrlInSessionBrowser(url: string, sessionId: string): Promise<void> {
  await openPanelDocked("browser", sessionId);
  const browser = await browserPaneState(sessionId);
  const active = browser.tabs.find((tab) => tab.active) ?? browser.tabs[0];
  if (active) await browserPaneNavigate(sessionId, active.id, url);
  else await browserPaneNewTab(sessionId, url);
}
