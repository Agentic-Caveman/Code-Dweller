//! The Code Dweller browser: a real, tabbed browser living inside the app.
//!
//! Composition-hosted WebView2. The browser's render tree hangs off a
//! DirectComposition visual placed *beneath* Code Dweller's own webview, which
//! is transparent over the pane region. That ordering is the whole point:
//! ordinary DOM — dropdowns, modals, Cave Paintings — draws on top of the
//! browser the way it draws on top of anything else, with no suppression and no
//! special cases. It is also not a Tauri webview, so the host window stays a
//! single-webview `WebviewWindow` and nothing downstream breaks.
//!
//! Input is the host's responsibility in composition hosting. Pointer events
//! land on the transparent DOM hole, which forwards them here; keyboard follows
//! focus through the controller.
//!
//! Every COM object here is apartment-bound and lives on the UI thread. The
//! whole registry is thread-local and every command hops via
//! `run_on_main_thread`.

#![cfg(windows)]

use crate::commands::{CommandError, CommandResult};
use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::mpsc;
use tauri::{AppHandle, Emitter, Manager};
use webview2_com::Microsoft::Web::WebView2::Win32::{
    ICoreWebView2, ICoreWebView2CompositionController, ICoreWebView2Controller,
    ICoreWebView2Environment3, COREWEBVIEW2_MOUSE_EVENT_KIND,
};
use windows::core::{Interface, HSTRING, PCWSTR};
use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::Graphics::DirectComposition::{IDCompositionDevice, IDCompositionVisual};

pub mod agent;
pub mod ink;
pub mod local_content;
pub mod menu;
pub mod page_picker;
pub mod picker;
pub mod trust;

pub const NAVIGATED_EVENT: &str = "browser-pane-navigated";

/// The error a page gets for a new window Code Dweller could not adopt.
///
/// A leading token so it can be recognised without parsing prose: a popup that
/// is refused, or that fails to become a tab, must never end as a window nobody
/// can see or reach — and silence is not an acceptable fallback.
pub const NEW_TARGET_FAILED: &str = "browser_new_target_failed";

/// Matches `--radius-overlay` in the app's stylesheet. The pane's own corners
/// are drawn by CSS; this is what keeps the page inside them.
const PANEL_CORNER_RADIUS: f32 = 16.0;

// Mouse event kinds we forward. Values from COREWEBVIEW2_MOUSE_EVENT_KIND.
const MOUSE_MOVE: i32 = 0x0200;
const MOUSE_LEFT_DOWN: i32 = 0x0201;
const MOUSE_LEFT_UP: i32 = 0x0202;
const MOUSE_RIGHT_DOWN: i32 = 0x0204;
const MOUSE_RIGHT_UP: i32 = 0x0205;
const MOUSE_WHEEL: i32 = 0x020A;
const MOUSE_LEAVE: i32 = 0x02A3;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TabInfo {
    pub id: u32,
    pub url: String,
    pub title: String,
    pub active: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PaneState {
    pub open: bool,
    pub tabs: Vec<TabInfo>,
    pub active_id: Option<u32>,
    /// Whether the pane is currently not on screen. While hidden the webview
    /// stops compositing, so `CapturePreview` never completes — anything that
    /// needs frames must unhide first.
    #[serde(default)]
    pub hidden: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Bounds {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

struct Tab {
    id: u32,
    visual: IDCompositionVisual,
    controller: ICoreWebView2Controller,
    core: ICoreWebView2,
}

pub(crate) struct Pane {
    id: String,
    tabs: Vec<Tab>,
    active: Option<u32>,
    bounds: Bounds,
    next_id: u32,
    /// Bumped on every committed navigation. Element refs are only valid within
    /// the generation that produced them.
    generation: u64,
    /// A page can never volunteer a selection; the user arms the picker first.
    picker_active: bool,
    /// Same gate for the in-page ink surface: a painting only crosses the bus
    /// while the user has annotation mode open.
    ink_active: bool,
    /// Hidden while this logical browser is not on screen.
    hidden: bool,
}

struct WindowHost {
    dcomp: IDCompositionDevice,
    #[allow(dead_code)]
    target: windows::Win32::Graphics::DirectComposition::IDCompositionTarget,
    root: IDCompositionVisual,
    env: ICoreWebView2Environment3,
    hwnd: HWND,
    panes: HashMap<String, Pane>,
}

#[derive(Default)]
struct BrowserRegistry {
    windows: HashMap<String, WindowHost>,
    pane_windows: HashMap<String, String>,
}

thread_local! {
    static HOST: RefCell<BrowserRegistry> = RefCell::new(BrowserRegistry::default());
}

/// A new window the browser refused, or could not turn into a tab.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NewTargetFailure {
    pub pane_id: String,
    pub url: String,
    pub reason: String,
    /// The tab whose page asked for the window.
    pub caused_by_tab: u32,
}

/// New-window requests taken off a page, plus failures not yet reported.
///
/// Deliberately not a field on [`Host`]: these are filled from inside COM
/// callbacks, and `HOST` may already be borrowed by whatever dispatch is on
/// the stack. A mutex can be taken across that without the re-entrant borrow
/// panic a `RefCell` would cause. It also outlives a host rebuild, so a request
/// in flight keeps the tab it came from if the pane is reconstructed under it.
#[derive(Default)]
struct NewTargetInbox {
    pending: Vec<(String, u32, String)>,
    failures: Vec<NewTargetFailure>,
}

static INBOX: std::sync::Mutex<NewTargetInbox> = std::sync::Mutex::new(NewTargetInbox {
    pending: Vec::new(),
    failures: Vec::new(),
});

/// The content type we can honestly claim for an adopted target.
///
/// Read from the address rather than the response: the tab has to exist before
/// WebView2 has finished the request. Nothing beyond PDF is claimed — knowing
/// more is where a document pipeline would start, and that is deliberately not
/// part of this fix.
pub(crate) fn guess_content_type(url: &str) -> Option<String> {
    let path = url.parse::<tauri::Url>().ok()?.path().to_ascii_lowercase();
    path.ends_with(".pdf").then(|| "application/pdf".to_string())
}

/// Turn every queued new-window request into a managed tab.
///
/// Must run on the UI thread: creating a tab creates a composition controller,
/// which is apartment-bound. Called after every browser action rather than
/// from inside the COM callback, because the callback is already on this
/// thread inside WebView2's own dispatch — creating a webview from there is a
/// re-entrancy the runtime does not support.
pub(crate) fn adopt_new_targets(app: &AppHandle, pane_id: &str) -> Result<Vec<TabInfo>, String> {
    let queued = take_pending_new_targets(pane_id);
    if queued.is_empty() {
        return Ok(Vec::new());
    }
    let mut created = Vec::new();
    for (caused_by_tab, url) in queued {
        match create_tab(app, pane_id, &url) {
            Ok(id) => {
                created.push(TabInfo {
                    id,
                    url,
                    title: String::new(),
                    active: true,
                });
                eprintln!("[browser-pane] new window from tab {caused_by_tab} adopted as tab {id}");
            }
            Err(error) => {
                // Loud, and on purpose. A popup that cannot become a tab has
                // nowhere else to go: letting it through is the invisible
                // surface this fix exists to eliminate.
                record_new_target_failure(pane_id, caused_by_tab, &url, &error);
                eprintln!("[browser-pane] {NEW_TARGET_FAILED} tab {caused_by_tab}: {error}");
            }
        }
    }
    Ok(created)
}

/// A managed tab describing a target a page asked to open.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NewTabReport {
    pub browser_id: String,
    pub tab_id: u32,
    pub title: String,
    pub url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content_type: Option<String>,
    pub active: bool,
}

fn queue_new_target(pane_id: &str, caused_by_tab: u32, url: &str) {
    if let Ok(mut inbox) = INBOX.lock() {
        inbox
            .pending
            .push((pane_id.to_string(), caused_by_tab, url.to_string()));
    }
}

/// Take everything the pages have asked for since the last drain.
fn take_pending_new_targets(pane_id: &str) -> Vec<(u32, String)> {
    let Ok(mut inbox) = INBOX.lock() else {
        return Vec::new();
    };
    let mut mine = Vec::new();
    let mut other = Vec::new();
    for (owner, tab, url) in std::mem::take(&mut inbox.pending) {
        if owner == pane_id {
            mine.push((tab, url));
        } else {
            other.push((owner, tab, url));
        }
    }
    inbox.pending = other;
    mine
}

fn record_new_target_failure(pane_id: &str, caused_by_tab: u32, url: &str, reason: &str) {
    if let Ok(mut inbox) = INBOX.lock() {
        inbox.failures.push(NewTargetFailure {
            pane_id: pane_id.to_string(),
            url: url.to_string(),
            reason: reason.to_string(),
            caused_by_tab,
        });
    }
}

/// Every refusal or failed adoption since the caller last looked.
pub(crate) fn take_new_target_failures(pane_id: &str) -> Vec<NewTargetFailure> {
    let Ok(mut inbox) = INBOX.lock() else {
        return Vec::new();
    };
    let mut mine = Vec::new();
    let mut other = Vec::new();
    for failure in std::mem::take(&mut inbox.failures) {
        if failure.pane_id == pane_id {
            mine.push(failure);
        } else {
            other.push(failure);
        }
    }
    inbox.failures = other;
    mine
}

/// Make `id` the active tab, using the same selection path as the UI.
///
/// Refuses an id this browser does not have: silently ignoring it would leave
/// the agent reading a tab it believes it selected but is not.
pub(crate) fn select_tab(pane_id: &str, id: u32) -> Result<(), String> {
    HOST.with(|cell| {
        let mut registry = cell.borrow_mut();
        let window_label = registry
            .pane_windows
            .get(pane_id)
            .cloned()
            .ok_or("browser pane not open")?;
        let pane = registry
            .windows
            .get_mut(&window_label)
            .and_then(|host| host.panes.get_mut(pane_id))
            .ok_or("browser pane not open")?;
        if pane.tabs.iter().any(|tab| tab.id == id) {
            pane.active = Some(id);
            Ok(())
        } else {
            Err(format!("no such tab: {id}"))
        }
    })
}

/// This browser's identity and its tabs, in one hop.
///
/// The window label is what makes the pane a *browser* rather than an
/// anonymous surface: two panes are two browsers. Reporting the owning session
/// instead would claim a sharing the panes do not actually have.
pub(crate) fn pane_tabs(pane_id: &str) -> Result<(String, Vec<TabInfo>), String> {
    HOST.with(|cell| {
        let registry = cell.borrow();
        let window_label = registry
            .pane_windows
            .get(pane_id)
            .ok_or("browser pane not open")?;
        let pane = registry
            .windows
            .get(window_label)
            .and_then(|host| host.panes.get(pane_id))
            .ok_or("browser pane not open")?;
        Ok((pane.id.clone(), tab_infos(pane)))
    })
}

/// Run `work` on the UI thread and bring back its result.
fn on_ui<T, F>(app: &AppHandle, work: F) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce(&AppHandle) -> Result<T, String> + Send + 'static,
{
    let (tx, rx) = mpsc::channel();
    let app_for_thread = app.clone();
    app.run_on_main_thread(move || {
        let _ = tx.send(work(&app_for_thread));
    })
    .map_err(|error| format!("ui thread: {error}"))?;
    rx.recv_timeout(std::time::Duration::from_secs(30))
        .map_err(|_| "ui thread timed out".to_string())?
}

/// The active tab's webview, cloned out so callers never hold a `HOST` borrow
/// while pumping the message loop — the per-frame bounds loop borrows mutably
/// and the two collide, which showed up as a capture that never completed.
pub(crate) fn active_core(pane_id: &str) -> Result<ICoreWebView2, String> {
    HOST.with(|cell| {
        let registry = cell.borrow();
        let window_label = registry
            .pane_windows
            .get(pane_id)
            .ok_or("browser pane not open")?;
        let pane = registry
            .windows
            .get(window_label)
            .and_then(|host| host.panes.get(pane_id))
            .ok_or("browser pane not open")?;
        let active = pane.active.ok_or("no active tab")?;
        let tab = pane.tabs.iter().find(|t| t.id == active).ok_or("no tab")?;
        Ok(tab.core.clone())
    })
}

/// Run `work` against the active tab's webview with no borrow held.
pub(crate) fn with_active_tab<T, F>(pane_id: &str, work: F) -> Result<T, String>
where
    F: FnOnce(&ICoreWebView2) -> Result<T, String>,
{
    let core = active_core(pane_id)?;
    work(&core)
}

/// Run a script in the active tab and wait for its JSON result.
pub(crate) fn execute_script_blocking(pane_id: &str, script: &str) -> Result<String, String> {
    use webview2_com::ExecuteScriptCompletedHandler;
    let text = HSTRING::from(script);
    let (tx, rx) = mpsc::channel();
    with_active_tab(pane_id, |core| {
        // SAFETY: UI thread; the handler fires on this thread's message loop.
        unsafe {
            core.ExecuteScript(
                PCWSTR(text.as_ptr()),
                &ExecuteScriptCompletedHandler::create(Box::new(move |_r, result| {
                    let _ = tx.send(result);
                    Ok(())
                })),
            )
            .map_err(|error| format!("ExecuteScript: {error}"))
        }
    })?;
    pump_until(&rx)
}

fn err(error: String) -> CommandError {
    CommandError::BrowserFailed(error)
}

// ---------------------------------------------------------------------------
// Host + tab construction
// ---------------------------------------------------------------------------

fn ensure_host(
    app: &AppHandle,
    pane_id: &str,
    window_label: &str,
    bounds: &Bounds,
) -> Result<(), String> {
    let window_exists = HOST.with(|cell| cell.borrow().windows.contains_key(window_label));
    if !window_exists {
        let window = app
            .get_window(window_label)
            .ok_or_else(|| format!("window {window_label} missing"))?;
        let hwnd = window.hwnd().map_err(|e| format!("hwnd: {e}"))?;

        if let Some(webview_window) = app.get_webview_window(window_label) {
            let _ = webview_window.with_webview(|platform| {
                unsafe {
                    use webview2_com::Microsoft::Web::WebView2::Win32::{
                        ICoreWebView2Controller2, COREWEBVIEW2_COLOR,
                    };
                    if let Ok(controller2) = platform.controller().cast::<ICoreWebView2Controller2>() {
                        let clear = COREWEBVIEW2_COLOR { A: 0, R: 0, G: 0, B: 0 };
                        if let Err(error) = controller2.SetDefaultBackgroundColor(clear) {
                            eprintln!("[browser-pane] clear background failed: {error}");
                        }
                    }
                }
            });
        }

        unsafe {
            use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
            use windows::Win32::Graphics::Direct3D11::{
                D3D11CreateDevice, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION,
            };
            use windows::Win32::Graphics::DirectComposition::DCompositionCreateDevice;
            use windows::Win32::Graphics::Dxgi::IDXGIDevice;

            let mut d3d = None;
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                windows::Win32::Foundation::HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut d3d),
                None,
                None,
            )
            .map_err(|e| format!("D3D11CreateDevice: {e}"))?;
            let d3d = d3d.ok_or("no d3d device")?;
            let dxgi: IDXGIDevice = d3d.cast().map_err(|e| format!("dxgi cast: {e}"))?;
            let dcomp: IDCompositionDevice =
                DCompositionCreateDevice(&dxgi).map_err(|e| format!("dcomp: {e}"))?;
            let target = dcomp
                .CreateTargetForHwnd(hwnd, true)
                .map_err(|e| format!("target: {e}"))?;
            let root = dcomp.CreateVisual().map_err(|e| format!("visual: {e}"))?;
            target.SetRoot(&root).map_err(|e| format!("SetRoot: {e}"))?;
            let env = create_environment(app)?;
            HOST.with(|cell| {
                cell.borrow_mut().windows.insert(
                    window_label.to_string(),
                    WindowHost {
                        dcomp,
                        target,
                        root,
                        env,
                        hwnd,
                        panes: HashMap::new(),
                    },
                );
            });
        }
    }

    // One logical pane may move between a docked and detached Tauri window.
    // Controllers are tied to their HWND, so crossing windows recreates only
    // that pane rather than tearing down every browser in the app.
    let previous_window = HOST.with(|cell| cell.borrow().pane_windows.get(pane_id).cloned());
    if previous_window.as_deref().is_some_and(|label| label != window_label) {
        teardown_pane(pane_id);
    }

    HOST.with(|cell| {
        let mut registry = cell.borrow_mut();
        let host = registry
            .windows
            .get_mut(window_label)
            .ok_or("browser window host missing")?;
        let pane = host.panes.entry(pane_id.to_string()).or_insert_with(|| Pane {
            id: pane_id.to_string(),
            tabs: Vec::new(),
            active: None,
            bounds: bounds.clone(),
            next_id: 0,
            generation: 0,
            picker_active: false,
            ink_active: false,
            hidden: true,
        });
        pane.bounds = bounds.clone();
        registry
            .pane_windows
            .insert(pane_id.to_string(), window_label.to_string());
        Ok::<_, String>(())
    })?;
    apply_layout(app, window_label)
}

fn create_environment(app: &AppHandle) -> Result<ICoreWebView2Environment3, String> {
    use webview2_com::Microsoft::Web::WebView2::Win32::CreateCoreWebView2EnvironmentWithOptions;
    use webview2_com::CreateCoreWebView2EnvironmentCompletedHandler;

    // Dedicated profile: browsing logins persist without arbitrary sites
    // sharing storage or security state with Code Dweller's own UI.
    let paths = app.state::<crate::paths::CodeDwellerPaths>();
    let dir = paths.data_root.join("browser-profile");
    std::fs::create_dir_all(&dir).map_err(|e| format!("profile dir: {e}"))?;
    let dir = HSTRING::from(dir.to_string_lossy().as_ref());

    let (tx, rx) = mpsc::channel();
    // SAFETY: UI thread; the handler is invoked from this thread's message loop.
    unsafe {
        CreateCoreWebView2EnvironmentWithOptions(
            PCWSTR::null(),
            PCWSTR(dir.as_ptr()),
            None,
            &CreateCoreWebView2EnvironmentCompletedHandler::create(Box::new(move |result, env| {
                let _ = tx.send(result.and(env.ok_or_else(windows::core::Error::from_thread)));
                Ok(())
            })),
        )
        .map_err(|e| format!("env: {e}"))?;
    }
    let env = pump_until(&rx)?.map_err(|e| format!("env: {e}"))?;
    env.cast().map_err(|e| format!("env3: {e}"))
}

fn create_tab(app: &AppHandle, pane_id: &str, url: &str) -> Result<u32, String> {
    use webview2_com::CreateCoreWebView2CompositionControllerCompletedHandler;

    let (window_label, env, dcomp, root, hwnd, id) = HOST.with(|cell| {
        let mut registry = cell.borrow_mut();
        let window_label = registry
            .pane_windows
            .get(pane_id)
            .cloned()
            .ok_or("browser pane not open")?;
        let host = registry
            .windows
            .get_mut(&window_label)
            .ok_or("browser window host missing")?;
        let pane = host.panes.get_mut(pane_id).ok_or("browser pane not open")?;
        pane.next_id = pane.next_id.saturating_add(1);
        Ok::<_, String>((
            window_label,
            host.env.clone(),
            host.dcomp.clone(),
            host.root.clone(),
            host.hwnd,
            pane.next_id,
        ))
    })?;

    let (composition, visual) = unsafe {
        let visual = dcomp.CreateVisual().map_err(|e| format!("visual: {e}"))?;
        root.AddVisual(&visual, true, None::<&IDCompositionVisual>)
            .map_err(|e| format!("AddVisual: {e}"))?;

        let (tx, rx) = mpsc::channel();
        env.CreateCoreWebView2CompositionController(
            hwnd,
            &CreateCoreWebView2CompositionControllerCompletedHandler::create(Box::new(
                move |result, controller| {
                    let _ = tx
                        .send(result.and(controller.ok_or_else(windows::core::Error::from_thread)));
                    Ok(())
                },
            )),
        )
        .map_err(|e| format!("composition controller: {e}"))?;
        let composition: ICoreWebView2CompositionController =
            pump_until(&rx)?.map_err(|e| format!("controller: {e}"))?;
        composition
            .SetRootVisualTarget(&visual)
            .map_err(|e| format!("SetRootVisualTarget: {e}"))?;
        (composition, visual)
    };

    let controller: ICoreWebView2Controller =
        composition.cast().map_err(|e| format!("controller cast: {e}"))?;
    let core = unsafe {
        controller
            .CoreWebView2()
            .map_err(|e| format!("CoreWebView2: {e}"))?
    };

    unsafe {
        if let Ok(settings) = core.Settings() {
            let _ = settings.SetAreDefaultContextMenusEnabled(false);
            let _ = settings.SetIsStatusBarEnabled(false);
        }
    }

    wire_navigation_events(app, &core, pane_id, id)?;
    picker::attach_bus(app, &core, pane_id)?;

    HOST.with(|cell| {
        let mut registry = cell.borrow_mut();
        let host = registry
            .windows
            .get_mut(&window_label)
            .ok_or("browser window host missing")?;
        let pane = host.panes.get_mut(pane_id).ok_or("browser pane not open")?;
        pane.tabs.push(Tab {
            id,
            visual,
            controller,
            core: core.clone(),
        });
        pane.active = Some(id);
        Ok::<_, String>(())
    })?;

    navigate_tab(pane_id, id, url)?;
    apply_layout(app, &window_label)?;
    Ok(id)
}

fn wire_navigation_events(
    app: &AppHandle,
    core: &ICoreWebView2,
    pane_id: &str,
    id: u32,
) -> Result<(), String> {
    use webview2_com::{
        DocumentTitleChangedEventHandler, NavigationCompletedEventHandler,
        NavigationStartingEventHandler, NewWindowRequestedEventHandler,
    };

    let nav_app = app.clone();
    let title_app = app.clone();
    let guard_app = app.clone();
    let popup_app = app.clone();
    let popup_pane = pane_id.to_string();
    let nav_pane = pane_id.to_string();
    let title_pane = pane_id.to_string();
    unsafe {
        let mut guard_token = Default::default();
        core.add_NavigationStarting(
            &NavigationStartingEventHandler::create(Box::new(move |_s, args| {
                let Some(args) = args else { return Ok(()) };
                let mut raw = windows::core::PWSTR::null();
                if args.Uri(&mut raw).is_err() {
                    let _ = args.SetCancel(true);
                    return Ok(());
                }
                let uri = webview2_com::take_pwstr(raw);
                let allowed = uri
                    .parse::<tauri::Url>()
                    .map(|url| trust::navigation_allowed(&guard_app, &url))
                    .unwrap_or(false);
                if !allowed {
                    let _ = args.SetCancel(true);
                }
                Ok(())
            })),
            &mut guard_token,
        )
        .map_err(|e| format!("navigation guard: {e}"))?;

        let mut popup_token = Default::default();
        core.add_NewWindowRequested(
            &NewWindowRequestedEventHandler::create(Box::new(move |_s, args| {
                let Some(args) = args else { return Ok(()) };
                let mut raw = windows::core::PWSTR::null();
                let url = if args.Uri(&mut raw).is_ok() {
                    webview2_com::take_pwstr(raw)
                } else {
                    String::new()
                };
                let allowed = url
                    .parse::<tauri::Url>()
                    .map(|parsed| trust::navigation_allowed(&popup_app, &parsed))
                    .unwrap_or(false);
                if !allowed {
                    record_new_target_failure(
                        &popup_pane,
                        id,
                        &url,
                        "refused by the browser trust boundary",
                    );
                }
                let _ = args.SetHandled(true);
                if allowed {
                    queue_new_target(&popup_pane, id, &url);
                }
                Ok(())
            })),
            &mut popup_token,
        )
        .map_err(|e| format!("popup guard: {e}"))?;

        let mut token = Default::default();
        core.add_NavigationCompleted(
            &NavigationCompletedEventHandler::create(Box::new(move |_s, _a| {
                HOST.with(|cell| {
                    let mut registry = cell.borrow_mut();
                    if let Some(window_label) = registry.pane_windows.get(&nav_pane).cloned() {
                        if let Some(pane) = registry
                            .windows
                            .get_mut(&window_label)
                            .and_then(|host| host.panes.get_mut(&nav_pane))
                        {
                            pane.generation = pane.generation.saturating_add(1);
                            pane.picker_active = false;
                        }
                    }
                });
                let _ = nav_app.emit(
                    NAVIGATED_EVENT,
                    serde_json::json!({ "paneId": nav_pane, "tabId": id }),
                );
                Ok(())
            })),
            &mut token,
        )
        .map_err(|e| format!("nav event: {e}"))?;

        let mut title_token = Default::default();
        core.add_DocumentTitleChanged(
            &DocumentTitleChangedEventHandler::create(Box::new(move |_s, _a| {
                let _ = title_app.emit(
                    NAVIGATED_EVENT,
                    serde_json::json!({ "paneId": title_pane, "tabId": id }),
                );
                Ok(())
            })),
            &mut title_token,
        )
        .map_err(|e| format!("title event: {e}"))?;
    }
    Ok(())
}

fn navigate_tab(pane_id: &str, id: u32, url: &str) -> Result<(), String> {
    let target = HSTRING::from(url);
    HOST.with(|cell| {
        let registry = cell.borrow();
        let window_label = registry
            .pane_windows
            .get(pane_id)
            .ok_or("browser pane not open")?;
        let pane = registry
            .windows
            .get(window_label)
            .and_then(|host| host.panes.get(pane_id))
            .ok_or("browser pane not open")?;
        let tab = pane.tabs.iter().find(|t| t.id == id).ok_or("no such tab")?;
        unsafe {
            tab.core
                .Navigate(PCWSTR(target.as_ptr()))
                .map_err(|e| format!("navigate: {e}"))
        }
    })
}

fn apply_layout(_app: &AppHandle, window_label: &str) -> Result<(), String> {
    HOST.with(|cell| {
        let registry = cell.borrow();
        let Some(host) = registry.windows.get(window_label) else {
            return Ok(());
        };
        unsafe {
            for pane in host.panes.values() {
                let b = &pane.bounds;
                for tab in &pane.tabs {
                    let active = Some(tab.id) == pane.active;
                    let visible = active && !pane.hidden;
                    tab.visual
                        .SetOffsetX2(b.x as f32)
                        .map_err(|e| format!("offset x: {e}"))?;
                    tab.visual
                        .SetOffsetY2(b.y as f32)
                        .map_err(|e| format!("offset y: {e}"))?;
                    tab.controller
                        .SetBounds(RECT {
                            left: 0,
                            top: 0,
                            right: b.width as i32,
                            bottom: b.height as i32,
                        })
                        .map_err(|e| format!("bounds: {e}"))?;
                    tab.controller
                        .SetIsVisible(visible)
                        .map_err(|e| format!("visible: {e}"))?;

                    let clip = host
                        .dcomp
                        .CreateRectangleClip()
                        .map_err(|e| format!("clip: {e}"))?;
                    clip.SetLeft2(0.0).map_err(|e| format!("clip: {e}"))?;
                    clip.SetTop2(0.0).map_err(|e| format!("clip: {e}"))?;
                    clip.SetRight2(b.width as f32)
                        .map_err(|e| format!("clip: {e}"))?;
                    clip.SetBottom2(b.height as f32)
                        .map_err(|e| format!("clip: {e}"))?;
                    clip.SetBottomLeftRadiusX2(PANEL_CORNER_RADIUS)
                        .map_err(|e| format!("clip: {e}"))?;
                    clip.SetBottomLeftRadiusY2(PANEL_CORNER_RADIUS)
                        .map_err(|e| format!("clip: {e}"))?;
                    clip.SetBottomRightRadiusX2(PANEL_CORNER_RADIUS)
                        .map_err(|e| format!("clip: {e}"))?;
                    clip.SetBottomRightRadiusY2(PANEL_CORNER_RADIUS)
                        .map_err(|e| format!("clip: {e}"))?;
                    tab.visual
                        .SetClip(&clip)
                        .map_err(|e| format!("set clip: {e}"))?;
                }
            }
            // The window target always keeps the shared root. Each pane/tab is
            // an independent child visual; visibility chooses what renders.
            host.target
                .SetRoot(&host.root)
                .map_err(|e| format!("SetRoot: {e}"))?;
            host.dcomp.Commit().map_err(|e| format!("commit: {e}"))?;
        }
        Ok(())
    })
}

fn teardown_pane(pane_id: &str) {
    HOST.with(|cell| {
        let mut registry = cell.borrow_mut();
        let Some(window_label) = registry.pane_windows.remove(pane_id) else {
            return;
        };
        let Some(host) = registry.windows.get_mut(&window_label) else {
            return;
        };
        let Some(pane) = host.panes.remove(pane_id) else {
            return;
        };
        unsafe {
            for tab in &pane.tabs {
                let _ = host.root.RemoveVisual(&tab.visual);
                let _ = tab.controller.Close();
            }
            let _ = host.dcomp.Commit();
        }
    });
}

fn pump_until<T>(rx: &mpsc::Receiver<T>) -> Result<T, String> {
    use windows::Win32::UI::WindowsAndMessaging::{
        DispatchMessageW, PeekMessageW, TranslateMessage, MSG, PM_REMOVE,
    };
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    loop {
        if let Ok(value) = rx.try_recv() {
            return Ok(value);
        }
        if std::time::Instant::now() > deadline {
            return Err("timed out waiting for WebView2".to_string());
        }
        // SAFETY: standard pump on the owning thread.
        unsafe {
            let mut message = MSG::default();
            while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(6));
    }
}

fn snapshot(pane_id: &str) -> PaneState {
    HOST.with(|cell| {
        let registry = cell.borrow();
        let Some(window_label) = registry.pane_windows.get(pane_id) else {
            return PaneState {
                open: false,
                tabs: Vec::new(),
                active_id: None,
                hidden: true,
            };
        };
        let Some(pane) = registry
            .windows
            .get(window_label)
            .and_then(|host| host.panes.get(pane_id))
        else {
            return PaneState {
                open: false,
                tabs: Vec::new(),
                active_id: None,
                hidden: true,
            };
        };
        PaneState {
            open: true,
            tabs: tab_infos(pane),
            active_id: pane.active,
            hidden: pane.hidden,
        }
    })
}

pub(crate) fn pane_window_label(pane_id: &str) -> Result<String, String> {
    HOST.with(|cell| {
        cell.borrow()
            .pane_windows
            .get(pane_id)
            .cloned()
            .ok_or_else(|| "browser pane not open".to_string())
    })
}

pub(crate) fn with_pane<T, F>(pane_id: &str, work: F) -> Result<T, String>
where
    F: FnOnce(&Pane) -> Result<T, String>,
{
    HOST.with(|cell| {
        let registry = cell.borrow();
        let window_label = registry
            .pane_windows
            .get(pane_id)
            .ok_or("browser pane not open")?;
        let pane = registry
            .windows
            .get(window_label)
            .and_then(|host| host.panes.get(pane_id))
            .ok_or("browser pane not open")?;
        work(pane)
    })
}

pub(crate) fn with_pane_mut<T, F>(pane_id: &str, work: F) -> Result<T, String>
where
    F: FnOnce(&mut Pane) -> Result<T, String>,
{
    HOST.with(|cell| {
        let mut registry = cell.borrow_mut();
        let window_label = registry
            .pane_windows
            .get(pane_id)
            .cloned()
            .ok_or("browser pane not open")?;
        let pane = registry
            .windows
            .get_mut(&window_label)
            .and_then(|host| host.panes.get_mut(pane_id))
            .ok_or("browser pane not open")?;
        work(pane)
    })
}

/// One [`TabInfo`] per tab, read from the live webviews.
///
/// The URL and title come from WebView2 rather than from anything the page
/// reported, so what the agent is told is what is actually loaded.
fn tab_infos(pane: &Pane) -> Vec<TabInfo> {
    pane.tabs
        .iter()
        .map(|tab| {
            // SAFETY: UI thread; each out-param is taken exactly once.
            let (url, title) = unsafe {
                let mut raw_url = windows::core::PWSTR::null();
                let url = match tab.core.Source(&mut raw_url) {
                    Ok(()) => webview2_com::take_pwstr(raw_url),
                    Err(_) => String::new(),
                };
                let mut raw_title = windows::core::PWSTR::null();
                let title = match tab.core.DocumentTitle(&mut raw_title) {
                    Ok(()) => webview2_com::take_pwstr(raw_title),
                    Err(_) => String::new(),
                };
                (url, title)
            };
            TabInfo {
                id: tab.id,
                url,
                title,
                active: Some(tab.id) == pane.active,
            }
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Commands
// ---------------------------------------------------------------------------

#[tauri::command]
pub async fn browser_pane_open(
    app: AppHandle,
    pane_id: String,
    window_label: String,
    bounds: Bounds,
    url: Option<String>,
) -> CommandResult<PaneState> {
    let start = url.unwrap_or_else(|| "about:blank".to_string());
    on_ui(&app, move |app| {
        ensure_host(app, &pane_id, &window_label, &bounds)?;
        let empty = with_pane(&pane_id, |pane| Ok(pane.tabs.is_empty()))?;
        if empty {
            create_tab(app, &pane_id, &start)?;
        }
        Ok(snapshot(&pane_id))
    })
    .map_err(err)
}

#[tauri::command]
pub async fn browser_pane_set_bounds(
    app: AppHandle,
    pane_id: String,
    bounds: Bounds,
) -> CommandResult<()> {
    on_ui(&app, move |app| {
        with_pane_mut(&pane_id, |pane| {
            pane.bounds = bounds.clone();
            Ok(())
        })?;
        let window_label = pane_window_label(&pane_id)?;
        apply_layout(app, &window_label)
    })
    .map_err(err)
}

#[tauri::command]
pub async fn browser_pane_state(app: AppHandle, pane_id: String) -> CommandResult<PaneState> {
    on_ui(&app, move |_| Ok(snapshot(&pane_id))).map_err(err)
}

#[tauri::command]
pub async fn browser_pane_navigate(
    app: AppHandle,
    pane_id: String,
    id: u32,
    url: String,
) -> CommandResult<PaneState> {
    let resolved = trust::resolve_address(&url).map_err(err)?;
    // Typed addresses are checked here; NavigationStarting below covers
    // redirects, link clicks and script navigation.
    if !trust::navigation_allowed(&app, &resolved) {
        return Err(err(format!("refused by trust boundary: {resolved}")));
    }
    on_ui(&app, move |_| {
        navigate_tab(&pane_id, id, resolved.as_str())?;
        Ok(snapshot(&pane_id))
    })
    .map_err(err)
}

#[tauri::command]
pub async fn browser_pane_new_tab(
    app: AppHandle,
    pane_id: String,
    url: Option<String>,
) -> CommandResult<PaneState> {
    let start = url.unwrap_or_else(|| "about:blank".to_string());
    on_ui(&app, move |app| {
        create_tab(app, &pane_id, &start)?;
        Ok(snapshot(&pane_id))
    })
    .map_err(err)
}

#[tauri::command]
pub async fn browser_pane_select_tab(
    app: AppHandle,
    pane_id: String,
    id: u32,
) -> CommandResult<PaneState> {
    on_ui(&app, move |app| {
        select_tab(&pane_id, id)?;
        let window_label = pane_window_label(&pane_id)?;
        apply_layout(app, &window_label)?;
        Ok(snapshot(&pane_id))
    })
    .map_err(err)
}

#[tauri::command]
pub async fn browser_pane_close_tab(
    app: AppHandle,
    pane_id: String,
    id: u32,
) -> CommandResult<PaneState> {
    on_ui(&app, move |app| {
        let window_label = pane_window_label(&pane_id)?;
        let removed = with_pane_mut(&pane_id, |pane| {
            let removed = pane
                .tabs
                .iter()
                .position(|tab| tab.id == id)
                .map(|index| pane.tabs.remove(index));
            if pane.active == Some(id) {
                pane.active = pane.tabs.last().map(|tab| tab.id);
            }
            Ok(removed)
        })?;
        if let Some(tab) = removed {
            HOST.with(|cell| {
                let registry = cell.borrow();
                if let Some(host) = registry.windows.get(&window_label) {
                    unsafe {
                        let _ = host.root.RemoveVisual(&tab.visual);
                        let _ = tab.controller.Close();
                    }
                }
            });
        }
        apply_layout(app, &window_label)?;
        Ok(snapshot(&pane_id))
    })
    .map_err(err)
}

/// delta 0 reloads, -1 back, 1 forward.
#[tauri::command]
pub async fn browser_pane_history(
    app: AppHandle,
    pane_id: String,
    id: u32,
    delta: i32,
) -> CommandResult<()> {
    on_ui(&app, move |_| {
        with_pane(&pane_id, |pane| {
            let tab = pane.tabs.iter().find(|t| t.id == id).ok_or("no such tab")?;
            // SAFETY: UI thread.
            unsafe {
                match delta {
                    0 => tab.core.Reload().map_err(|e| format!("reload: {e}")),
                    d if d < 0 => tab.core.GoBack().map_err(|e| format!("back: {e}")),
                    _ => tab.core.GoForward().map_err(|e| format!("forward: {e}")),
                }
            }
        })
    })
    .map_err(err)
}

/// Forward a pointer event from the transparent DOM hole into the browser.
///
/// Coordinates are relative to the pane's top-left, in physical pixels — the
/// composition controller expects them in its own client space.
#[tauri::command]
pub async fn browser_pane_mouse(
    app: AppHandle,
    pane_id: String,
    kind: String,
    x: i32,
    y: i32,
    wheel: i32,
    buttons: u32,
) -> CommandResult<()> {
    on_ui(&app, move |_| {
        with_pane(&pane_id, |pane| {
            let Some(active) = pane.active else {
                return Ok(());
            };
            let Some(tab) = pane.tabs.iter().find(|t| t.id == active) else {
                return Ok(());
            };
            let composition: ICoreWebView2CompositionController = tab
                .controller
                .cast()
                .map_err(|e| format!("composition cast: {e}"))?;
            let event = match kind.as_str() {
                "move" => MOUSE_MOVE,
                "down" => MOUSE_LEFT_DOWN,
                "up" => MOUSE_LEFT_UP,
                "rightdown" => MOUSE_RIGHT_DOWN,
                "rightup" => MOUSE_RIGHT_UP,
                "wheel" => MOUSE_WHEEL,
                "leave" => MOUSE_LEAVE,
                _ => return Ok(()),
            };
            // mouseData carries the wheel delta for wheel events and is
            // required to be zero for ordinary button events — passing the DOM
            // button bitmask there is rejected with E_INVALIDARG.
            let data = if event == MOUSE_WHEEL { wheel as u32 } else { 0 };
            // Held buttons belong in the virtual-keys argument instead.
            let mut keys = 0u32;
            if buttons & 1 != 0 {
                keys |= 0x0001; // MK_LBUTTON
            }
            if buttons & 2 != 0 {
                keys |= 0x0002; // MK_RBUTTON
            }
            // SAFETY: UI thread.
            unsafe {
                composition
                    .SendMouseInput(
                        COREWEBVIEW2_MOUSE_EVENT_KIND(event),
                        webview2_com::Microsoft::Web::WebView2::Win32::COREWEBVIEW2_MOUSE_EVENT_VIRTUAL_KEYS(keys as i32),
                        data,
                        POINT { x, y },
                    )
                    .map_err(|e| format!("SendMouseInput: {e}"))
            }
        })
    })
    .map_err(err)
}

/// Hand keyboard focus to the browser, or take it back.
#[tauri::command]
pub async fn browser_pane_focus(
    app: AppHandle,
    pane_id: String,
    focused: bool,
) -> CommandResult<()> {
    use webview2_com::Microsoft::Web::WebView2::Win32::COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC;
    on_ui(&app, move |_| {
        with_pane(&pane_id, |pane| {
            let Some(active) = pane.active else {
                return Ok(());
            };
            let Some(tab) = pane.tabs.iter().find(|t| t.id == active) else {
                return Ok(());
            };
            // SAFETY: UI thread.
            unsafe {
                if focused {
                    tab.controller
                        .MoveFocus(COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC)
                        .map_err(|e| format!("MoveFocus: {e}"))
                } else {
                    Ok(())
                }
            }
        })
    })
    .map_err(err)
}

/// Agent-facing read of the active page's interactive elements.
#[tauri::command]
pub async fn browser_pane_snapshot(
    app: AppHandle,
    pane_id: String,
) -> CommandResult<serde_json::Value> {
    let (tx, rx) = std::sync::mpsc::channel();
    let script = HSTRING::from(format!(
        "(() => {{ try {{ return JSON.stringify({}); }} catch (e) {{ return '[]'; }} }})()",
        crate::browser_controller::SNAPSHOT_ELEMENTS_SCRIPT
    ));
    on_ui(&app, move |_| {
        with_pane(&pane_id, |pane| {
            let active = pane.active.ok_or("no active tab")?;
            let tab = pane.tabs.iter().find(|t| t.id == active).ok_or("no tab")?;
            use webview2_com::ExecuteScriptCompletedHandler;
            // SAFETY: UI thread.
            unsafe {
                tab.core
                    .ExecuteScript(
                        PCWSTR(script.as_ptr()),
                        &ExecuteScriptCompletedHandler::create(Box::new(move |_r, result| {
                            let _ = tx.send(result);
                            Ok(())
                        })),
                    )
                    .map_err(|e| format!("ExecuteScript: {e}"))?;
            }
            // ExecuteScript hands back the JSON-serialized return value, so the
            // element array arrives double-encoded.
            let raw: String = pump_until(&rx)?;
            let outer: serde_json::Value =
                serde_json::from_str(&raw).unwrap_or(serde_json::Value::Null);
            let inner: String = outer
                .as_str()
                .map(str::to_string)
                .unwrap_or_else(|| "[]".to_string());
            Ok(serde_json::from_str(&inner).unwrap_or(serde_json::Value::Null))
        })
    })
    .map_err(err)
}

/// Freeze the active tab as a Cave Paintings frame.
///
/// Goes through the tab's own `CapturePreview` rather than the shared
/// `capture_frame_of` helper: this browser is not a Tauri webview, so there is
/// no `PlatformWebview` to hand that path.
#[tauri::command]
pub async fn browser_pane_capture(
    app: AppHandle,
    pane_id: String,
) -> CommandResult<crate::paintings_capture::CapturedFrame> {
    capture_frame(&app, &pane_id).map_err(err)
}

/// The raster itself. Split out from the command because the in-page ink lane
/// needs it too — it commits by asking for a frame of the page with the marks
/// already drawn into it.
///
/// Must not be called from the UI thread: it hops there and pumps.
pub(crate) fn capture_frame(
    app: &AppHandle,
    pane_id: &str,
) -> Result<crate::paintings_capture::CapturedFrame, String> {
    use base64::Engine as _;
    use webview2_com::CapturePreviewCompletedHandler;
    use webview2_com::Microsoft::Web::WebView2::Win32::COREWEBVIEW2_CAPTURE_PREVIEW_IMAGE_FORMAT_PNG;
    use windows::Win32::System::Com::StructuredStorage::CreateStreamOnHGlobal;
    use windows::Win32::System::Com::{IStream, STREAM_SEEK_SET};

    let pane_for_scale = pane_id.to_string();
    let scale = on_ui(app, move |app| {
        let label = pane_window_label(&pane_for_scale)?;
        app.get_window(&label)
            .ok_or("host window missing")?
            .scale_factor()
            .map_err(|error| format!("scale factor: {error}"))
    })
    ?;

    let (tx, rx) = mpsc::channel::<Result<Vec<u8>, String>>();
    let pane_for_capture = pane_id.to_string();
    on_ui(app, move |_| {
        with_active_tab(&pane_for_capture, |core| {
            // SAFETY: UI thread; the completion handler fires on the same
            // thread via the message loop.
            unsafe {
                let stream: IStream = CreateStreamOnHGlobal(
                    windows::Win32::Foundation::HGLOBAL::default(),
                    true,
                )
                .map_err(|error| format!("stream: {error}"))?;
                let read_stream = stream.clone();
                let handler = CapturePreviewCompletedHandler::create(Box::new(move |result| {
                    let outcome = (|| -> Result<Vec<u8>, String> {
                        result.map_err(|error| format!("capture: {error}"))?;
                        read_stream
                            .Seek(0, STREAM_SEEK_SET, None)
                            .map_err(|error| format!("seek: {error}"))?;
                        let mut png = Vec::new();
                        let mut chunk = [0u8; 16384];
                        loop {
                            let mut read = 0u32;
                            read_stream
                                .Read(
                                    chunk.as_mut_ptr() as *mut _,
                                    chunk.len() as u32,
                                    Some(&mut read),
                                )
                                .ok()
                                .map_err(|error| format!("read: {error}"))?;
                            if read == 0 {
                                break;
                            }
                            png.extend_from_slice(&chunk[..read as usize]);
                        }
                        Ok(png)
                    })();
                    let _ = tx.send(outcome);
                    Ok(())
                }));
                core.CapturePreview(
                    COREWEBVIEW2_CAPTURE_PREVIEW_IMAGE_FORMAT_PNG,
                    &stream,
                    &handler,
                )
                .map_err(|error| format!("CapturePreview: {error}"))?;
            }
            pump_until(&rx)
        })
    })
    ?
    .and_then(|png| {
        // The raster is what marks are laid over, so its own dimensions are
        // authoritative rather than the pane bounds.
        let (width, height) = crate::paintings_capture::png_dimensions(&png)?;
        Ok(crate::paintings_capture::CapturedFrame {
            png_base64: base64::engine::general_purpose::STANDARD.encode(&png),
            physical_width: width,
            physical_height: height,
            device_pixel_ratio: scale,
            captured_at: chrono::Utc::now().to_rfc3339(),
        })
    })
}

/// Open a local file in the browser.
///
/// The path never reaches the browser. Code Dweller authorizes a directory
/// scope for it — silently when the file is inside the project, through the
/// ordinary permission prompt when it is not — and serves that scope over its
/// own loopback endpoint. What the tab navigates to is an http URL carrying an
/// opaque route id, which the existing trust boundary already permits without
/// being changed.
#[tauri::command]
pub async fn browser_pane_open_local(
    app: AppHandle,
    pane_id: String,
    path: String,
    session_id: Option<String>,
    sandbox_html: Option<bool>,
) -> CommandResult<local_content::AuthorizedRoute> {
    let paths = app
        .try_state::<crate::paths::CodeDwellerPaths>()
        .ok_or_else(|| err("paths unavailable".to_string()))?
        .inner()
        .clone();
    let route = if sandbox_html.unwrap_or(false) {
        local_content::authorize_isolated_preview(&app, &paths, &path, session_id.as_deref()).await?
    } else {
        local_content::authorize(&app, &paths, &path, session_id.as_deref()).await?
    };
    let target = route.url.clone();
    on_ui(&app, move |_| {
        let id = with_pane(&pane_id, |pane| pane.active.ok_or("no active tab".to_string()))?;
        navigate_tab(&pane_id, id, &target)
    })
    .map_err(err)?;
    Ok(route)
}

/// Hide or show the pane without discarding its tabs. Switching viewport tabs
/// uses this; closing the browser entirely is `browser_pane_close`.
#[tauri::command]
pub async fn browser_pane_set_visible(
    app: AppHandle,
    pane_id: String,
    visible: bool,
) -> CommandResult<()> {
    on_ui(&app, move |app| {
        with_pane_mut(&pane_id, |pane| {
            pane.hidden = !visible;
            Ok(())
        })?;
        let window_label = pane_window_label(&pane_id)?;
        apply_layout(app, &window_label)
    })
    .map_err(err)
}

/// Read state out of the live page. The script is wrapped so a throw comes back
/// as a value — WebView2 discards exceptions otherwise.
#[tauri::command]
pub async fn browser_pane_eval(
    app: AppHandle,
    pane_id: String,
    script: String,
) -> CommandResult<String> {
    on_ui(&app, move |_| {
        let wrapped = format!(
            "(() => {{ try {{ return String((() => {{ {script} }})()); }}              catch (e) {{ return 'ERR ' + String((e && e.message) || e); }} }})()"
        );
        execute_script_blocking(&pane_id, &wrapped)
    })
    .map_err(err)
}

#[tauri::command]
pub async fn browser_pane_close(app: AppHandle, pane_id: String) -> CommandResult<()> {
    // Every local-content scope goes with the pane. A grant exists to open one
    // page; it has no reason to outlive the browser that asked for it.
    if let Some(state) = app.try_state::<local_content::LocalContentState>() {
        state.revoke_owner(&pane_id);
    }
    on_ui(&app, move |_| {
        teardown_pane(&pane_id);
        Ok(())
    })
    .map_err(err)
}
