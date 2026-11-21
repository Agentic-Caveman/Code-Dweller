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
use std::collections::{hash_map::Entry, HashMap};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, OnceLock};
use tauri::{AppHandle, Emitter, Manager};
use webview2_com::Microsoft::Web::WebView2::Win32::{
    ICoreWebView2, ICoreWebView2CompositionController, ICoreWebView2Controller,
    ICoreWebView2Environment3, COREWEBVIEW2_MOUSE_EVENT_KIND,
};
use windows::core::{Interface, HSTRING, PCWSTR};
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::DirectComposition::{IDCompositionDevice, IDCompositionVisual};

pub mod agent;
pub mod activity;
mod history;
mod input;
mod native_mouse;
pub mod ink;
pub mod local_content;
pub mod menu;
pub mod page_picker;
pub mod picker;
pub mod trust;

pub const NAVIGATED_EVENT: &str = "browser-pane-navigated";

/// The URL/title alone can remain populated after a failed WebView2 load.
/// Surface the real navigation status instead of leaving an unexplained blank
/// browser. This is separate from native surface visibility recovery.
fn navigation_error(status: webview2_com::Microsoft::Web::WebView2::Win32::COREWEBVIEW2_WEB_ERROR_STATUS) -> String {
    use webview2_com::Microsoft::Web::WebView2::Win32::*;
    let reason = if status == COREWEBVIEW2_WEB_ERROR_STATUS_CANNOT_CONNECT { "Cannot connect to the website" }
        else if status == COREWEBVIEW2_WEB_ERROR_STATUS_CONNECTION_ABORTED { "Connection was interrupted" }
        else if status == COREWEBVIEW2_WEB_ERROR_STATUS_DISCONNECTED { "Network is disconnected" }
        else if status == COREWEBVIEW2_WEB_ERROR_STATUS_HOST_NAME_NOT_RESOLVED { "Website address could not be resolved" }
        else { "The webpage failed to load" };
    format!("{reason} (WebView2: {status:?})")
}

/// The error a page gets for a new window Code Dweller could not adopt.
///
/// A leading token so it can be recognised without parsing prose: a popup that
/// is refused, or that fails to become a tab, must never end as a window nobody
/// can see or reach — and silence is not an acceptable fallback.
pub const NEW_TARGET_FAILED: &str = "browser_new_target_failed";

/// Matches `--radius-overlay` in the app's stylesheet. The pane's own corners
/// are drawn by CSS; this is what keeps the page inside them.
const PANEL_CORNER_RADIUS: f32 = 16.0;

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
    /// An offscreen but compositing WebView2 host, not a visible Browser tile.
    #[serde(default)]
    pub background: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Bounds {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

/// Physical WebView2 viewport pixels. The automatic value is published by the
/// main workstation after calculating the rectangle a newly opened Browser
/// panel would actually receive. Agent overrides are isolated per owner.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ViewportSize { width: u32, height: u32 }

impl ViewportSize {
    fn checked(width: u32, height: u32) -> Result<Self, String> {
        if !(320..=3840).contains(&width) || !(240..=2160).contains(&height) {
            return Err("browser viewport must be 320–3840 pixels wide and 240–2160 pixels high".into());
        }
        Ok(Self { width, height })
    }

    fn offscreen_bounds(self) -> Bounds {
        Bounds { x: -16_384.0, y: -16_384.0, width: f64::from(self.width), height: f64::from(self.height) }
    }
}

#[derive(Default)]
struct ViewportSettings {
    default: Option<ViewportSize>,
    per_session: HashMap<String, ViewportSize>,
}

static VIEWPORT_SETTINGS: OnceLock<Mutex<ViewportSettings>> = OnceLock::new();
fn viewport_settings() -> &'static Mutex<ViewportSettings> {
    VIEWPORT_SETTINGS.get_or_init(|| Mutex::new(ViewportSettings::default()))
}

/// Called by the main renderer on window/layout/scale changes. This does not
/// open a Browser panel and never changes a user-visible pane's bounds.
#[tauri::command]
pub fn browser_pane_set_default_viewport(width: u32, height: u32) -> Result<(), String> {
    let size = ViewportSize::checked(width, height)?;
    viewport_settings().lock().map_err(|_| "browser viewport settings poisoned")?.default = Some(size);
    Ok(())
}

fn default_browser_viewport(app: &AppHandle) -> ViewportSize {
    if let Ok(guard) = viewport_settings().lock() {
        if let Some(size) = guard.default { return size; }
    }
    // Startup fallback before the main renderer has published its workstation
    // layout. Match the ordinary Main|Browser split instead of 1280x800.
    if let Some(main) = app.get_webview_window("main") {
        if let (Ok(inner), Ok(scale)) = (main.inner_size(), main.scale_factor()) {
            let scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
            let css_width = f64::from(inner.width) / scale;
            let css_height = f64::from(inner.height) / scale;
            let width = (((css_width - 60.0) / 2.0 - 4.0) * scale).round().clamp(320.0, 3840.0) as u32;
            let height = ((css_height - 36.0 - 36.0 - 40.0 - 4.0) * scale).round().clamp(240.0, 2160.0) as u32;
            return ViewportSize { width, height };
        }
    }
    ViewportSize { width: 1280, height: 800 }
}

fn browser_viewport_for_owner(app: &AppHandle, pane_id: &str) -> ViewportSize {
    if let Ok(guard) = viewport_settings().lock() {
        if let Some(&size) = guard.per_session.get(pane_id) { return size; }
    }
    default_browser_viewport(app)
}

/// Agent-only override. Leave the visible Browser pane controlled by its
/// actual hole; a subsequent background call uses the new owner-specific size.
pub(crate) fn set_agent_viewport(app: &AppHandle, pane_id: &str, width: u32, height: u32) -> Result<(), String> {
    let size = ViewportSize::checked(width, height)?;
    viewport_settings().lock().map_err(|_| "browser viewport settings poisoned")?
        .per_session.insert(pane_id.to_string(), size);
    let pane_id = pane_id.to_string();
    on_ui(app, move |app| {
        let background = with_pane(&pane_id, |pane| Ok(pane.background)).unwrap_or(false);
        if background {
            with_pane_mut(&pane_id, |pane| { pane.bounds = size.offscreen_bounds(); Ok(()) })?;
            apply_layout(app, &pane_window_label(&pane_id)?)?;
        }
        Ok(())
    })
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
    background: bool,
    mouse_window: native_mouse::MouseWindow,
    /// Pressed-button and double-click state is isolated per tab.
    mouse_input: HashMap<u32, input::MouseState>,
    /// Current guest focus owner, updated directly by controller focus events.
    focus_state: Arc<AtomicU32>,
}

struct WindowHost {
    app: AppHandle,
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
    /// Explicit ownership destination. BrowserPanePanel mounts in separate
    /// webview windows and may have in-flight opens from the previous host.
    /// Only the destination selected by the Detach/Dock controller may rehost.
    transfer_targets: HashMap<String, String>,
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
    let previous_input = HOST.with(|cell| {
        let registry = cell.borrow();
        let window_label = registry.pane_windows.get(pane_id).ok_or("browser pane not open")?;
        let pane = registry.windows.get(window_label).and_then(|host| host.panes.get(pane_id)).ok_or("browser pane not open")?;
        if !pane.tabs.iter().any(|tab| tab.id == id) {
            return Err(format!("no such tab: {id}"));
        }
        Ok(pane.active.filter(|active| *active != id).and_then(|active| {
            pane.tabs.iter().find(|tab| tab.id == active).map(|tab| (
                active,
                tab.controller.clone(),
                pane.mouse_input.get(&active).cloned().unwrap_or_default(),
            ))
        }))
    })?;
    if let Some((_, controller, state)) = &previous_input {
        let mut state = state.clone();
        release_mouse_state(controller, &mut state)?;
    }
    let capture = HOST.with(|cell| {
        let mut registry = cell.borrow_mut();
        let window_label = registry.pane_windows.get(pane_id).cloned().ok_or("browser pane not open")?;
        let pane = registry.windows.get_mut(&window_label).and_then(|host| host.panes.get_mut(pane_id)).ok_or("browser pane not open")?;
        let capture = previous_input.as_ref().map(|_| pane.mouse_window.hwnd());
        if let Some((previous, _, _)) = previous_input {
            if pane.active != Some(previous) {
                return Err("browser tab changed while releasing pointer input".into());
            }
            pane.mouse_input.remove(&previous);
            pane.focus_state.store(0, Ordering::Relaxed);
        }
        if !pane.tabs.iter().any(|tab| tab.id == id) {
            return Err(format!("no such tab: {id}"));
        }
        pane.active = Some(id);
        Ok::<_, String>(capture)
    })?;
    if let Some(hwnd) = capture { native_mouse::release_capture(hwnd); }
    Ok(())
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

/// Dispatch input through WebView2's Chrome DevTools Protocol. Unlike a
/// synthetic DOM KeyboardEvent this runs Chromium's normal input/default-
/// action pipeline (Enter submission, Tab focus changes, etc.).
pub(crate) fn devtools_method_blocking(
    pane_id: &str,
    method: &str,
    params: &serde_json::Value,
) -> Result<serde_json::Value, String> {
    use webview2_com::CallDevToolsProtocolMethodCompletedHandler;
    let method = HSTRING::from(method);
    let parameters = HSTRING::from(params.to_string());
    let (tx, rx) = mpsc::channel();
    with_active_tab(pane_id, |core| unsafe {
        core.CallDevToolsProtocolMethod(
            PCWSTR(method.as_ptr()),
            PCWSTR(parameters.as_ptr()),
            &CallDevToolsProtocolMethodCompletedHandler::create(Box::new(move |status, result| {
                let value: Result<String, String> = if status.is_err() {
                    Err(format!("DevTools callback failed: {status:?}"))
                } else {
                    Ok(result.to_string())
                };
                let _ = tx.send(value);
                Ok(())
            })),
        )
        .map_err(|error| format!("DevTools dispatch failed: {error}"))
    })?;
    let json = pump_until(&rx)??;
    let value: serde_json::Value = serde_json::from_str(&json)
        .map_err(|error| format!("DevTools response was not JSON: {error}"))?;
    if value.get("error").is_some() {
        return Err(format!("DevTools rejected input: {value}"));
    }
    Ok(value)
}

fn err(error: String) -> CommandError {
    CommandError::BrowserFailed(error)
}

// ---------------------------------------------------------------------------
// Host + tab construction
// ---------------------------------------------------------------------------

unsafe extern "system" fn browser_host_window_proc(
    hwnd: windows_sys::Win32::Foundation::HWND,
    message: u32,
    wparam: usize,
    lparam: isize,
    subclass: usize,
    _: usize,
) -> isize {
    use windows::Win32::UI::WindowsAndMessaging::{WA_INACTIVE, WM_ACTIVATE, WM_NCDESTROY};
    use windows_sys::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass};

    if message == WM_ACTIVATE && wparam & 0xffff == WA_INACTIVE as usize {
        let target = HOST.with(|cell| {
            let registry = cell.try_borrow().ok()?;
            let (label, host) = registry.windows.iter().find(|(_, host)| host.hwnd.0 == hwnd)?;
            let mouse_windows = host.panes.values().map(|pane| pane.mouse_window.hwnd()).collect::<Vec<_>>();
            Some((host.app.clone(), label.clone(), mouse_windows))
        });
        if let Some((app, label, mouse_windows)) = target {
            for hwnd in mouse_windows { native_mouse::release_capture(hwnd); }
            let _ = app.emit_to(label.as_str(), "browser-pane-window-deactivated",
                serde_json::json!({ "windowLabel": label }));
        }
    }
    // SAFETY: the callback and subclass ID identify this HWND's own hook.
    unsafe {
        if message == WM_NCDESTROY {
            RemoveWindowSubclass(hwnd, Some(browser_host_window_proc), subclass);
        }
        DefSubclassProc(hwnd, message, wparam, lparam)
    }
}

fn ensure_host(
    app: &AppHandle,
    pane_id: &str,
    window_label: &str,
    bounds: &Bounds,
) -> Result<(), String> {
    use windows::Win32::UI::WindowsAndMessaging::IsWindow;

    let allowed_target = HOST.with(|cell| cell.borrow().transfer_targets.get(pane_id).cloned());
    if let Some(target) = allowed_target {
        if target != window_label {
            return Err(format!(
                "browser pane {pane_id} is assigned to {target}, not {window_label}"
            ));
        }
    }

    // A detached Tauri window may be closed and later created under the same
    // label, but its HWND is NEVER the same native object. Keeping an old
    // DirectComposition target/controller keyed only by the label caused
    // WebView2 to PostMessage to its destroyed HWND (0x80070578).
    let window = app.get_window(window_label)
        .ok_or_else(|| format!("window {window_label} missing"))?;
    let hwnd = window.hwnd().map_err(|error| format!("hwnd: {error}"))?;
    if !unsafe { IsWindow(Some(hwnd)) }.as_bool() {
        return Err(format!("window {window_label} has an invalid HWND"));
    }
    let cached_is_stale = HOST.with(|cell| {
        let registry = cell.borrow();
        registry.windows.get(window_label).is_some_and(|host|
            host.hwnd != hwnd || !unsafe { IsWindow(Some(host.hwnd)) }.as_bool())
    });
    if cached_is_stale {
        eprintln!("[browser-pane] discarding stale native host for {window_label}");
        // The native window is already gone: never try to close its WebView2
        // controllers (that itself posts into the invalid HWND).
        HOST.with(|cell| {
            let mut registry = cell.borrow_mut();
            registry.pane_windows.retain(|_, label| label != window_label);
            registry.windows.remove(window_label);
        });
    }
    let window_exists = HOST.with(|cell| cell.borrow().windows.contains_key(window_label));
    if !window_exists {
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
            // WM_ACTIVATE tracks the HWND even when keyboard focus is in a guest.
            use windows_sys::Win32::UI::Shell::SetWindowSubclass;
            if SetWindowSubclass(hwnd.0, Some(browser_host_window_proc), 0, 0) == 0 {
                return Err("could not observe browser host window activation".into());
            }
            HOST.with(|cell| {
                cell.borrow_mut().windows.insert(
                    window_label.to_string(),
                    WindowHost {
                        app: app.clone(),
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
    // Controllers are tied to their HWND, but its tabs and navigation are
    // logical pane state. Preserve them before tearing down the controllers.
    // Otherwise every Detach/Dock silently reset the browser to about:blank.
    let previous_window = HOST.with(|cell| cell.borrow().pane_windows.get(pane_id).cloned());
    let previous_tabs = if previous_window.as_deref().is_some_and(|label| label != window_label) {
        let prior = snapshot(pane_id);
        eprintln!(
            "[browser-pane] rehost begin: pane={pane_id}, from={}, to={window_label}, tabs={}",
            previous_window.as_deref().unwrap_or_default(),
            prior.tabs.len(),
        );
        Some((prior.tabs, prior.active_id))
    } else {
        None
    };
    if previous_window.as_deref().is_some_and(|label| label != window_label) {
        teardown_pane(pane_id);
    }

    HOST.with(|cell| {
        let mut registry = cell.borrow_mut();
        let host = registry
            .windows
            .get_mut(window_label)
            .ok_or("browser window host missing")?;
        match host.panes.entry(pane_id.to_string()) {
            Entry::Occupied(mut pane) => pane.get_mut().bounds = bounds.clone(),
            Entry::Vacant(pane) => {
                pane.insert(Pane {
                    id: pane_id.to_string(),
                    tabs: Vec::new(),
                    active: None,
                    bounds: bounds.clone(),
                    next_id: 0,
                    generation: 0,
                    picker_active: false,
                    ink_active: false,
                    hidden: true,
                    background: false,
                    mouse_window: native_mouse::MouseWindow::new(hwnd)?,
                    mouse_input: HashMap::new(),
                    focus_state: Arc::new(AtomicU32::new(0)),
                });
            }
        }
        registry
            .pane_windows
            .insert(pane_id.to_string(), window_label.to_string());
        Ok::<_, String>(())
    })?;
    if let Some((tabs, active_id)) = previous_tabs {
        let mut selected = None;
        let count = tabs.len();
        for tab in tabs {
            let url = if tab.url.trim().is_empty() { "about:blank" } else { tab.url.as_str() };
            let id = create_tab(app, pane_id, url)?;
            if Some(tab.id) == active_id { selected = Some(id); }
        }
        if let Some(selected) = selected {
            select_tab(pane_id, selected)?;
        }
        eprintln!("[browser-pane] rehost complete: pane={pane_id}, window={window_label}, tabs={count}");
    }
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

    let (window_label, env, dcomp, root, hwnd, id, focus_state) = HOST.with(|cell| {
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
            pane.focus_state.clone(),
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

    wire_focus_events(&controller, focus_state.clone(), id)?;

    unsafe {
        if let Ok(settings) = core.Settings() {
            // The native request is routed to our in-page menu. A page that
            // cancels its own DOM contextmenu never raises this notification.
            let _ = settings.SetAreDefaultContextMenusEnabled(true);
            let _ = settings.SetIsStatusBarEnabled(false);
        }
        // Prefer dark UI and dark-aware sites even when Windows is configured
        // for a light appearance. This is a browser preference, not forced
        // recoloring of a website that only supports a light theme.
        use webview2_com::Microsoft::Web::WebView2::Win32::{
            ICoreWebView2_13, COREWEBVIEW2_PREFERRED_COLOR_SCHEME_DARK,
        };
        if let Ok(core13) = core.cast::<ICoreWebView2_13>() {
            if let Ok(profile) = core13.Profile() {
                if let Err(error) = profile.SetPreferredColorScheme(COREWEBVIEW2_PREFERRED_COLOR_SCHEME_DARK) {
                    eprintln!("[browser-pane] dark color scheme preference failed: {error}");
                }
            }
        }
    }

    wire_navigation_events(app, &core, pane_id, id)?;
    menu::attach_context_menu(&core, &controller, pane_id, id)?;
    picker::attach_bus(app, &core, pane_id)?;

    let previous_active = with_pane(pane_id, |pane| Ok(pane.active))?;
    if let Some(previous) = previous_active {
        release_tab_input(pane_id, previous)?;
    }
    HOST.with(|cell| {
        let mut registry = cell.borrow_mut();
        let host = registry
            .windows
            .get_mut(&window_label)
            .ok_or("browser window host missing")?;
        let pane = host.panes.get_mut(pane_id).ok_or("browser pane not open")?;
        if pane.active != previous_active {
            return Err("browser tab changed while opening a new tab".into());
        }
        pane.tabs.push(Tab {
            id,
            visual,
            controller,
            core: core.clone(),
        });
        pane.active = Some(id);
        pane.focus_state.store(0, Ordering::Relaxed);
        Ok::<_, String>(())
    })?;

    navigate_tab(pane_id, id, url)?;
    apply_layout(app, &window_label)?;
    Ok(id)
}

fn wire_focus_events(
    controller: &ICoreWebView2Controller,
    focus_state: Arc<AtomicU32>,
    tab_id: u32,
) -> Result<(), String> {
    use webview2_com::FocusChangedEventHandler;
    unsafe {
        let got_focus_state = focus_state.clone();
        let mut got_focus_token = Default::default();
        controller.add_GotFocus(
            &FocusChangedEventHandler::create(Box::new(move |_sender, _args| {
                got_focus_state.store(tab_id, Ordering::Relaxed);
                Ok(())
            })),
            &mut got_focus_token,
        ).map_err(|error| format!("GotFocus handler: {error}"))?;

        let mut lost_focus_token = Default::default();
        controller.add_LostFocus(
            &FocusChangedEventHandler::create(Box::new(move |_sender, _args| {
                if focus_state.load(Ordering::Relaxed) == tab_id {
                    focus_state.store(0, Ordering::Relaxed);
                }
                Ok(())
            })),
            &mut lost_focus_token,
        ).map_err(|error| format!("LostFocus handler: {error}"))?;
    }
    Ok(())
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
            &NavigationCompletedEventHandler::create(Box::new(move |_s, args| {
                use webview2_com::Microsoft::Web::WebView2::Win32::{
                    COREWEBVIEW2_WEB_ERROR_STATUS_UNKNOWN, COREWEBVIEW2_WEB_ERROR_STATUS_OPERATION_CANCELED,
                };
                let error = args.and_then(|args| {
                    let mut success = windows::core::BOOL(0);
                    if args.IsSuccess(&mut success).is_err() || success.as_bool() {
                        return None;
                    }
                    let mut status = COREWEBVIEW2_WEB_ERROR_STATUS_UNKNOWN;
                    if args.WebErrorStatus(&mut status).is_err()
                        || status == COREWEBVIEW2_WEB_ERROR_STATUS_OPERATION_CANCELED {
                        return None;
                    }
                    Some(navigation_error(status))
                });
                if let Some(ref reason) = error {
                    eprintln!("[browser-pane] navigation failed for pane {nav_pane}, tab {id}: {reason}");
                }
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
                let succeeded = error.is_none();
                let _ = nav_app.emit(
                    NAVIGATED_EVENT,
                    serde_json::json!({ "paneId": nav_pane, "tabId": id, "navigationError": error }),
                );
                if succeeded { remember_browser_tabs(&nav_app, &nav_pane); }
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
    let mouse_layout = HOST.with(|cell| {
        let registry = cell.borrow();
        let Some(host) = registry.windows.get(window_label) else {
            return Ok(Vec::new());
        };
        let mut mouse_layout = Vec::with_capacity(host.panes.len());
        unsafe {
            for pane in host.panes.values() {
                let b = &pane.bounds;
                mouse_layout.push((pane.mouse_window.hwnd(), b.clone(),
                    pane.active.is_some() && !pane.hidden && !pane.background));
                for tab in &pane.tabs {
                    let active = Some(tab.id) == pane.active;
                    let visible = active && !pane.hidden;
                    tab.visual
                        .SetOffsetX2(b.x as f32)
                        .map_err(|e| format!("offset x: {e}"))?;
                    tab.visual
                        .SetOffsetY2(b.y as f32)
                        .map_err(|e| format!("offset y: {e}"))?;
                    // Native popups anchor to controller bounds in parent-window coordinates.
                    tab.controller
                        .SetBounds(RECT {
                            left: b.x as i32,
                            top: b.y as i32,
                            right: (b.x + b.width) as i32,
                            bottom: (b.y + b.height) as i32,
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
        Ok::<_, String>(mouse_layout)
    })?;
    for (hwnd, bounds, visible) in mouse_layout {
        native_mouse::place(hwnd, &bounds, visible)?;
    }
    Ok(())
}

fn teardown_pane(pane_id: &str) {
    if let Err(error) = release_all_tab_input(pane_id) {
        eprintln!("[browser-pane] input release during teardown for {pane_id}: {error}");
    }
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
        // Last pane left this HWND. Release the DirectComposition target and
        // WebView2 environment NOW, before Tauri may destroy the native window.
        // Otherwise the same window label later reuses a dead parent HWND.
        if host.panes.is_empty() && window_label != "main" {
            registry.windows.remove(&window_label);
        }
    });
}

#[tauri::command]
pub async fn browser_pane_set_transfer_target(
    app: AppHandle,
    pane_id: String,
    window_label: String,
) -> CommandResult<()> {
    if window_label.trim().is_empty() {
        return Err(err("browser transfer needs a destination window".to_string()));
    }
    on_ui(&app, move |_| {
        HOST.with(|cell| {
            cell.borrow_mut().transfer_targets.insert(pane_id, window_label);
        });
        Ok(())
    })
    .map_err(err)
}

/// Called on the Tauri UI thread before its native HWND is destroyed. A
/// WebView2 composition controller must be closed while the parent HWND still
/// exists; React cleanup from a closing webview runs too late to guarantee it.
/// A Browser already rehosted in another window is never touched.
pub(crate) fn close_window_host(window_label: &str) {
    let pane_ids = HOST.with(|cell| {
        let registry = cell.borrow();
        registry.pane_windows.iter()
            .filter(|(_, label)| label.as_str() == window_label)
            .map(|(pane, _)| pane.clone())
            .collect::<Vec<_>>()
    });
    for pane_id in pane_ids {
        teardown_pane(&pane_id);
    }
    // No pane may remain associated with this window. Retire an empty host
    // too, so a future window with the same Tauri label gets a fresh HWND.
    HOST.with(|cell| {
        let mut registry = cell.borrow_mut();
        registry.windows.remove(window_label);
        registry.transfer_targets.retain(|_, target| target != window_label);
    });
}

/// Last-resort cleanup after destruction, when calling Controller::Close would
/// itself target a dead HWND. CloseRequested is the normal, safe path.
pub(crate) fn forget_destroyed_window(window_label: &str) {
    HOST.with(|cell| {
        let mut registry = cell.borrow_mut();
        registry.pane_windows.retain(|_, label| label != window_label);
        registry.windows.remove(window_label);
        registry.transfer_targets.retain(|_, target| target != window_label);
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
                background: false,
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
                background: false,
            };
        };
        PaneState {
            open: true,
            tabs: tab_infos(pane),
            active_id: pane.active,
            hidden: pane.hidden,
            background: pane.background,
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

fn remember_browser_tabs(app: &AppHandle, pane_id: &str) {
    let Some(paths) = app.try_state::<crate::paths::CodeDwellerPaths>() else { return };
    let tabs = snapshot(pane_id).tabs;
    let state = history::SavedTabs {
        active_index: tabs.iter().position(|tab| tab.active),
        tabs: tabs.into_iter().map(|tab| tab.url).collect(),
    };
    if let Err(error) = history::save(&paths, pane_id, &state) {
        eprintln!("[browser-pane] save tabs for {pane_id}: {error}");
    }
}

fn load_remembered_browser_tabs(app: &AppHandle, pane_id: &str) -> Option<history::SavedTabs> {
    app.try_state::<crate::paths::CodeDwellerPaths>()
        .and_then(|paths| match history::load(&paths, pane_id) {
            Ok(state) => state,
            Err(error) => { eprintln!("[browser-pane] restore tabs for {pane_id}: {error}"); None }
        })
}

fn restore_browser_tabs(app: &AppHandle, pane_id: &str, fallback_url: &str, remembered: Option<history::SavedTabs>) -> Result<(), String> {
    let mut selected = None;
    let mut restored = 0;
    if let Some(state) = remembered {
        for (index, url) in state.tabs.iter().enumerate() {
            let Ok(parsed) = url.parse::<tauri::Url>() else { continue };
            if !trust::navigation_allowed(app, &parsed) { continue; }
            let id = create_tab(app, pane_id, url)?;
            if state.active_index == Some(index) { selected = Some(id); }
            restored += 1;
        }
    }
    if restored == 0 { create_tab(app, pane_id, fallback_url)?; }
    if let Some(id) = selected { select_tab(pane_id, id)?; }
    Ok(())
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
    // Legacy screenshot fallback can scan logs. Never do disk reconstruction
    // on the native COM UI thread.
    let remembered = load_remembered_browser_tabs(&app, &pane_id);
    on_ui(&app, move |app| {
        ensure_host(app, &pane_id, &window_label, &bounds)?;
        with_pane_mut(&pane_id, |pane| { pane.background = false; Ok(()) })?;
        let empty = with_pane(&pane_id, |pane| Ok(pane.tabs.is_empty()))?;
        if empty {
            restore_browser_tabs(app, &pane_id, &start, remembered)?;
        }
        Ok(snapshot(&pane_id))
    })
    .map_err(err)
}

/// Browser agents run against an offscreen, compositing WebView2 hosted in the
/// existing app HWND. No React Browser panel is created and no tab is opened
/// in the workstation. The controller stays visible to the compositor, not
/// to the user, which is required by CapturePreview.
pub(crate) fn ensure_background_pane(app: &AppHandle, pane_id: &str) -> Result<(), String> {
    let bounds = browser_viewport_for_owner(app, pane_id).offscreen_bounds();
    let remembered = load_remembered_browser_tabs(app, pane_id);
    let pane_id = pane_id.to_string();
    on_ui(app, move |app| {
        // A user-visible Browser already showing this owner is authoritative:
        // never move it while a tool is running.
        if with_pane(&pane_id, |pane| Ok(!pane.hidden)).unwrap_or(false) {
            return Ok(());
        }
        ensure_host(app, &pane_id, "main", &bounds)?;
        if with_pane(&pane_id, |pane| Ok(pane.tabs.is_empty()))? {
            restore_browser_tabs(app, &pane_id, "about:blank", remembered)?;
        }
        with_pane_mut(&pane_id, |pane| {
            pane.bounds = bounds;
            pane.hidden = false;
            pane.background = true;
            Ok(())
        })?;
        apply_layout(app, "main")
    })
}

pub(crate) fn park_background_pane(app: &AppHandle, pane_id: &str) {
    let pane_id = pane_id.to_string();
    let app_for_callback = app.clone();
    let _ = app.run_on_main_thread(move || {
        // A newer call may have started while this idle callback was queued.
        if activity::is_busy(&pane_id) { return; }
        let is_background = with_pane(&pane_id, |pane| Ok(pane.background)).unwrap_or(false);
        if !is_background { return; }
        let _ = with_pane_mut(&pane_id, |pane| { pane.hidden = true; Ok(()) });
        if let Ok(window_label) = pane_window_label(&pane_id) {
            let _ = apply_layout(&app_for_callback, &window_label);
        }
    });
}

/// Revoke a deleted owner's native browser without touching any other pane.
pub(crate) fn close_owner_pane(app: &AppHandle, pane_id: &str) -> Result<(), String> {
    let pane_id = pane_id.to_string();
    if let Ok(mut settings) = viewport_settings().lock() {
        settings.per_session.remove(&pane_id);
    }
    if let Some(paths) = app.try_state::<crate::paths::CodeDwellerPaths>() {
        history::forget(&paths, &pane_id)?;
    }
    // pulse_delete is a synchronous Tauri command and can execute on the main
    // thread. Never block that thread waiting for another main-thread callback.
    app.run_on_main_thread(move || {
        teardown_pane(&pane_id);
        HOST.with(|cell| { cell.borrow_mut().transfer_targets.remove(&pane_id); });
    })
    .map_err(|error| format!("queue owner browser cleanup: {error}"))
}

#[tauri::command]
pub async fn browser_pane_set_bounds(
    app: AppHandle,
    pane_id: String,
    bounds: Bounds,
    window_label: Option<String>,
) -> CommandResult<()> {
    on_ui(&app, move |app| {
        if let Some(expected) = window_label.as_deref() {
            if pane_window_label(&pane_id).as_deref() != Ok(expected) {
                // A queued RAF from the old pane must not resize the newly
                // rehosted native browser during a Detach/Dock handoff.
                return Ok(());
            }
        }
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
        remember_browser_tabs(app, &pane_id);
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
        remember_browser_tabs(app, &pane_id);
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
        release_tab_input(&pane_id, id)?;
        let removed = with_pane_mut(&pane_id, |pane| {
            let removed = pane
                .tabs
                .iter()
                .position(|tab| tab.id == id)
                .map(|index| pane.tabs.remove(index));
            if pane.active == Some(id) {
                pane.active = pane.tabs.last().map(|tab| tab.id);
                pane.focus_state.store(0, Ordering::Relaxed);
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
        remember_browser_tabs(app, &pane_id);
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

/// Send one mapped input event to a cloned WebView2 controller. No HOST
/// RefCell borrow may be held while COM calls can synchronously re-enter.
fn send_mouse_input(
    controller: &ICoreWebView2Controller,
    input: input::MouseInputArgs,
    context: &str,
) -> Result<(), String> {
    let composition: ICoreWebView2CompositionController = controller
        .cast()
        .map_err(|e| format!("composition cast: {e}"))?;
    // SAFETY: all controllers are called on WebView2's UI thread.
    unsafe {
        composition
            .SendMouseInput(
                COREWEBVIEW2_MOUSE_EVENT_KIND(input.event),
                webview2_com::Microsoft::Web::WebView2::Win32::COREWEBVIEW2_MOUSE_EVENT_VIRTUAL_KEYS(input.keys as i32),
                input.data,
                input.point,
            )
            .map_err(|e| format!("SendMouseInput ({context}): {e}"))
    }
}

/// Synthesize releases from a detached state snapshot. Callers clone the
/// controller/state under HOST, then release this borrow before this function.
fn release_mouse_state(
    controller: &ICoreWebView2Controller,
    state: &mut input::MouseState,
) -> Result<(), String> {
    let mut remaining = state.buttons;
    for bit in [16, 8, 4, 2, 1] {
        if remaining & bit == 0 { continue; }
        remaining &= !bit;
        let kind = input::up_kind(bit).ok_or_else(|| format!("unknown held mouse button mask: {bit}"))?;
        let point = input::neutral_release_point();
        let args = input::mouse_event_args(kind, point.x, point.y, 0, remaining, 0, false)?
            .ok_or_else(|| format!("missing release event for {kind}"))?;
        send_mouse_input(controller, args, kind)?;
    }
    state.clear();
    Ok(())
}

fn release_tab_input(pane_id: &str, tab_id: u32) -> Result<(), String> {
    let snapshot = with_pane(pane_id, |pane| {
        let Some(state) = pane.mouse_input.get(&tab_id).cloned() else { return Ok(None) };
        let tab = pane.tabs.iter().find(|tab| tab.id == tab_id).ok_or("no such tab")?;
        Ok(Some((tab.controller.clone(), state)))
    })?;
    let Some((controller, mut state)) = snapshot else { return Ok(()) };
    release_mouse_state(&controller, &mut state)?;
    let capture = with_pane_mut(pane_id, |pane| {
        pane.mouse_input.remove(&tab_id);
        if pane.focus_state.load(Ordering::Relaxed) == tab_id {
            pane.focus_state.store(0, Ordering::Relaxed);
        }
        Ok((pane.active == Some(tab_id)).then(|| pane.mouse_window.hwnd()))
    })?;
    if let Some(hwnd) = capture { native_mouse::release_capture(hwnd); }
    Ok(())
}

fn release_all_tab_input(pane_id: &str) -> Result<(), String> {
    let mut snapshots = with_pane(pane_id, |pane| {
        let mut snapshots = Vec::new();
        for (tab_id, state) in &pane.mouse_input {
            if let Some(tab) = pane.tabs.iter().find(|tab| tab.id == *tab_id) {
                snapshots.push((*tab_id, tab.controller.clone(), state.clone()));
            }
        }
        Ok(snapshots)
    })?;
    for (_, controller, state) in &mut snapshots {
        release_mouse_state(controller, state)?;
    }
    let hwnd = with_pane_mut(pane_id, |pane| {
        for (tab_id, _, _) in &snapshots { pane.mouse_input.remove(tab_id); }
        pane.focus_state.store(0, Ordering::Relaxed);
        Ok(pane.mouse_window.hwnd())
    })?;
    native_mouse::release_capture(hwnd);
    Ok(())
}

#[tauri::command]
pub async fn browser_pane_mouse(
    app: AppHandle,
    pane_id: String,
    kind: String,
    x: i32,
    y: i32,
    wheel: i32,
    buttons: u32,
    tab_id: Option<u32>,
    modifiers: Option<u32>,
) -> CommandResult<()> {
    on_ui(&app, move |_| dispatch_mouse(&pane_id, &kind, x, y, wheel, buttons, tab_id, modifiers.unwrap_or(0)))
        .map_err(err)
}

fn dispatch_mouse(
    pane_id: &str, kind: &str, x: i32, y: i32, wheel: i32, buttons: u32,
    tab_id: Option<u32>, modifiers: u32,
) -> Result<(), String> {
    // Snapshot everything while borrowing HOST, then release the borrow
    // before focus/input calls; COM callbacks can re-enter the registry.
    let snapshot = with_pane(pane_id, |pane| {
        input::update_button_mask(kind, 0, buttons)?;
        let Some(active) = pane.active else { return Ok(None) };
        let target = tab_id.unwrap_or(active);
        if kind != "cancel" && pane.hidden { return Ok(None) }
        if kind != "cancel" && target != active {
            return Err(format!("stale browser mouse input for tab {target}; active tab is {active}"));
        }
        let tab = pane.tabs.iter().find(|tab| tab.id == target)
            .ok_or_else(|| format!("no such browser input tab: {target}"))?;
        let state = pane.mouse_input.get(&target).cloned().unwrap_or_default();
        Ok(Some((target, active, tab.controller.clone(), state, pane.focus_state.load(Ordering::Relaxed) == target)))
    })?;
    let Some((target, active, controller, mut state, already_focused)) = snapshot else {
        return Ok(());
    };

    if kind == "cancel" {
        release_mouse_state(&controller, &mut state)?;
        return with_pane_mut(pane_id, |pane| {
            pane.mouse_input.remove(&target);
            Ok(())
        });
    }

    let next_buttons = input::update_button_mask(kind, state.buttons, buttons)?;
    let double_click = if let Some((button, true)) = input::button_transition(kind) {
        use windows::Win32::UI::Input::KeyboardAndMouse::GetDoubleClickTime;
        use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXDOUBLECLK, SM_CYDOUBLECLK};
        // Respect the user's Windows double-click interval and hitbox.
        let (interval, width, height) = unsafe {
            (
                std::time::Duration::from_millis(u64::from(GetDoubleClickTime())),
                GetSystemMetrics(SM_CXDOUBLECLK),
                GetSystemMetrics(SM_CYDOUBLECLK),
            )
        };
        state.register_down(button, x, y, std::time::Instant::now(), interval, width, height)
    } else {
        false
    };
    state.buttons = next_buttons;

    // Focus and down are one UI-thread operation against this exact tab.
    // Skip refocus churn so an open guest popup retains focus across clicks.
    if input::is_button_down(kind) && !already_focused {
        use webview2_com::Microsoft::Web::WebView2::Win32::COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC;
        // SAFETY: UI thread; COM object was cloned out of HOST.
        unsafe {
            controller
                .MoveFocus(COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC)
                .map_err(|e| format!("MoveFocus before mouse down: {e}"))?;
        }
        with_pane_mut(pane_id, |pane| {
            if pane.active == Some(target) { pane.focus_state.store(target, Ordering::Relaxed); }
            Ok(())
        })?;
    }
    let args = input::mouse_event_args(
        kind, x, y, wheel, next_buttons, modifiers, double_click,
    )?.ok_or_else(|| format!("no WebView2 event for {kind}"))?;
    send_mouse_input(&controller, args, &format!("{kind}, pane={pane_id}, tab={target}"))?;
    with_pane_mut(pane_id, |pane| {
        if pane.active != Some(active) || pane.active != Some(target) {
            return Err(format!("browser tab changed during {kind} dispatch"));
        }
        pane.mouse_input.insert(target, state);
        Ok(())
    })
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
        let target = with_pane(&pane_id, |pane| {
            let Some(active) = pane.active else { return Ok(None) };
            let Some(tab) = pane.tabs.iter().find(|tab| tab.id == active) else { return Ok(None) };
            Ok(Some((active, tab.controller.clone(), pane.focus_state.load(Ordering::Relaxed) == active)))
        })?;
        let Some((active, controller, already_focused)) = target else { return Ok(()) };
        if focused && !already_focused {
            // SAFETY: UI thread; controller is detached from HOST borrow.
            unsafe {
                controller
                    .MoveFocus(COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC)
                    .map_err(|e| format!("MoveFocus: {e}"))?;
            }
        }
        with_pane_mut(&pane_id, |pane| {
            if pane.active == Some(active) {
                pane.focus_state.store(if focused { active } else { 0 }, Ordering::Relaxed);
            }
            Ok(())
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

/// CDP capture is independent of WebView2 CapturePreview's visible-composition
/// completion callback. Use it for agents' offscreen browser screenshots so a
/// minimized main window or non-visible Browser panel cannot stall capture.
pub(crate) fn capture_background_frame(
    app: &AppHandle,
    pane_id: &str,
) -> Result<crate::paintings_capture::CapturedFrame, String> {
    use base64::Engine as _;
    let pane = pane_id.to_string();
    let response = on_ui(app, move |_| {
        devtools_method_blocking(&pane, "Page.captureScreenshot", &serde_json::json!({
            "format": "png", "fromSurface": false, "captureBeyondViewport": false,
        }))
    })?;
    let encoded = response.get("data").and_then(serde_json::Value::as_str)
        .ok_or("Page.captureScreenshot did not return PNG data")?;
    let png = base64::engine::general_purpose::STANDARD.decode(encoded)
        .map_err(|error| format!("Page.captureScreenshot invalid PNG base64: {error}"))?;
    let (width, height) = crate::paintings_capture::png_dimensions(&png)?;
    Ok(crate::paintings_capture::CapturedFrame {
        png_base64: encoded.to_string(),
        physical_width: width,
        physical_height: height,
        device_pixel_ratio: 1.0,
        captured_at: chrono::Utc::now().to_rfc3339(),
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
    window_label: Option<String>,
) -> CommandResult<()> {
    on_ui(&app, move |app| {
        if let Some(expected) = window_label.as_deref() {
            if pane_window_label(&pane_id).as_deref() != Ok(expected) {
                // The prior React surface unmounted after the native pane
                // migrated to another Tauri window. Its late hide must not
                // make the new owner's browser disappear.
                return Ok(());
            }
        }
        if !visible {
            release_all_tab_input(&pane_id)?;
        }
        with_pane_mut(&pane_id, |pane| {
            pane.hidden = !visible;
            if !visible { pane.focus_state.store(0, Ordering::Relaxed); }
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
        HOST.with(|cell| {
            cell.borrow_mut().transfer_targets.remove(&pane_id);
        });
        Ok(())
    })
    .map_err(err)
}

#[cfg(test)]
mod viewport_tests {
    use super::*;

    #[test]
    fn validated_viewport_is_physical_and_background_only() {
        let size = ViewportSize::checked(790, 806).unwrap();
        assert_eq!(size.offscreen_bounds().width, 790.0);
        assert_eq!(size.offscreen_bounds().height, 806.0);
        assert_eq!(size.offscreen_bounds().x, -16_384.0);
        assert!(ViewportSize::checked(319, 800).is_err());
        assert!(ViewportSize::checked(1280, 239).is_err());
        assert!(ViewportSize::checked(3841, 800).is_err());
        assert!(ViewportSize::checked(1280, 2161).is_err());
    }

    #[test]
    fn session_overrides_do_not_rewrite_the_shared_default() {
        let mut settings = ViewportSettings::default();
        settings.default = Some(ViewportSize::checked(790, 806).unwrap());
        settings.per_session.insert("pulse-1".into(), ViewportSize::checked(1920, 1080).unwrap());
        assert_eq!(settings.default.unwrap().width, 790);
        assert_eq!(settings.per_session.get("pulse-1").unwrap().width, 1920);
        assert!(settings.per_session.get("pulse-2").is_none());
    }
}
