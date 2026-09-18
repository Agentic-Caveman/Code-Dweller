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

struct Host {
    window_label: String,
    dcomp: IDCompositionDevice,
    #[allow(dead_code)]
    target: windows::Win32::Graphics::DirectComposition::IDCompositionTarget,
    #[allow(dead_code)]
    root: IDCompositionVisual,
    env: ICoreWebView2Environment3,
    hwnd: HWND,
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
    /// Hidden while the Browser tab is not on screen. The pages stay alive —
    /// switching viewport tabs must not lose what you were browsing.
    hidden: bool,
}

thread_local! {
    static HOST: RefCell<Option<Host>> = const { RefCell::new(None) };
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
pub(crate) fn active_core() -> Result<ICoreWebView2, String> {
    HOST.with(|cell| {
        let borrow = cell.borrow();
        let host = borrow.as_ref().ok_or("browser pane not open")?;
        let active = host.active.ok_or("no active tab")?;
        let tab = host.tabs.iter().find(|t| t.id == active).ok_or("no tab")?;
        Ok(tab.core.clone())
    })
}

/// Run `work` against the active tab's webview with no borrow held.
pub(crate) fn with_active_tab<T, F>(work: F) -> Result<T, String>
where
    F: FnOnce(&ICoreWebView2) -> Result<T, String>,
{
    let core = active_core()?;
    work(&core)
}

/// Run a script in the active tab and wait for its JSON result.
pub(crate) fn execute_script_blocking(script: &str) -> Result<String, String> {
    use webview2_com::ExecuteScriptCompletedHandler;
    let text = HSTRING::from(script);
    let (tx, rx) = mpsc::channel();
    with_active_tab(|core| {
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

fn ensure_host(app: &AppHandle, window_label: &str, bounds: &Bounds) -> Result<(), String> {
    let rebuild = HOST.with(|cell| {
        cell.borrow()
            .as_ref()
            .map(|host| host.window_label != window_label)
            .unwrap_or(true)
    });
    if !rebuild {
        HOST.with(|cell| {
            if let Some(host) = cell.borrow_mut().as_mut() {
                host.bounds = bounds.clone();
            }
        });
        return apply_layout(app);
    }
    teardown();

    let window = app
        .get_window(window_label)
        .ok_or_else(|| format!("window {window_label} missing"))?;
    let hwnd = window.hwnd().map_err(|e| format!("hwnd: {e}"))?;

    // The composition visual renders BELOW the wry webview, so that webview's
    // own surface has to be genuinely transparent or it simply covers the
    // browser. A transparent *page* is not enough — WebView2 composites its
    // DefaultBackgroundColor underneath the document, and that is opaque unless
    // set otherwise.
    if let Some(webview_window) = app.get_webview_window(window_label) {
        let _ = webview_window.with_webview(|platform| {
            // SAFETY: UI thread; controller is owned by this webview.
            unsafe {
                use webview2_com::Microsoft::Web::WebView2::Win32::{
                    ICoreWebView2Controller2, COREWEBVIEW2_COLOR,
                };
                if let Ok(controller2) = platform
                    .controller()
                    .cast::<ICoreWebView2Controller2>()
                {
                    let clear = COREWEBVIEW2_COLOR { A: 0, R: 0, G: 0, B: 0 };
                    match controller2.SetDefaultBackgroundColor(clear) {
                        Ok(()) => eprintln!("[browser-pane] webview background cleared"),
                        Err(error) => {
                            eprintln!("[browser-pane] clear background failed: {error}")
                        }
                    }
                } else {
                    eprintln!("[browser-pane] ICoreWebView2Controller2 unavailable");
                }
            }
        });
    }

    // SAFETY: on the UI thread that owns the window; all pointers come from the
    // APIs producing them.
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

        // topmost = true. Composing *beneath* the wry webview never presents on
        // a Tauri window: tao implements transparency with
        // DwmEnableBlurBehindWindow and leaves the window's redirection surface
        // in place, so anything below it never reaches the screen. Above works,
        // at the cost of DOM never covering the pane — which this layout does
        // not need, and the few full-screen overlays hide the pane instead.
        let topmost = true;
        let target = match dcomp.CreateTargetForHwnd(hwnd, topmost) {
            Ok(target) => target,
            Err(error) => {
                eprintln!("[browser-pane] CreateTargetForHwnd HRESULT {:?}", error.code());
                return Err(format!("target: {error}"));
            }
        };
        eprintln!("[browser-pane] target created (topmost={topmost}) hwnd={:?}", hwnd.0);
        let root = dcomp.CreateVisual().map_err(|e| format!("visual: {e}"))?;
        target.SetRoot(&root).map_err(|e| format!("SetRoot: {e}"))?;

        let env = create_environment(app)?;

        HOST.with(|cell| {
            *cell.borrow_mut() = Some(Host {
                window_label: window_label.to_string(),
                dcomp,
                target,
                root,
                env,
                hwnd,
                tabs: Vec::new(),
                active: None,
                bounds: bounds.clone(),
                next_id: 0,
                generation: 0,
                picker_active: false,
                ink_active: false,
                // Opening is asynchronous: the workspace tab may lose selection
                // before it completes. Present only after the frontend confirms
                // that the tab is still active and no overlay suppresses it.
                hidden: true,
            });
        });
    }
    Ok(())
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
                let _ = tx.send(result.and(env.ok_or_else(windows::core::Error::from_win32)));
                Ok(())
            })),
        )
        .map_err(|e| format!("env: {e}"))?;
    }
    let env = pump_until(&rx)?.map_err(|e| format!("env: {e}"))?;
    env.cast().map_err(|e| format!("env3: {e}"))
}

fn create_tab(app: &AppHandle, url: &str) -> Result<u32, String> {
    use webview2_com::CreateCoreWebView2CompositionControllerCompletedHandler;

    let (env, dcomp, _root, hwnd, id) = HOST.with(|cell| {
        let mut borrow = cell.borrow_mut();
        let host = borrow.as_mut().ok_or("browser pane not open")?;
        host.next_id += 1;
        Ok::<_, String>((
            host.env.clone(),
            host.dcomp.clone(),
            host.root.clone(),
            host.hwnd,
            host.next_id,
        ))
    })?;

    // SAFETY: UI thread; handler fires on this thread's message loop.
    let (composition, visual) = unsafe {
        let visual = dcomp.CreateVisual().map_err(|e| format!("visual: {e}"))?;

        let (tx, rx) = mpsc::channel();
        env.CreateCoreWebView2CompositionController(
            hwnd,
            &CreateCoreWebView2CompositionControllerCompletedHandler::create(Box::new(
                move |result, controller| {
                    let _ = tx
                        .send(result.and(controller.ok_or_else(windows::core::Error::from_win32)));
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
    // SAFETY: UI thread.
    let core = unsafe {
        controller
            .CoreWebView2()
            .map_err(|e| format!("CoreWebView2: {e}"))?
    };

    // WebView2 places its own context menu from the controller's bounds, which
    // in composition hosting sit at the window origin rather than where the
    // pane is — the menu landed in the middle of the app. The pane supplies its
    // own menu instead, so the built-in one is turned off.
    // SAFETY: UI thread; settings belong to this webview.
    unsafe {
        if let Ok(settings) = core.Settings() {
            let _ = settings.SetAreDefaultContextMenusEnabled(false);
            // The link-target strip is drawn at the bottom-left of the same
            // bounds, so it appeared on the far side of the app rather than in
            // the pane. Off until the pane draws its own.
            let _ = settings.SetIsStatusBarEnabled(false);
        }
    }

    wire_navigation_events(app, &core, id)?;
    picker::attach_bus(app, &core)?;

    HOST.with(|cell| {
        if let Some(host) = cell.borrow_mut().as_mut() {
            host.tabs.push(Tab {
                id,
                visual,
                controller,
                core: core.clone(),
            });
            host.active = Some(id);
        }
    });

    navigate_tab(id, url)?;
    apply_layout(app)?;
    Ok(id)
}

fn wire_navigation_events(app: &AppHandle, core: &ICoreWebView2, id: u32) -> Result<(), String> {
    use webview2_com::{
        DocumentTitleChangedEventHandler, NavigationCompletedEventHandler,
        NavigationStartingEventHandler, NewWindowRequestedEventHandler,
    };

    let nav_app = app.clone();
    let title_app = app.clone();
    let guard_app = app.clone();
    let popup_app = app.clone();
    // SAFETY: UI thread; handlers fire on the same thread.
    unsafe {
        // The trust boundary. Every navigation passes here — typed, redirect,
        // link click, script — so nothing reaches a local execution context.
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

        // Popups cross the same boundary as top-level navigation.
        let mut popup_token = Default::default();
        core.add_NewWindowRequested(
            &NewWindowRequestedEventHandler::create(Box::new(move |_s, args| {
                let Some(args) = args else { return Ok(()) };
                let mut raw = windows::core::PWSTR::null();
                let allowed = if args.Uri(&mut raw).is_ok() {
                    let uri = webview2_com::take_pwstr(raw);
                    uri.parse::<tauri::Url>()
                        .map(|url| trust::navigation_allowed(&popup_app, &url))
                        .unwrap_or(false)
                } else {
                    false
                };
                let _ = args.SetHandled(!allowed);
                Ok(())
            })),
            &mut popup_token,
        )
        .map_err(|e| format!("popup guard: {e}"))?;

        let mut token = Default::default();
        core.add_NavigationCompleted(
            &NavigationCompletedEventHandler::create(Box::new(move |_s, _a| {
                HOST.with(|cell| {
                    if let Some(host) = cell.borrow_mut().as_mut() {
                        host.generation = host.generation.saturating_add(1);
                        // A new document invalidates any armed picker.
                        host.picker_active = false;
                    }
                });
                let _ = nav_app.emit(NAVIGATED_EVENT, id);
                Ok(())
            })),
            &mut token,
        )
        .map_err(|e| format!("nav event: {e}"))?;

        let mut title_token = Default::default();
        core.add_DocumentTitleChanged(
            &DocumentTitleChangedEventHandler::create(Box::new(move |_s, _a| {
                let _ = title_app.emit(NAVIGATED_EVENT, id);
                Ok(())
            })),
            &mut title_token,
        )
        .map_err(|e| format!("title event: {e}"))?;
    }
    Ok(())
}

fn navigate_tab(id: u32, url: &str) -> Result<(), String> {
    let target = HSTRING::from(url);
    HOST.with(|cell| {
        let borrow = cell.borrow();
        let host = borrow.as_ref().ok_or("browser pane not open")?;
        let tab = host.tabs.iter().find(|t| t.id == id).ok_or("no such tab")?;
        // SAFETY: UI thread.
        unsafe {
            tab.core
                .Navigate(PCWSTR(target.as_ptr()))
                .map_err(|e| format!("navigate: {e}"))
        }
    })
}

/// Position every tab's visual and size the active controller; hide the rest.
fn apply_layout(app: &AppHandle) -> Result<(), String> {
    let _ = app;
    HOST.with(|cell| {
        let borrow = cell.borrow();
        let Some(host) = borrow.as_ref() else {
            return Ok(());
        };
        let b = &host.bounds;
        // SAFETY: UI thread.
        unsafe {
            if host.hidden {
                // Hiding the controller stops the webview rendering but leaves
                // its last surface composited, which is the black rectangle
                // left behind after the panel closes. The visual has to come
                // off the target as well.
                host.target
                    .SetRoot(None)
                    .map_err(|e| format!("SetRoot(none): {e}"))?;
            }
            for tab in &host.tabs {
                let active = Some(tab.id) == host.active;
                if active && !host.hidden {
                    // A composition target renders exactly one root; the active
                    // tab's visual is it. Nesting under a shared parent did not
                    // render at all.
                    host.target
                        .SetRoot(&tab.visual)
                        .map_err(|e| format!("SetRoot: {e}"))?;
                }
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
                    .SetIsVisible(active && !host.hidden)
                    .map_err(|e| format!("visible: {e}"))?;
                // The panel has rounded corners; a composition visual is a
                // rectangle, so the page poked through them. Clip the visual to
                // the same shape. Only the bottom corners are visible in
                // practice — the pane's chrome covers the top — but all four are
                // set so the clip stays right if the layout changes.
                //
                // The `2`-suffixed setters are the scalar ones; the plain names
                // take an animation.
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
            host.dcomp.Commit().map_err(|e| format!("commit: {e}"))?;
        }
        Ok(())
    })
}

fn teardown() {
    HOST.with(|cell| {
        if let Some(host) = cell.borrow_mut().take() {
            // SAFETY: UI thread.
            unsafe {
                for tab in &host.tabs {
                    let _ = tab.controller.Close();
                }
                let _ = host.dcomp.Commit();
            }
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

fn snapshot() -> PaneState {
    HOST.with(|cell| {
        let borrow = cell.borrow();
        let Some(host) = borrow.as_ref() else {
            return PaneState {
                open: false,
                tabs: Vec::new(),
                active_id: None,
                hidden: true,
            };
        };
        let tabs = host
            .tabs
            .iter()
            .map(|tab| {
                // SAFETY: UI thread.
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
                    active: Some(tab.id) == host.active,
                }
            })
            .collect();
        PaneState {
            open: true,
            tabs,
            active_id: host.active,
            hidden: host.hidden,
        }
    })
}

// ---------------------------------------------------------------------------
// Commands
// ---------------------------------------------------------------------------

#[tauri::command]
pub async fn browser_pane_open(
    app: AppHandle,
    window_label: String,
    bounds: Bounds,
    url: Option<String>,
) -> CommandResult<PaneState> {
    let start = url.unwrap_or_else(|| "about:blank".to_string());
    on_ui(&app, move |app| {
        ensure_host(app, &window_label, &bounds)?;
        let empty = HOST.with(|c| c.borrow().as_ref().map(|h| h.tabs.is_empty()).unwrap_or(true));
        if empty {
            create_tab(app, &start)?;
        }
        Ok(snapshot())
    })
    .map_err(err)
}

#[tauri::command]
pub async fn browser_pane_set_bounds(app: AppHandle, bounds: Bounds) -> CommandResult<()> {
    on_ui(&app, move |app| {
        HOST.with(|cell| {
            if let Some(host) = cell.borrow_mut().as_mut() {
                host.bounds = bounds.clone();
            }
        });
        apply_layout(app)
    })
    .map_err(err)
}

#[tauri::command]
pub async fn browser_pane_state(app: AppHandle) -> CommandResult<PaneState> {
    on_ui(&app, |_| Ok(snapshot())).map_err(err)
}

#[tauri::command]
pub async fn browser_pane_navigate(
    app: AppHandle,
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
        navigate_tab(id, resolved.as_str())?;
        Ok(snapshot())
    })
    .map_err(err)
}

#[tauri::command]
pub async fn browser_pane_new_tab(app: AppHandle, url: Option<String>) -> CommandResult<PaneState> {
    let start = url.unwrap_or_else(|| "about:blank".to_string());
    on_ui(&app, move |app| {
        create_tab(app, &start)?;
        Ok(snapshot())
    })
    .map_err(err)
}

#[tauri::command]
pub async fn browser_pane_select_tab(app: AppHandle, id: u32) -> CommandResult<PaneState> {
    on_ui(&app, move |app| {
        HOST.with(|cell| {
            if let Some(host) = cell.borrow_mut().as_mut() {
                if host.tabs.iter().any(|t| t.id == id) {
                    host.active = Some(id);
                }
            }
        });
        apply_layout(app)?;
        Ok(snapshot())
    })
    .map_err(err)
}

#[tauri::command]
pub async fn browser_pane_close_tab(app: AppHandle, id: u32) -> CommandResult<PaneState> {
    on_ui(&app, move |app| {
        HOST.with(|cell| {
            if let Some(host) = cell.borrow_mut().as_mut() {
                if let Some(index) = host.tabs.iter().position(|t| t.id == id) {
                    let tab = host.tabs.remove(index);
                    // SAFETY: UI thread.
                    unsafe {
                        let _ = tab.controller.Close();
                    }
                    if host.active == Some(id) {
                        host.active = host.tabs.last().map(|t| t.id);
                    }
                }
            }
        });
        apply_layout(app)?;
        Ok(snapshot())
    })
    .map_err(err)
}

/// delta 0 reloads, -1 back, 1 forward.
#[tauri::command]
pub async fn browser_pane_history(app: AppHandle, id: u32, delta: i32) -> CommandResult<()> {
    on_ui(&app, move |_| {
        HOST.with(|cell| {
            let borrow = cell.borrow();
            let host = borrow.as_ref().ok_or("browser pane not open")?;
            let tab = host.tabs.iter().find(|t| t.id == id).ok_or("no such tab")?;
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
    kind: String,
    x: i32,
    y: i32,
    wheel: i32,
    buttons: u32,
) -> CommandResult<()> {
    on_ui(&app, move |_| {
        HOST.with(|cell| {
            let borrow = cell.borrow();
            let Some(host) = borrow.as_ref() else {
                return Ok(());
            };
            let Some(active) = host.active else {
                return Ok(());
            };
            let Some(tab) = host.tabs.iter().find(|t| t.id == active) else {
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
pub async fn browser_pane_focus(app: AppHandle, focused: bool) -> CommandResult<()> {
    use webview2_com::Microsoft::Web::WebView2::Win32::COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC;
    on_ui(&app, move |_| {
        HOST.with(|cell| {
            let borrow = cell.borrow();
            let Some(host) = borrow.as_ref() else {
                return Ok(());
            };
            let Some(active) = host.active else {
                return Ok(());
            };
            let Some(tab) = host.tabs.iter().find(|t| t.id == active) else {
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
pub async fn browser_pane_snapshot(app: AppHandle) -> CommandResult<serde_json::Value> {
    let (tx, rx) = std::sync::mpsc::channel();
    let script = HSTRING::from(format!(
        "(() => {{ try {{ return JSON.stringify({}); }} catch (e) {{ return '[]'; }} }})()",
        crate::browser_controller::SNAPSHOT_ELEMENTS_SCRIPT
    ));
    on_ui(&app, move |_| {
        HOST.with(|cell| {
            let borrow = cell.borrow();
            let host = borrow.as_ref().ok_or("browser pane not open")?;
            let active = host.active.ok_or("no active tab")?;
            let tab = host.tabs.iter().find(|t| t.id == active).ok_or("no tab")?;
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
) -> CommandResult<crate::paintings_capture::CapturedFrame> {
    capture_frame(&app).map_err(err)
}

/// The raster itself. Split out from the command because the in-page ink lane
/// needs it too — it commits by asking for a frame of the page with the marks
/// already drawn into it.
///
/// Must not be called from the UI thread: it hops there and pumps.
pub(crate) fn capture_frame(
    app: &AppHandle,
) -> Result<crate::paintings_capture::CapturedFrame, String> {
    use base64::Engine as _;
    use webview2_com::CapturePreviewCompletedHandler;
    use webview2_com::Microsoft::Web::WebView2::Win32::COREWEBVIEW2_CAPTURE_PREVIEW_IMAGE_FORMAT_PNG;
    use windows::Win32::System::Com::StructuredStorage::CreateStreamOnHGlobal;
    use windows::Win32::System::Com::{IStream, STREAM_SEEK_SET};

    let scale = on_ui(app, |app| {
        let label = HOST
            .with(|cell| cell.borrow().as_ref().map(|host| host.window_label.clone()))
            .ok_or("browser pane not open")?;
        app.get_window(&label)
            .ok_or("host window missing")?
            .scale_factor()
            .map_err(|error| format!("scale factor: {error}"))
    })
    ?;

    let (tx, rx) = mpsc::channel::<Result<Vec<u8>, String>>();
    on_ui(app, move |_| {
        with_active_tab(|core| {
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
    path: String,
    session_id: Option<String>,
) -> CommandResult<local_content::AuthorizedRoute> {
    let paths = app
        .try_state::<crate::paths::CodeDwellerPaths>()
        .ok_or_else(|| err("paths unavailable".to_string()))?
        .inner()
        .clone();
    let route = local_content::authorize(&app, &paths, &path, session_id.as_deref()).await?;
    let target = route.url.clone();
    on_ui(&app, move |_| {
        let id = HOST.with(|cell| {
            cell.borrow()
                .as_ref()
                .and_then(|host| host.active)
                .ok_or("no active tab")
        })?;
        navigate_tab(id, &target)
    })
    .map_err(err)?;
    Ok(route)
}

/// Hide or show the pane without discarding its tabs. Switching viewport tabs
/// uses this; closing the browser entirely is `browser_pane_close`.
#[tauri::command]
pub async fn browser_pane_set_visible(app: AppHandle, visible: bool) -> CommandResult<()> {
    on_ui(&app, move |app| {
        HOST.with(|cell| {
            if let Some(host) = cell.borrow_mut().as_mut() {
                host.hidden = !visible;
            }
        });
        apply_layout(app)
    })
    .map_err(err)
}

/// Read state out of the live page. The script is wrapped so a throw comes back
/// as a value — WebView2 discards exceptions otherwise.
#[tauri::command]
pub async fn browser_pane_eval(app: AppHandle, script: String) -> CommandResult<String> {
    on_ui(&app, move |_| {
        let wrapped = format!(
            "(() => {{ try {{ return String((() => {{ {script} }})()); }}              catch (e) {{ return 'ERR ' + String((e && e.message) || e); }} }})()"
        );
        execute_script_blocking(&wrapped)
    })
    .map_err(err)
}

#[tauri::command]
pub async fn browser_pane_close(app: AppHandle) -> CommandResult<()> {
    // Every local-content scope goes with the pane. A grant exists to open one
    // page; it has no reason to outlive the browser that asked for it.
    if let Some(state) = app.try_state::<local_content::LocalContentState>() {
        state.revoke_all();
    }
    on_ui(&app, |_| {
        teardown();
        Ok(())
    })
    .map_err(err)
}
