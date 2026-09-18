//! The agent's half of the browser pane.
//!
//! The browser tools kept their names and their schemas and changed what they
//! drive: they used to reach a headless Chrome the user could not see, and now
//! they act on the pane sitting in front of them. That is the point. The agent
//! opening a page, the user watching it load, the element picker, Cave
//! Paintings and the feedback that goes back to chat are all the same page —
//! there is no second browser to reconcile.
//!
//! `browser_open_local` is the only new name, and it exists so the agent
//! reaches the local-content seam in [`super::local_content`] rather than
//! anything of its own. There is exactly one way local files become web
//! content in this app, and both the address bar and the agent go through it.
//!
//! Refs work as they did: [`crate::browser_controller::SNAPSHOT_ELEMENTS_SCRIPT`]
//! is shared, so `@e7` means the same thing to the picker, the snapshot and
//! every interaction. They are cleared whenever the document changes, because a
//! ref into a document that no longer exists is worse than no ref at all.

use crate::paths::CodeDwellerPaths;
use crate::tools::ToolExecutionMetadata;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::sync::Mutex;
use std::time::Duration;
use tauri::{AppHandle, Emitter, Manager};

/// Emitted when a tool needs the pane and the pane is not open. The frontend
/// opens the Browser panel in response; the tool waits for it rather than
/// failing with an instruction the agent would have to relay to the user.
pub const OPEN_REQUESTED_EVENT: &str = "browser-pane-open-requested";

/// How long to wait for the panel to come up before giving up on it.
const OPEN_TIMEOUT: Duration = Duration::from_secs(8);

/// Ref id → selector, for the document that produced them.
#[derive(Default)]
pub struct AgentRefs {
    inner: Mutex<RefState>,
}

#[derive(Default)]
struct RefState {
    /// The generation these refs were taken from. A pane navigation bumps the
    /// generation, which invalidates every ref at once.
    generation: u64,
    refs: HashMap<String, String>,
}

impl AgentRefs {
    fn store(&self, generation: u64, refs: HashMap<String, String>) {
        if let Ok(mut state) = self.inner.lock() {
            state.generation = generation;
            state.refs = refs;
        }
    }

    /// The selector for a ref, if it was taken from the document that is still
    /// loaded.
    fn resolve(&self, ref_id: &str, generation: u64) -> Result<String, String> {
        let state = self
            .inner
            .lock()
            .map_err(|_| "ref registry unavailable".to_string())?;
        if state.generation != generation {
            return Err(
                "the page changed since that snapshot — call browser_snapshot again for fresh refs"
                    .to_string(),
            );
        }
        state.refs.get(ref_id).cloned().ok_or_else(|| {
            format!("unknown ref {ref_id} — call browser_snapshot to see what is on the page")
        })
    }
}

/// Every browser tool the pane serves. `debug_*` stays with the CDP bridge:
/// those tools attach a debugger to a build under test, which is a different
/// job from browsing.
pub(crate) fn handles(tool_name: &str) -> bool {
    matches!(
        tool_name,
        "browser_navigate"
            | "browser_open_local"
            | "browser_scrape"
            | "browser_search"
            | "browser_screenshot"
            | "browser_snapshot"
            | "browser_eval"
            | "browser_click"
            | "browser_fill"
            | "browser_select"
            | "browser_scroll"
            | "browser_press_key"
            | "browser_wait_for"
    )
}

pub(crate) async fn execute(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    tool_name: &str,
    args: &BTreeMap<String, Value>,
    metadata: &ToolExecutionMetadata,
) -> Result<Value, String> {
    let session_id = metadata.session_id.clone();
    ensure_pane_open(app, session_id.as_deref()).await?;

    match tool_name {
        "browser_navigate" => {
            let url = string_arg(args, "url")?;
            // The trust boundary decides, exactly as it does for the address
            // bar. An agent gets no more reach than the user typing.
            let resolved = super::trust::resolve_address(&url)?;
            if !super::trust::navigation_allowed(app, &resolved) {
                return Err(format!(
                    "refused by the browser trust boundary: {resolved}. \
                     Web pages only — to open a local file use browser_open_local."
                ));
            }
            navigate(app, resolved.as_str()).await?;
            page_summary(app, "navigated").await
        }
        "browser_open_local" => {
            let path = string_arg(args, "path")?;
            let route = super::local_content::authorize(app, paths, &path, session_id.as_deref())
                .await
                .map_err(|error| format!("{error:?}"))?;
            navigate(app, &route.url).await?;
            let mut summary = page_summary(app, "opened").await?;
            if let Some(map) = summary.as_object_mut() {
                map.insert("servedFrom".to_string(), json!(route.scope_root));
                map.insert("prompted".to_string(), json!(route.prompted));
                map.insert(
                    "note".to_string(),
                    json!(
                        "Served read-only over Code Dweller's loopback endpoint. \
                         Relative assets inside this folder load normally."
                    ),
                );
            }
            Ok(summary)
        }
        "browser_snapshot" => snapshot(app).await,
        "browser_scrape" => {
            let selector = string_arg(args, "selector")?;
            let script = format!(
                "const nodes = Array.from(document.querySelectorAll({sel}));\
                 return JSON.stringify({{ count: nodes.length, text: nodes.map(n => (n.innerText || '').trim()).filter(Boolean).slice(0, 200) }});",
                sel = json_str(&selector)
            );
            let value = eval_json(app, &script).await?;
            Ok(value)
        }
        "browser_search" => {
            let query = string_arg(args, "query")?;
            let resolved = super::trust::resolve_address(&query)?;
            navigate(app, resolved.as_str()).await?;
            page_summary(app, "searched").await
        }
        "browser_screenshot" => {
            // CapturePreview only completes while the webview is actually
            // compositing. A hidden pane stops rendering, so the capture
            // handler never fires and capture_frame burns its full 20s
            // deadline. Read the state first, unhide before capturing — the
            // same mechanism the frontend uses when the Browser tab is
            // selected — and tell the caller the pane had to come on screen.
            let state = super::browser_pane_state(app.clone())
                .await
                .map_err(|error| format!("pane state: {error:?}"))?;
            if !state.open {
                return Err("no browser pane is open — call browser_navigate or \
                            browser_open_local first"
                    .to_string());
            }
            let was_hidden = state.hidden;
            if was_hidden {
                super::browser_pane_set_visible(app.clone(), true)
                    .await
                    .map_err(|error| format!("unhide pane: {error:?}"))?;
            }
            let frame = tauri::async_runtime::spawn_blocking({
                let app = app.clone();
                move || super::capture_frame(&app)
            })
            .await
            .map_err(|error| error.to_string())?
            .map_err(|error| error.to_string())?;
            Ok(json!({
                "captured": true,
                "paneWasHidden": was_hidden,
                "width": frame.physical_width,
                "height": frame.physical_height,
                "imageBase64": frame.png_base64,
            }))
        }
        "browser_eval" => {
            let expression = string_arg(args, "expression").or_else(|_| string_arg(args, "script"))?;
            let script = format!("return String(eval({}));", json_str(&expression));
            eval_json(app, &script).await
        }
        "browser_click" => {
            let selector = selector_for(app, args).await?;
            act(app, &selector, "el.click();", "clicked").await
        }
        "browser_fill" => {
            let selector = selector_for(app, args).await?;
            let text = string_arg(args, "text").or_else(|_| string_arg(args, "value"))?;
            // Native setter plus the events a framework listens for: assigning
            // `.value` alone leaves React's state untouched and the field
            // silently reverts.
            let body = format!(
                "const proto = el instanceof HTMLTextAreaElement ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype;\
                 const setter = Object.getOwnPropertyDescriptor(proto, 'value');\
                 if (setter && setter.set) {{ setter.set.call(el, {value}); }} else {{ el.value = {value}; }}\
                 el.dispatchEvent(new Event('input', {{ bubbles: true }}));\
                 el.dispatchEvent(new Event('change', {{ bubbles: true }}));",
                value = json_str(&text)
            );
            act(app, &selector, &body, "filled").await
        }
        "browser_select" => {
            let selector = selector_for(app, args).await?;
            let value = string_arg(args, "value")?;
            let body = format!(
                "el.value = {value}; el.dispatchEvent(new Event('change', {{ bubbles: true }}));",
                value = json_str(&value)
            );
            act(app, &selector, &body, "selected").await
        }
        "browser_scroll" => {
            if let Ok(selector) = selector_for(app, args).await {
                return act(
                    app,
                    &selector,
                    "el.scrollIntoView({ behavior: 'instant', block: 'center' });",
                    "scrolled to",
                )
                .await;
            }
            let amount = args
                .get("amount")
                .and_then(Value::as_f64)
                .unwrap_or(600.0);
            let script = format!(
                "window.scrollBy(0, {amount}); return JSON.stringify({{ scrolled: {amount}, y: window.scrollY }});"
            );
            eval_json(app, &script).await
        }
        "browser_press_key" => {
            let key = string_arg(args, "key")?;
            let script = format!(
                "const target = document.activeElement || document.body;\
                 for (const type of ['keydown', 'keypress', 'keyup']) {{\
                   target.dispatchEvent(new KeyboardEvent(type, {{ key: {key}, bubbles: true }}));\
                 }}\
                 return JSON.stringify({{ pressed: {key} }});",
                key = json_str(&key)
            );
            eval_json(app, &script).await
        }
        "browser_wait_for" => {
            let selector = args.get("selector").and_then(Value::as_str).map(str::to_string);
            let text = args.get("text").and_then(Value::as_str).map(str::to_string);
            let timeout_ms = args
                .get("timeout")
                .and_then(Value::as_u64)
                .unwrap_or(10_000)
                .min(30_000);
            wait_for(app, selector, text, timeout_ms).await
        }
        other => Err(format!("{other} is not a browser pane tool")),
    }
}

// ---------------------------------------------------------------------------
// Pieces
// ---------------------------------------------------------------------------

/// Ask the frontend to open the Browser panel, and wait for it.
///
/// A tool that fails with "open the browser first" makes the agent relay an
/// instruction the user should never have had to receive. The panel is part of
/// the app; asking for it is the app's job.
fn open_requested_payload(session_id: Option<&str>) -> Result<Value, String> {
    let session_id = session_id
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| "browser pane tools require an owning session".to_string())?;
    Ok(json!({ "sessionId": session_id }))
}

async fn ensure_pane_open(app: &AppHandle, session_id: Option<&str>) -> Result<(), String> {
    let open_requested = open_requested_payload(session_id)?;
    if pane_ready(app) {
        return Ok(());
    }
    let _ = app.emit(OPEN_REQUESTED_EVENT, open_requested);
    let deadline = std::time::Instant::now() + OPEN_TIMEOUT;
    while std::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(120)).await;
        if pane_ready(app) {
            return Ok(());
        }
    }
    Err("the Code Dweller browser did not open in time".to_string())
}

fn pane_ready(app: &AppHandle) -> bool {
    super::on_ui(app, |_| Ok(super::active_core().is_ok())).unwrap_or(false)
}

fn generation(app: &AppHandle) -> u64 {
    super::on_ui(app, |_| {
        Ok(super::HOST.with(|cell| {
            cell.borrow()
                .as_ref()
                .map(|host| host.generation)
                .unwrap_or(0)
        }))
    })
    .unwrap_or(0)
}

async fn navigate(app: &AppHandle, url: &str) -> Result<(), String> {
    let target = url.to_string();
    super::on_ui(app, move |_| {
        let id = super::HOST
            .with(|cell| cell.borrow().as_ref().and_then(|host| host.active))
            .ok_or("no active tab")?;
        super::navigate_tab(id, &target)
    })?;
    // Give the document time to commit before anything reads it. The pane emits
    // a navigation event, but a tool that returned first would hand the agent
    // the previous page.
    settle(app).await;
    Ok(())
}

/// Wait for the document to reach a readable state, bounded.
async fn settle(app: &AppHandle) {
    for _ in 0..40 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        let ready = eval_raw(app, "return document.readyState;").await;
        if matches!(ready.as_deref(), Ok("interactive") | Ok("complete")) {
            return;
        }
    }
}

async fn page_summary(app: &AppHandle, action: &str) -> Result<Value, String> {
    let script = "return JSON.stringify({ url: location.href, title: document.title });";
    let mut value = eval_json(app, script).await?;
    if let Some(map) = value.as_object_mut() {
        map.insert("action".to_string(), json!(action));
        map.insert(
            "next".to_string(),
            json!("Call browser_snapshot for interactive refs before clicking or filling."),
        );
    }
    Ok(value)
}

/// Take a snapshot and register its refs.
async fn snapshot(app: &AppHandle) -> Result<Value, String> {
    let script = format!(
        "return JSON.stringify({});",
        crate::browser_controller::SNAPSHOT_ELEMENTS_SCRIPT
    );
    let elements = eval_json(app, &script).await?;
    let mut refs = HashMap::new();
    if let Some(list) = elements.as_array() {
        for element in list {
            let (Some(ref_id), Some(selector)) = (
                element.get("refId").and_then(Value::as_str),
                element.get("selector").and_then(Value::as_str),
            ) else {
                continue;
            };
            refs.insert(ref_id.to_string(), selector.to_string());
        }
    }
    let count = refs.len();
    if let Some(state) = app.try_state::<AgentRefs>() {
        state.store(generation(app), refs);
    }
    let page = eval_json(
        app,
        "return JSON.stringify({ url: location.href, title: document.title });",
    )
    .await
    .unwrap_or_else(|_| json!({}));
    Ok(json!({
        "url": page.get("url").cloned().unwrap_or(Value::Null),
        "title": page.get("title").cloned().unwrap_or(Value::Null),
        "refCount": count,
        "elements": elements,
    }))
}

/// The selector an interaction should act on: a ref from the last snapshot, or
/// a selector the caller supplied outright.
async fn selector_for(app: &AppHandle, args: &BTreeMap<String, Value>) -> Result<String, String> {
    if let Some(ref_id) = args.get("ref").and_then(Value::as_str) {
        let state = app
            .try_state::<AgentRefs>()
            .ok_or_else(|| "ref registry unavailable".to_string())?;
        return state.resolve(ref_id, generation(app));
    }
    if let Some(selector) = args.get("selector").and_then(Value::as_str) {
        return Ok(selector.to_string());
    }
    Err("give either a ref from browser_snapshot or a selector".to_string())
}

/// Run a body against one element, with the element bound as `el`.
async fn act(
    app: &AppHandle,
    selector: &str,
    body: &str,
    verb: &str,
) -> Result<Value, String> {
    let script = format!(
        "const el = document.querySelector({sel});\
         if (!el) return JSON.stringify({{ ok: false, reason: 'no element matched' }});\
         {body}\
         return JSON.stringify({{ ok: true, tag: el.tagName.toLowerCase(), text: (el.innerText || el.value || '').trim().slice(0, 160) }});",
        sel = json_str(selector),
    );
    let mut value = eval_json(app, &script).await?;
    if let Some(map) = value.as_object_mut() {
        map.insert("action".to_string(), json!(verb));
        map.insert("selector".to_string(), json!(selector));
    }
    Ok(value)
}

async fn wait_for(
    app: &AppHandle,
    selector: Option<String>,
    text: Option<String>,
    timeout_ms: u64,
) -> Result<Value, String> {
    let deadline = std::time::Instant::now() + Duration::from_millis(timeout_ms);
    let condition = match (selector.as_deref(), text.as_deref()) {
        (Some(selector), _) => format!("Boolean(document.querySelector({}))", json_str(selector)),
        (None, Some(text)) => format!(
            "String(document.body && document.body.innerText || '').includes({})",
            json_str(text)
        ),
        (None, None) => return Err("give a selector or text to wait for".to_string()),
    };
    let script = format!("return JSON.stringify({{ ready: {condition} }});");
    while std::time::Instant::now() < deadline {
        if let Ok(value) = eval_json(app, &script).await {
            if value.get("ready").and_then(Value::as_bool) == Some(true) {
                return Ok(json!({ "ready": true }));
            }
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    Ok(json!({
        "ready": false,
        "timedOutAfterMs": timeout_ms,
        "note": "The condition never became true. Call browser_snapshot to see the page as it is.",
    }))
}

// ---------------------------------------------------------------------------
// Evaluation
// ---------------------------------------------------------------------------

/// Run a script body in the page and return its raw string result.
///
/// The body is wrapped so a throw comes back as a value: WebView2 discards
/// exceptions, and a tool that reported "no result" for every error would make
/// the agent guess at what went wrong.
async fn eval_raw(app: &AppHandle, body: &str) -> Result<String, String> {
    let wrapped = format!(
        "(() => {{ try {{ {body} }} catch (e) {{ return 'ERR ' + String((e && e.message) || e); }} }})()"
    );
    let app = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        super::on_ui(&app, move |_| super::execute_script_blocking(&wrapped))
    })
    .await
    .map_err(|error| error.to_string())?
    .map(|raw| {
        // ExecuteScript returns the JSON-encoded return value, so a string
        // arrives quoted.
        serde_json::from_str::<Value>(&raw)
            .ok()
            .and_then(|value| value.as_str().map(str::to_string))
            .unwrap_or(raw)
    })
}

/// Run a script body whose result is a JSON string, and parse it.
async fn eval_json(app: &AppHandle, body: &str) -> Result<Value, String> {
    let raw = eval_raw(app, body).await?;
    if let Some(message) = raw.strip_prefix("ERR ") {
        return Err(message.to_string());
    }
    serde_json::from_str(&raw).map_err(|_| format!("unreadable result from the page: {raw}"))
}

fn string_arg(args: &BTreeMap<String, Value>, key: &str) -> Result<String, String> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::to_string)
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| format!("{key} is required"))
}

/// A JavaScript string literal for an arbitrary value. Everything the agent
/// supplies reaches the page through one of these, never through concatenation.
fn json_str(value: &str) -> String {
    Value::String(value.to_string()).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_pane_tool_is_claimed_and_debug_tools_are_not() {
        for tool in [
            "browser_navigate",
            "browser_open_local",
            "browser_snapshot",
            "browser_click",
            "browser_fill",
            "browser_wait_for",
        ] {
            assert!(handles(tool), "{tool} should route to the pane");
        }
        // The CDP bridge attaches a debugger to a build under test; that is a
        // different job and stays where it is.
        for tool in ["debug_attach", "debug_eval", "read_file"] {
            assert!(!handles(tool), "{tool} must not route to the pane");
        }
    }

    #[test]
    fn agent_supplied_text_reaches_the_page_as_a_literal() {
        // Everything the agent gives us is encoded, never concatenated: a
        // selector or a fill value cannot close the string and run its own code.
        let hostile = "\"); fetch('http://evil'); //";
        let encoded = json_str(hostile);
        assert!(encoded.starts_with('"') && encoded.ends_with('"'));
        assert!(!encoded[1..encoded.len() - 1].contains("\";"));
        assert_eq!(
            serde_json::from_str::<String>(&encoded).expect("round trip"),
            hostile
        );
    }

    #[test]
    fn a_ref_from_an_older_document_is_refused() {
        let refs = AgentRefs::default();
        refs.store(4, HashMap::from([("@e1".to_string(), "#go".to_string())]));
        assert_eq!(refs.resolve("@e1", 4).expect("same generation"), "#go");
        let stale = refs.resolve("@e1", 5).expect_err("stale generation");
        assert!(stale.contains("browser_snapshot"));
        let unknown = refs.resolve("@e9", 4).expect_err("unknown ref");
        assert!(unknown.contains("@e9"));
    }

    #[test]
    fn pane_open_requests_carry_the_owning_session() {
        assert_eq!(
            open_requested_payload(Some(" session-b ")).expect("owned request"),
            json!({ "sessionId": "session-b" })
        );
        assert!(open_requested_payload(None).is_err());
        assert!(open_requested_payload(Some("   ")).is_err());
    }
}
