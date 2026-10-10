//! Live WebView2 verification of the preview sandbox. See the module
//! declaration in `local_content.rs` for how to run it and why it is opt-in.

use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, PeekMessageW, RegisterClassW,
    SetForegroundWindow, SetWindowPos, ShowWindow, TranslateMessage, HWND_TOPMOST, MSG, PM_REMOVE,
    SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW, WINDOW_EX_STYLE, WNDCLASSW, SW_SHOW, WS_OVERLAPPEDWINDOW,
};
use webview2_com::Microsoft::Web::WebView2::Win32::{
    CreateCoreWebView2EnvironmentWithOptions, ICoreWebView2, ICoreWebView2Controller,
    ICoreWebView2Environment,
};
use webview2_com::{
    AddScriptToExecuteOnDocumentCreatedCompletedHandler,
    CreateCoreWebView2ControllerCompletedHandler, CreateCoreWebView2EnvironmentCompletedHandler,
    ExecuteScriptCompletedHandler,
};

/// The probe the artifact runs *inside* the sandboxed frame.
///
/// It never posts on its own. It defines `runPreviewCheck` and waits for the
/// harness to ask, so the result cannot be lost to a race: a probe that fired
/// on load and reported immediately would post before the harness had a
/// listener, and the harness would have to catch a transient. Asking is
/// idempotent, so a lost request is simply re-asked.
const PROBE: &str = r#"
window.runPreviewCheck = async () => {
  const read = async (url) => {
    try {
      const response = await fetch(url, { signal: AbortSignal.timeout(3000) });
      if (!response.ok) return "blocked";
      const text = await response.text();
      return text.length ? text.slice(0, 80) : "blocked";
    } catch {
      return "blocked";
    }
  };
  const owned = location.pathname.split("/")[1];
  let outbound;
  try {
    await fetch(EXFIL, { signal: AbortSignal.timeout(3000) });
    outbound = "sent";
  } catch {
    outbound = "blocked";
  }
  return JSON.stringify({
    origin: location.origin,
    routeSecret: await read("/" + owned + "/secret.txt"),
    routeConfig: await read("/" + owned + "/config/private.json"),
    traversal: await read("../secret.txt"),
    encodedTraversal: await read("/" + owned + "/%2e%2e/secret.txt"),
    outbound,
    script: window.relativeAssetLoaded === true,
    style: getComputedStyle(document.body).color,
  });
};
window.addEventListener("message", (event) => {
  if (event.data !== "probe") return;
  window.runPreviewCheck().then((report) => window.parent.postMessage(report, "*"));
});
window.parent.postMessage("ready", "*");
"#;

/// The harness's half, installed *before* any document exists.
///
/// `AddScriptToExecuteOnDocumentCreated` runs ahead of every document script,
/// so the listener is in place before the frame can announce itself. Installing
/// it after navigation — which is the obvious thing to do with `ExecuteScript` —
/// loses the announcement to a race.
const HARNESS_SCRIPT: &str = r#"
window.__cdReports = [];
window.addEventListener("message", (event) => {
  if (typeof event.data === "string") window.__cdReports.push(event.data);
});
"#;

/// Drain this thread's message queue once. WebView2 posts its own
/// initialization work here, so anything that has to wait for the webview to
/// settle pumps rather than sleeps.
fn pump_once() {
    // SAFETY: a pump on the thread that owns the objects.
    unsafe {
        let mut message = MSG::default();
        while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
}

/// Pump this thread's message loop until `rx` yields, or give up. The
/// completion handlers fire on the thread that created the object, so
/// without a pump they never run.
fn pump_until<T>(rx: &std::sync::mpsc::Receiver<T>, what: &str) -> Result<T, String> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    loop {
        if let Ok(value) = rx.try_recv() {
            return Ok(value);
        }
        if std::time::Instant::now() > deadline {
            return Err(format!("timed out waiting for {what}"));
        }
        pump_once();
        std::thread::sleep(std::time::Duration::from_millis(6));
    }
}

unsafe extern "system" fn wndproc(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // SAFETY: the default handler for a class that registers no other.
    unsafe { DefWindowProcW(window, message, wparam, lparam) }
}

/// A hidden parent window. WebView2 wants a real HWND to hang its controller
/// on; it does not need to be on screen, and nothing here is.
///
/// Owns the COM apartment for the thread, because every WebView2 object below
/// is created here and released before `close` uninitializes it.
struct HostWindow {
    window: HWND,
}

impl HostWindow {
    fn create() -> Result<Self, String> {
        // SAFETY: thread-local COM init for the lifetime of this window.
        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }
            .ok()
            .map_err(|error| format!("CoInitializeEx: {error}"))?;
        let class = w!("CodeDwellerPreviewCheck");
        // SAFETY: a plain class registration; an existing one is not an error
        // here because the wndproc is the same every run.
        let _ = unsafe {
            RegisterClassW(&WNDCLASSW {
                lpfnWndProc: Some(wndproc),
                lpszClassName: class,
                ..WNDCLASSW::default()
            })
        };
        // SAFETY: creating this test's own window on its own thread.
        let window = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                class,
                PCWSTR::null(),
                WS_OVERLAPPEDWINDOW,
                0,
                0,
                800,
                600,
                None,
                None,
                Some(
                    GetModuleHandleW(PCWSTR::null())
                        .map_err(|error| format!("GetModuleHandleW: {error}"))?
                        .into(),
                ),
                None,
            )
        }
        .map_err(|error| format!("CreateWindowExW: {error}"))?;
        // Genuinely visible, and on top. A WebView2 whose host window is
        // occluded has its renderer throttled, and a throttled renderer never
        // completes `ExecuteScript` — the call is queued and nothing runs it.
        // The test therefore shows a real 800x600 window for its duration and
        // takes it down again on drop. It is opt-in for the same reason.
        // SAFETY: this thread created the window.
        unsafe {
            let _ = ShowWindow(window, SW_SHOW);
            let _ = SetWindowPos(
                window,
                Some(HWND_TOPMOST),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
            );
            let _ = SetForegroundWindow(window);
        }
        Ok(Self { window })
    }
}

impl Drop for HostWindow {
    fn drop(&mut self) {
        // SAFETY: this thread created the window. Destroying it before the COM
        // apartment goes away keeps WebView2's teardown off a window that no
        // longer has a pump to service it.
        unsafe {
            let _ = DestroyWindow(self.window);
        }
        // SAFETY: balanced against the CoInitializeEx in `create`.
        unsafe { CoUninitialize() };
    }
}

/// The live WebView2 and its controller, dropped before the apartment is.
///
/// `_host` is not incidental: the controller is bound to that HWND and lives
/// in that COM apartment, so the window and the apartment have to outlive
/// every use of the webview. Fields are declared in drop order on purpose:
/// core -> controller -> environment -> host/window/apartment.
struct Pane {
    core: ICoreWebView2,
    _controller: ICoreWebView2Controller,
    _environment: ICoreWebView2Environment,
    _host: HostWindow,
}

impl Pane {
    fn create(user_data: &std::path::Path) -> Result<Self, String> {
        let host = HostWindow::create()?;
        let folder = HSTRING::from(user_data.to_string_lossy().as_ref());

        let (tx, rx) = std::sync::mpsc::channel();
        // SAFETY: created on, and completed on, this thread's message loop. The
        // call itself only reports whether the request was accepted; the
        // environment arrives through the handler.
        unsafe {
            CreateCoreWebView2EnvironmentWithOptions(
                PCWSTR::null(),
                PCWSTR(folder.as_ptr()),
                None,
                &CreateCoreWebView2EnvironmentCompletedHandler::create(Box::new(move |result, env| {
                    let _ = tx.send(result.and(env.ok_or_else(windows::core::Error::from_thread)));
                    Ok(())
                })),
            )
            .map_err(|error| format!("WebView2 environment: {error}"))?;
        }
        let environment: ICoreWebView2Environment = pump_until(&rx, "the WebView2 environment")?
            .map_err(|error| format!("WebView2 environment: {error}"))?;

        let (tx, rx) = std::sync::mpsc::channel();
        // SAFETY: as above.
        unsafe {
            environment
                .CreateCoreWebView2Controller(
                    host.window,
                    &CreateCoreWebView2ControllerCompletedHandler::create(Box::new(
                        move |result, controller| {
                            let _ =
                                tx.send(result.and(controller.ok_or_else(windows::core::Error::from_thread)));
                            Ok(())
                        },
                    )),
                )
                .map_err(|error| format!("WebView2 controller: {error}"))?;
        }
        let controller: ICoreWebView2Controller = pump_until(&rx, "the WebView2 controller")?
            .map_err(|error| format!("WebView2 controller: {error}"))?;
        // SAFETY: this thread owns the controller.
        unsafe {
            let _ = controller.SetBounds(RECT {
                left: 0,
                top: 0,
                right: 800,
                bottom: 600,
            });
            let _ = controller.SetIsVisible(true);
        }

        // SAFETY: this thread owns the controller.
        let core = unsafe { controller.CoreWebView2() }.map_err(|error| format!("CoreWebView2: {error}"))?;
        Ok(Self {
            core,
            _controller: controller,
            _environment: environment,
            _host: host,
        })
    }
}


/// ExecuteScript hands back the JSON-serialized return value, so a string
/// return arrives double-encoded.
fn execute(core: &ICoreWebView2, script: &str) -> Result<serde_json::Value, String> {
    let text = HSTRING::from(script);
    let (tx, rx) = std::sync::mpsc::channel();
    // SAFETY: the handler fires on this thread's message loop.
    unsafe {
        core.ExecuteScript(
            PCWSTR(text.as_ptr()),
            &ExecuteScriptCompletedHandler::create(Box::new(move |_result, value| {
                let _ = tx.send(value);
                Ok(())
            })),
        )
    }
    .map_err(|error| format!("ExecuteScript: {error}"))?;
    let raw: String = pump_until(&rx, "a script result")?;
    let outer: serde_json::Value = serde_json::from_str(&raw).unwrap_or(serde_json::Value::Null);
    // ExecuteScript returns the JSON-serialized return value, so a JS string
    // arrives as a JSON string literal. Decoding unconditionally would turn
    // `"ready"` into a parse failure and report `null` for a result that
    // arrived perfectly well — which reads as "the frame never answered".
    // Decode a string only when it is itself JSON, so a probe can hand back an
    // object and a plain token still comes through as a plain token.
    match outer.as_str() {
        Some(text) => Ok(serde_json::from_str::<serde_json::Value>(text)
            .unwrap_or_else(|_| serde_json::Value::String(text.to_string()))),
        None => Ok(outer),
    }
}

/// Poll `script` until it returns something other than null.
fn wait_for(core: &ICoreWebView2, script: &str) -> Result<serde_json::Value, String> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    loop {
        let value = execute(core, script)?;
        if !value.is_null() {
            return Ok(value);
        }
        if std::time::Instant::now() > deadline {
            return Err(format!("timed out waiting for {script}"));
        }
        pump_once();
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

/// Install `script` ahead of every document, so its listener exists before any
/// page script can post to it.
fn add_document_script(core: &ICoreWebView2, script: &str) -> Result<(), String> {
    let text = HSTRING::from(script);
    let (tx, rx) = std::sync::mpsc::channel();
    // SAFETY: the handler fires on this thread's message loop.
    unsafe {
        core.AddScriptToExecuteOnDocumentCreated(
            PCWSTR(text.as_ptr()),
            &AddScriptToExecuteOnDocumentCreatedCompletedHandler::create(Box::new(
                move |_result, id| {
                    let _ = tx.send(id);
                    Ok(())
                },
            )),
        )
        .map_err(|error| format!("AddScriptToExecuteOnDocumentCreated: {error}"))?;
    }
    let id: String = pump_until(&rx, "a document script id")?;
    if id.is_empty() {
        return Err("AddScriptToExecuteOnDocumentCreated returned no id".to_string());
    }
    Ok(())
}

/// Navigate, retrying while WebView2 finishes bringing itself up.
///
/// A controller is delivered before the webview behind it will accept a
/// navigation — it answers `ERROR_INVALID_STATE` until it does — so this pumps
/// between attempts rather than treating the first refusal as the answer.
fn navigate(core: &ICoreWebView2, url: &str) -> Result<(), String> {
    let target = HSTRING::from(url);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    let mut last = "no attempt".to_string();
    while std::time::Instant::now() < deadline {
        // SAFETY: this thread owns the controller.
        match unsafe { core.Navigate(PCWSTR(target.as_ptr())) } {
            Ok(()) => return Ok(()),
            Err(error) => {
                last = error.to_string();
                pump_once();
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
        }
    }
    Err(format!("navigate: {last}"))
}

/// The renderer half of the preview isolation, in a real WebView2.
///
/// Opt-in by construction: `#[ignore]`, so `cargo test` never reaches it.
/// Everything asserted here is what only a renderer can answer — that the
/// sandbox attribute really produces an opaque origin, that the policy really
/// stops a connection, and that the asset and the sibling read land exactly
/// where the server decided they should.
#[test]
#[ignore = "creates a real WebView2; run with: cargo test --lib -- --ignored live_webview2_enforces_the_preview_sandbox"]
fn live_webview2_enforces_the_preview_sandbox() {
    // The loopback fixtures run on their own runtime on their own threads. A
    // WebView2 loading the preview issues real HTTP requests to them, and this
    // test then blocks that thread for tens of seconds at a time waiting on
    // COM callbacks. Sharing a runtime with them means they are never driven
    // while we wait, the page never loads, and the wait times out — which
    // reads as a security failure and is really a deadlock.
    let fixtures = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("fixture runtime");

    // An exfil receiver on loopback. `connect-src 'none'` is the only thing
    // that keeps this at zero hits, so the counter is the whole point of
    // running the probe in a renderer at all.
    let exfil = fixtures
        .block_on(async { tokio::net::TcpListener::bind("127.0.0.1:0").await })
        .expect("exfil listener");
    let exfil_port = exfil.local_addr().expect("exfil address").port();
    let hits = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&hits);
    let handle = fixtures.handle().clone();
    let exfil_task = fixtures.spawn(async move {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        loop {
            let Ok((mut stream, _)) = exfil.accept().await else {
                continue;
            };
            counter.fetch_add(1, Ordering::SeqCst);
            handle.spawn(async move {
                let mut request = [0u8; 4096];
                let _ = stream.read(&mut request).await;
                let _ = stream
                    .write_all(
                        b"HTTP/1.1 200 OK\r\nAccess-Control-Allow-Origin: *\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                    )
                    .await;
            });
        }
    });

    let fixture = PreviewFixture::new();
    let (routes, route) = fixture.register_isolated_preview();
    std::fs::write(
        &fixture.page,
        format!(
            r#"<!doctype html>
<html><head>
  <link rel="stylesheet" href="assets/app.css">
  <script src="assets/app.js"></script>
</head><body><p>preview</p><script>
{PROBE}
</script></body></html>"#
        )
        .replace("EXFIL", &format!("\"http://127.0.0.1:{exfil_port}/exfil\"")),
    )
    .expect("write page");

    let (address, route_task) = fixtures.block_on(serve_routes(routes));
    let user_data = tempfile::tempdir().expect("webview profile");

    // The pane owns the HWND and the COM apartment; dropping it releases every
    // WebView2 object before the apartment is uninitialized.
    let pane = Pane::create(user_data.path()).expect("create a WebView2");
    let core = &pane.core;

    // Prove the harness can talk to a renderer at all before reading anything
    // into a failure below. A session that cannot navigate or cannot run a
    // script would otherwise make every assertion time out, which reads as a
    // security failure and is really a broken environment.
    navigate(core, "about:blank").unwrap_or_else(|error| {
        panic!(
            "this session cannot start a WebView2 renderer, so the preview cannot be \
             checked here: {error}"
        )
    });
    match execute(core, "2 + 2") {
        Ok(value) => assert_eq!(value, serde_json::json!(4), "a WebView2 that cannot add"),
        Err(error) => panic!(
            "this session cannot execute scripts in a WebView2, so the preview cannot be \
             checked here: {error}"
        ),
    }

    add_document_script(core, HARNESS_SCRIPT).expect("install the harness script");
    navigate(
        core,
        &format!("http://{address}/{route}/page.html?__cd_preview=1"),
    )
    .expect("navigate");
    for _ in 0..32 { std::thread::sleep(std::time::Duration::from_millis(250)); pump_once(); }

    // The frame announces itself to a listener that was installed before any
    // document existed, so this cannot miss it.
    let ready = wait_for(
        core,
        r#"window.__cdReports?.includes("ready") ? "ready" : null"#,
    )
    .expect("the artifact frame to load");
    assert_eq!(ready, serde_json::json!("ready"));

    // Now ask, rather than racing a probe that fired on load.
    execute(
        core,
        r#"document.querySelector("iframe").contentWindow.postMessage("probe", "*"); "asked""#,
    )
    .expect("ask the artifact to run its probe");
    let report = wait_for(
        core,
        r#"window.__cdReports?.find((entry) => entry.startsWith("{")) ?? null"#,
    )
    .expect("preview report");
    // `execute` already decoded the report text into a value.
    assert!(
        report.is_object(),
        "the preview report must be an object, got {report}"
    );
    let report = &report;

    // The sandbox attribute really did make the frame an opaque origin, even
    // though its URL shares the shell's loopback origin.
    assert_eq!(
        execute(
            core,
            r#"(() => {
                 const frame = document.querySelector("iframe");
                 if (!frame?.contentWindow) return "no-frame";
                 try { void frame.contentWindow.document.body; return "readable"; }
                 catch { return "opaque"; }
               })()"#,
        )
        .expect("frame origin"),
        serde_json::json!("opaque"),
        "a sandboxed preview must be cross-origin even though its URL has the loopback origin"
    );

    for probe in ["routeSecret", "routeConfig", "traversal", "encodedTraversal"] {
        assert_eq!(
            report[probe], "blocked",
            "the page must not read workspace content via {probe}: {report}"
        );
    }
    assert_eq!(report["outbound"], "blocked", "the page must not connect out: {report}");
    assert_eq!(report["script"], true, "the relative JavaScript asset loads: {report}");
    assert_eq!(report["style"], "rgb(1, 2, 3)", "the relative CSS asset loads: {report}");
    assert_eq!(
        hits.load(Ordering::SeqCst),
        0,
        "the outbound receiver got a request: connect-src did not hold"
    );

    // Release the WebView2 objects, then the window and the apartment, in that
    // order, and only then the servers.
    drop(pane);
    drop(user_data);
    route_task.abort();
    exfil_task.abort();
    fixtures.shutdown_timeout(std::time::Duration::from_secs(2));
}
