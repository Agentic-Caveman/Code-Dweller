import { readFileSync } from "node:fs";
import { describe, expect, test } from "vitest";
import { PANEL_CONFIG, PANEL_IDS } from "./types";

const controller = readFileSync(new URL("./panelController.ts", import.meta.url), "utf8");
const app = readFileSync(new URL("../App.tsx", import.meta.url), "utf8");
const browserBackend = readFileSync(new URL("../../src-tauri/src/browser_pane.rs", import.meta.url), "utf8");
const browserFrontend = readFileSync(new URL("../components/BrowserPanePanel.tsx", import.meta.url), "utf8");
const capability = JSON.parse(
  readFileSync(new URL("../../src-tauri/capabilities/default.json", import.meta.url), "utf8"),
) as { webviews?: string[]; permissions?: (string | { identifier: string })[] };

const detachedPanelCapabilityPatterns = [
  "panel-files-*",
  "panel-live-diff-*",
  "panel-browser-*",
  "panel-artifacts-*",
  "panel-agent-runs-*",
  "panel-console-*",
  "panel-project-root-*",
];

function capabilityPatternMatchesLabel(pattern: string, label: string): boolean {
  return pattern.endsWith("*") ? label.startsWith(pattern.slice(0, -1)) : label === pattern;
}

describe("detached panel docking routes to the current workstation", () => {
  test("the Project Root window renders the real tree with detached Dock chrome", () => {
    const start = app.indexOf("function DetachedPanelShell(");
    const end = app.indexOf("function PanelChrome(", start);
    const shell = app.slice(start, end);
    expect(shell).toContain('panelId === "projectRoot"');
    expect(shell).toContain('<PanelChrome panelId="projectRoot" mode="detached"');
    expect(shell).toContain("<CodeFilesDrawer />");
  });

  test("Files transfers the exact selected file in both directions", () => {
    const build = controller.slice(controller.indexOf("function buildPanelUrl("), controller.indexOf("async function waitForWindowCreated"));
    expect(build).toContain('url.searchParams.set("filePath", filePath)');
    const dock = controller.slice(controller.indexOf("export async function requestDockFromDetached("), controller.indexOf("function workspaceDisclosureKey("));
    expect(dock).toContain("filePath: panelId === \"files\"");
    const shell = app.slice(app.indexOf("function DetachedPanelShell("), app.indexOf("function PanelChrome("));
    expect(shell).toContain('new URLSearchParams(window.location.search).get("filePath")');
    expect(shell).toContain("selectFile(detachedFile)");
    const handler = app.slice(app.indexOf("listenForPanelDockRequests("), app.indexOf("function getDetachedPanelRoute("));
    expect(handler).toContain("selectFile(filePath)");
    expect(handler.indexOf("selectFile(filePath)")).toBeLessThan(handler.indexOf("dockDetachedPanelIntoCurrentWorkstation(panelId, parentSessionId)"));
  });

  test("native title-bar close is persisted and restore cannot resurrect it on session focus", () => {
    const listeners = controller.slice(controller.indexOf("async function registerBoundsListeners("), controller.indexOf("function panelStateForSession("));
    expect(listeners).toContain('win.once("tauri://destroyed"');
    expect(listeners).toContain('setPanelModeForSession(owner, panelId, "closed")');
    expect(listeners).toContain("persistPanelSessionState(owner)");
    const restore = controller.slice(controller.indexOf("export async function restoreDetachedPanels("), controller.indexOf("export async function closeSessionWindows("));
    expect(restore).toContain("restorationAttemptedSessions.has(ownerSessionId)");
    expect(restore).toContain("restorationAttemptedSessions.add(ownerSessionId)");
    expect(restore).not.toContain("await openPanelDocked(panelId, ownerSessionId)");
    expect(restore).toContain('panelStateForSession(ownerSessionId, panelId)?.mode !== "detached"');
    const closing = controller.slice(controller.indexOf("export async function closeSessionWindows("));
    expect(closing).toContain("await closePanel(panelId, ownerSessionId)");
  });

  test("Browser rehosts its existing tabs and selection instead of resetting to a blank tab", () => {
    const rehost = browserBackend.slice(browserBackend.indexOf("fn ensure_host("), browserBackend.indexOf("fn create_environment("));
    expect(rehost).toContain("snapshot(pane_id)");
    expect(rehost).toContain("teardown_pane(pane_id)");
    expect(rehost.indexOf("snapshot(pane_id)")).toBeLessThan(rehost.indexOf("teardown_pane(pane_id)"));
    expect(rehost).toContain("create_tab(app, pane_id, url)");
    expect(rehost).toContain("select_tab(pane_id, selected)");
    expect(browserFrontend).toContain("browserPaneSetVisible(paneId, false, label)");
    expect(browserBackend).toContain("pane_window_label(&pane_id).as_deref() != Ok(expected)");
  });

  test("Browser has one workspace detach control, no duplicate browser-toolbar popout or close", () => {
    expect(browserFrontend).not.toContain("onPopOut");
    expect(browserFrontend).not.toContain("onClose");
    expect(browserFrontend).toContain("onDock");
    const browserSurface = app.slice(app.indexOf('{surface.kind === "browser" && ('), app.indexOf('{surface.kind === "console" && ('));
    expect(browserSurface).toContain("<BrowserPanePanel");
    expect(browserSurface).not.toContain("onPopOut");
    expect(browserSurface).not.toContain("onClose");
    const workstationHeader = app.slice(app.indexOf("{/* Every tile that came from a panel"), app.indexOf("{geometry.splits.map("));
    expect(workstationHeader).toContain("detachPanel(panelId, activeSurface.ownerSessionId)");
    const detachedShell = app.slice(app.indexOf("function DetachedPanelShell("), app.indexOf("function PanelChrome("));
    expect(detachedShell).toContain('requestDockFromDetached("browser", sessionId)');
  });

  test("session-scoped detached window labels are authorized by the Tauri capability", () => {
    expect(capability.webviews).toEqual(expect.arrayContaining(detachedPanelCapabilityPatterns));
    for (const panelId of PANEL_IDS) {
      const baseLabel = PANEL_CONFIG[panelId].label;
      const runtimeLabel = `${baseLabel}-sess-1790928082217571100`;
      expect(capability.webviews?.some((pattern) => capabilityPatternMatchesLabel(pattern, runtimeLabel))).toBe(true);
      expect(capability.webviews).not.toContain(baseLabel);
    }
  });

  test("Browser Dock and rollback can hide and show detached Tauri windows", () => {
    const permissions = new Set(capability.permissions?.map((permission) =>
      typeof permission === "string" ? permission : permission.identifier,
    ));
    expect(controller).toContain("await detached.hide()");
    expect(controller).toContain("await detached.show()");
    expect(permissions).toContain("core:window:allow-hide");
    expect(permissions).toContain("core:window:allow-show");
  });

  test("detached panel bounds are saved and restored in logical pixels, with legacy migration", () => {
    expect(controller).toContain("win.outerPosition(), win.outerSize(), win.scaleFactor()");
    expect(controller).toContain("position.toLogical(scaleFactor)");
    expect(controller).toContain("size.toLogical(scaleFactor)");
    expect(controller).toContain('const PANEL_BOUNDS_UNITS = "logical-v1"');
    expect(controller).toContain("physicalBoundsToLogical(stored, monitor.scaleFactor)");
    expect(controller).toContain("fitPanelBoundsToWorkArea(requested, workAreaLogical");
    expect(controller).toContain("preventOverflow: true");
  });

  test("the detached window stays open until the main window has docked it", () => {
    const start = controller.indexOf("export async function requestDockFromDetached");
    const end = controller.indexOf("export async function listenForPanelDockRequests", start);
    const body = controller.slice(start, end);
    expect(body).toContain("PANEL_DOCK_REQUESTED_EVENT");
    expect(body).toContain("parentSessionId");
    expect(body).not.toContain("getCurrentWebviewWindow().close");
  });

  test("the main window wakes the data owner, shows chat, and docks into the workstation", () => {
    const start = app.indexOf("function PanelOverlay(");
    const end = app.indexOf("function getDetachedPanelRoute", start);
    const body = app.slice(start, end);
    expect(body).toContain('setActiveViewRef.current("chat")');
    expect(body).toContain("openSessionStore(parentSessionId)");
    expect(body).toContain("dockDetachedPanelIntoCurrentWorkstation(panelId, parentSessionId)");
    expect(body).not.toContain("openPanelDocked(panelId, parentSessionId)");
  });

  test("Browser docking hides the old window and waits for native rehost before closing it", () => {
    const start = controller.indexOf("export async function dockDetachedPanelIntoCurrentWorkstation");
    const end = controller.indexOf("export async function closePanel", start);
    const body = controller.slice(start, end);
    const browserBlock = body.slice(body.indexOf('panelId === "browser" && detached'), body.indexOf("\n    return;", body.indexOf('panelId === "browser" && detached')));
    expect(browserBlock).toContain('waitForBrowserHost(parent, "main")');
    expect(browserBlock.indexOf("await detached.hide()")).toBeLessThan(browserBlock.indexOf("openSessionWorkspaceSurface(parent"));
    expect(browserBlock.indexOf("openSessionWorkspaceSurface(parent")).toBeLessThan(browserBlock.indexOf("await waiter.ready"));
    expect(browserBlock.indexOf("await waiter.ready")).toBeLessThan(browserBlock.indexOf("await detached.close()"));
    expect(browserBlock).toContain("await detached.show()");
  });

  test("Browser detaching keeps its original surface until the new host acknowledges ready", () => {
    const start = controller.indexOf("export async function detachPanel(");
    const end = controller.indexOf("export async function requestDockFromDetached(", start);
    const body = controller.slice(start, end);
    expect(body).toContain('hostedKind && panelId !== "browser"');
    expect(body).toContain('waitForBrowserHost(sessionId, label)');
    expect(body).toContain("visible: true");
    expect(body.indexOf("await browserWaiter.ready")).toBeLessThan(body.indexOf('closeSessionWorkspaceSurface(sessionId, "browser")'));
    expect(browserFrontend).toContain('await emit("browser-panel-host-ready", { paneId, windowLabel: label })');
    expect(browserFrontend).toContain('void emit("browser-panel-host-failed"');
    expect(controller).toContain('const BROWSER_HOST_FAILED_EVENT = "browser-panel-host-failed"');
    expect(controller).toContain('rejectReady(new Error(`Browser could not transfer:');
    expect(browserFrontend).toContain('setAddress(selected && selected.url !== "about:blank" ? selected.url : "")');
  });

  test("detached Browser renders before chat-history hydration with its session-scoped pane id", () => {
    const shell = app.slice(app.indexOf("function DetachedPanelShell("), app.indexOf("function PanelChrome("));
    expect(shell).toContain('{panelId === "browser" && sessionId && (');
    expect(shell).not.toContain('loadedSessionId === sessionId');
    expect(shell).toContain('<BrowserPanePanel ownerSessionIdOverride={sessionId}');
    expect(browserFrontend).toContain('const ownerSessionId = ownerSessionIdOverride ?? sessionFromStore');
  });

  test("stale detached HWND hosts are retired and prior surfaces cannot resize newly rehosted tabs", () => {
    expect(browserBackend).toContain('host.hwnd != hwnd');
    expect(browserBackend).toContain('registry.windows.remove(&window_label)');
    expect(browserBackend).toContain('if host.panes.is_empty()');
    expect(browserBackend).toContain('fn close_window_host(window_label: &str)');
    expect(browserBackend).toContain('fn forget_destroyed_window(window_label: &str)');
    expect(browserBackend).toContain('if pane_window_label(&pane_id).as_deref() != Ok(expected)');
    expect(browserFrontend).toContain('browserPaneSetBounds(paneId, bounds, windowLabel.current)');
    const nativeLifecycle = readFileSync(new URL("../../src-tauri/src/lib.rs", import.meta.url), "utf8");
    expect(nativeLifecycle).toContain('browser_pane::close_window_host(&label)');
    expect(nativeLifecycle).toContain('browser_pane::forget_destroyed_window(&label)');
  });

  test("only the explicitly selected native window can claim a browser during Detach/Dock", () => {
    expect(browserBackend).toContain('transfer_targets: HashMap<String, String>');
    expect(browserBackend).toContain('pub async fn browser_pane_set_transfer_target(');
    expect(browserBackend).toContain('if target != window_label');
    expect(controller).toContain('browserPaneSetTransferTarget(sessionId, label)');
    expect(controller).toContain('browserPaneSetTransferTarget(parent, "main")');
    expect(controller).toContain('browserPaneSetTransferTarget(parent, panelLabel("browser", parent))');
    expect(controller).toContain("BROWSER_RETRY_OPEN_EVENT");
    expect(browserFrontend).toContain('"browser-panel-retry-open"');
  });

  test("Dock reports completion or failure instead of silently emitting a fire-and-forget request", () => {
    expect(controller).toContain('const PANEL_DOCK_RESULT_EVENT = "panel-dock-result"');
    expect(controller).toContain("await result");
    expect(controller).toContain("requestId: event.payload.requestId");
    expect(browserFrontend).toContain("Dock failed: {dockError}");
    expect(browserFrontend).toContain("Docking…");
    const handler = app.slice(app.indexOf("listenForPanelDockRequests("), app.indexOf("function getDetachedPanelRoute("));
    expect(handler).toContain("return (async () => {");
    expect(handler).toContain("await dockDetachedPanelIntoCurrentWorkstation(panelId, parentSessionId)");
  });

  test("Browser awaits a measurable layout instead of permanently abandoning a new docked surface", () => {
    expect(browserFrontend).toContain("frame = requestAnimationFrame(start)");
    expect(browserFrontend).toContain("if (!bounds) {");
    expect(browserFrontend).toContain("cancelAnimationFrame(frame)");
  });
});
