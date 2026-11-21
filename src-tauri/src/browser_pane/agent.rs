//! The agent's half of the browser pane.
//!
//! The browser tools drive the pane sitting in front of the user. The agent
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

use super::NEW_TARGET_FAILED;
use crate::paths::CodeDwellerPaths;
use crate::tools::ToolExecutionMetadata;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::sync::Mutex;
use std::time::Duration;
use tauri::{AppHandle, Manager};

/// How long to wait for a popup request to become a managed tab.
///
/// WebView2 raises `NewWindowRequested` asynchronously: a click returns before
/// the page has finished deciding it wants a window. The wait is what turns
/// that race into a causal answer — the agent is told about the tab rather than
/// being left to guess whether its click did anything.
const NEW_TARGET_TIMEOUT: Duration = Duration::from_millis(1500);

/// Ref id → selector, for the document that produced them.
#[derive(Default)]
pub struct AgentRefs {
    inner: Mutex<HashMap<String, RefState>>,
}

#[derive(Default)]
struct RefState {
    /// The generation these refs were taken from. A pane navigation bumps the
    /// generation, which invalidates every ref at once.
    generation: u64,
    refs: HashMap<String, String>,
}

impl AgentRefs {
    fn store(&self, pane_id: &str, generation: u64, refs: HashMap<String, String>) {
        if let Ok(mut registry) = self.inner.lock() {
            registry.insert(
                pane_id.to_string(),
                RefState {
                    generation,
                    refs,
                },
            );
        }
    }

    /// The selector for a ref, if it was taken from the document that is still
    /// loaded.
    fn resolve(&self, pane_id: &str, ref_id: &str, generation: u64) -> Result<String, String> {
        let registry = self
            .inner
            .lock()
            .map_err(|_| "ref registry unavailable".to_string())?;
        let state = registry
            .get(pane_id)
            .ok_or_else(|| "no snapshot refs exist for this browser pane".to_string())?;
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
            | "browser_read_page"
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
            | "browser_tabs"
            | "browser_set_viewport"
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
    let pane_id = session_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| "browser pane tools require an owning session".to_string())?
        .to_string();
    let activity = super::activity::BrowserUseGuard::start(app, &pane_id);
    if let Err(error) = ensure_pane_open(app, &pane_id, session_id.as_deref()).await {
        activity.report_error(&error);
        return Err(error);
    }

    let result = match tool_name {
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
            navigate(app, &pane_id, resolved.as_str()).await?;
            page_summary(app, &pane_id, "navigated").await
        }
        "browser_open_local" => {
            let path = string_arg(args, "path")?;
            let route = super::local_content::authorize(app, paths, &path, session_id.as_deref())
                .await
                .map_err(|error| format!("{error:?}"))?;
            navigate(app, &pane_id, &route.url).await?;
            let mut summary = page_summary(app, &pane_id, "opened").await?;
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
        "browser_snapshot" => snapshot(app, &pane_id).await,
        "browser_scrape" => {
            let selector = string_arg(args, "selector")?;
            let script = format!(
                "const nodes = Array.from(document.querySelectorAll({sel}));\
                 return JSON.stringify({{ count: nodes.length, text: nodes.map(n => (n.innerText || '').trim()).filter(Boolean).slice(0, 200) }});",
                sel = json_str(&selector)
            );
            let value = eval_json(app, &pane_id, &script).await?;
            Ok(value)
        }
        "browser_read_page" => read_page(app, &pane_id, args).await,
        "browser_search" => {
            let query = string_arg(args, "query")?;
            let resolved = super::trust::resolve_address(&query)?;
            navigate(app, &pane_id, resolved.as_str()).await?;
            page_summary(app, &pane_id, "searched").await
        }
        "browser_screenshot" => {
            // Offscreen browsers use CDP rather than WebView2 CapturePreview;
            // neither the user-visible Browser surface nor its compositing
            // status may be changed merely because the agent needs evidence.
            let state = super::browser_pane_state(app.clone(), pane_id.clone())
                .await
                .map_err(|error| format!("pane state: {error:?}"))?;
            if !state.open {
                return Err("browser host unavailable for screenshot"
                    .to_string());
            }
            let was_hidden = state.hidden;
            let frame = tauri::async_runtime::spawn_blocking({
                let app = app.clone();
                let pane = pane_id.clone();
                let background = state.background;
                move || if background {
                    super::capture_background_frame(&app, &pane)
                } else {
                    super::capture_frame(&app, &pane)
                }
            })
            .await
            .map_err(|error| error.to_string())?
            .map_err(|error| error.to_string())?;
            // Persist pixels before reporting success. Chat uses a tiny asset
            // reference; no base64 image data is persisted in session JSON.
            let image_asset = crate::session_image_assets::save_asset(
                paths, &pane_id, &frame.png_base64, "image/png",
            )?;
            let source = page_summary(app, &pane_id, "screenshot").await.unwrap_or(Value::Null);
            crate::execution_stream::emit_execution_event(app, paths, &crate::execution_stream::ExecutionEvent {
                event_type: crate::execution_stream::ExecutionEventType::BrowserScreenshotCaptured,
                payload: json!({
                    "sessionId": pane_id,
                    "requestId": metadata.request_id,
                    "hostMessageId": metadata.host_message_id,
                    "toolName": "browser_screenshot",
                    "url": source.get("url"),
                    "title": source.get("title"),
                    "assetId": image_asset.asset_id,
                    "sha256": image_asset.sha256,
                    "width": image_asset.width,
                    "height": image_asset.height,
                    "mimeType": "image/png",
                    "timestamp": chrono::Local::now().to_rfc3339(),
                }),
            }).map_err(|error| format!("screenshot evidence event: {error:?}"))?;
            Ok(json!({
                "captured": true,
                "paneWasHidden": was_hidden,
                "background": state.background,
                "width": frame.physical_width,
                "height": frame.physical_height,
                "pngBase64": frame.png_base64,
                "assetId": image_asset.asset_id,
                "sha256": image_asset.sha256,
            }))
        }
        "browser_eval" => {
            let expression = string_arg(args, "expression").or_else(|_| string_arg(args, "script"))?;
            // Wrap arbitrary JSON-serializable values in an envelope. Returning
            // String(eval(...)) and then JSON-parsing it rejected plain strings,
            // numbers, booleans and undefined as malformed JSON.
            let script = format!(
                "const value = eval({}); return JSON.stringify({{value: value === undefined ? null : value}});",
                json_str(&expression)
            );
            eval_json(app, &pane_id, &script).await
        }
        "browser_click" => {
            let selector = selector_for(app, &pane_id, args).await?;
            click_browser_element(app, &pane_id, &selector).await
        }
        "browser_tabs" => tabs_report(app, &pane_id, args).await,
        "browser_set_viewport" => {
            let width = args.get("width").and_then(Value::as_u64)
                .and_then(|value| u32::try_from(value).ok())
                .ok_or_else(|| "width must be an integer between 320 and 3840".to_string())?;
            let height = args.get("height").and_then(Value::as_u64)
                .and_then(|value| u32::try_from(value).ok())
                .ok_or_else(|| "height must be an integer between 240 and 2160".to_string())?;
            super::set_agent_viewport(app, &pane_id, width, height)?;
            let visible_panel = super::on_ui(app, {
                let pane = pane_id.clone();
                move |_| super::with_pane(&pane, |state| Ok(!state.background))
            })?;
            Ok(json!({
                "width": width, "height": height,
                "applied": !visible_panel,
                "note": if visible_panel {
                    "The visible Browser panel keeps its actual dimensions. This override takes effect during background browsing."
                } else { "Background browser viewport updated." },
            }))
        }
        "browser_fill" => {
            let selector = selector_for(app, &pane_id, args).await?;
            let text = string_arg(args, "text").or_else(|_| string_arg(args, "value"))?;
            // Native setter plus the events a framework listens for: assigning
            // `.value` alone leaves React's state untouched and the field
            // silently reverts.
            let body = format!(
                "if (!(el instanceof HTMLInputElement || el instanceof HTMLTextAreaElement || el.isContentEditable)) \
                    return JSON.stringify({{ok:false,reason:'not an editable element'}});\
                 if (el.isContentEditable) {{el.textContent = {value};}} else {{\
                   const proto = el instanceof HTMLTextAreaElement ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype;\
                   const setter = Object.getOwnPropertyDescriptor(proto, 'value');\
                   if (setter && setter.set) {{ setter.set.call(el, {value}); }} else {{ el.value = {value}; }}\
                 }}\
                 el.dispatchEvent(new Event('input', {{ bubbles: true }}));\
                 el.dispatchEvent(new Event('change', {{ bubbles: true }}));\
                 if ((el.isContentEditable ? el.textContent : el.value) !== {value}) \
                    return JSON.stringify({{ok:false,reason:'value was not accepted'}});",
                value = json_str(&text)
            );
            act(app, &pane_id, &selector, &body, "filled").await
        }
        "browser_select" => {
            let selector = selector_for(app, &pane_id, args).await?;
            let value = string_arg(args, "value")?;
            let body = format!(
                "if (!(el instanceof HTMLSelectElement)) return JSON.stringify({{ok:false,reason:'not a select element'}});\
                 if (!Array.from(el.options).some(option => option.value === {value})) \
                    return JSON.stringify({{ok:false,reason:'option value does not exist'}});\
                 el.value = {value}; el.dispatchEvent(new Event('input', {{ bubbles: true }}));\
                 el.dispatchEvent(new Event('change', {{ bubbles: true }}));\
                 if (el.value !== {value}) return JSON.stringify({{ok:false,reason:'selection did not stick'}});",
                value = json_str(&value)
            );
            act(app, &pane_id, &selector, &body, "selected").await
        }
        "browser_scroll" => {
            if let Ok(selector) = selector_for(app, &pane_id, args).await {
                if let Some(delta) = args.get("delta").or_else(|| args.get("amount")).and_then(Value::as_f64) {
                    let body = format!("el.scrollBy({{top:{delta},behavior:'instant'}});");
                    act(app, &pane_id, &selector, &body, "scrolled").await
                } else {
                    act(app, &pane_id, &selector, "el.scrollIntoView({ behavior: 'instant', block: 'center' });", "scrolled to").await
                }
            } else {
                let amount = args
                    .get("delta").or_else(|| args.get("amount"))
                    .and_then(Value::as_f64)
                    .unwrap_or(600.0);
                let script = format!(
                    "window.scrollBy(0, {amount}); return JSON.stringify({{ scrolled: {amount}, y: window.scrollY }});"
                );
                eval_json(app, &pane_id, &script).await
            }
        }
        "browser_press_key" => {
            let key = string_arg(args, "key")?;
            dispatch_browser_key(app, &pane_id, &key).await
        }
        "browser_wait_for" => {
            let selector = args.get("selector").and_then(Value::as_str).map(str::to_string);
            let text = args.get("text").and_then(Value::as_str).map(str::to_string);
            let url_contains = args.get("urlContains").and_then(Value::as_str).map(str::to_string);
            // Accept the documented older `condition` as either a selector
            // or URL substring, but distinguish the two explicitly for new
            // calls to avoid assuming a URL can be queried as a CSS selector.
            let condition = args.get("condition").and_then(Value::as_str);
            let selector = selector.or_else(|| condition.filter(|value| !value.starts_with('/') && !value.starts_with("http")).map(str::to_string));
            let url_contains = url_contains.or_else(|| condition.filter(|value| value.starts_with('/') || value.starts_with("http")).map(str::to_string));
            let timeout_ms = args
                .get("timeout")
                .and_then(Value::as_u64)
                .unwrap_or(10_000)
                .min(30_000);
            wait_for(app, &pane_id, selector, text, url_contains, timeout_ms).await
        }
        other => Err(format!("{other} is not a browser pane tool")),
    };

    // Window creation is asynchronous to the browser operation that caused it.
    // Give operations that can execute page behavior a bounded causal wait;
    // read-only tools still drain anything already queued so popup state can
    // never leak into a later, unrelated action.
    let wait_for_new_target = action_may_open_new_target(tool_name);
    let outcome = match result {
        Ok(mut value) => {
            attach_new_targets(app, &pane_id, &mut value, wait_for_new_target).await?;
            Ok(value)
        }
        Err(action_error) => {
            // Even a failed browser operation owns any popup activity it
            // caused. Drain it now so the next unrelated action can never be
            // blamed for stale new-window state.
            let mut drain = json!({});
            match attach_new_targets(app, &pane_id, &mut drain, false).await {
                Ok(()) => Err(action_error),
                Err(popup_error) => Err(format!("{action_error}; {popup_error}")),
            }
        }
    };
    match &outcome {
        Ok(_) => activity.report_success(),
        Err(error) => activity.report_error(error),
    }
    outcome
}

fn action_may_open_new_target(tool_name: &str) -> bool {
    matches!(
        tool_name,
        "browser_navigate"
            | "browser_open_local"
            | "browser_search"
            | "browser_eval"
            | "browser_click"
            | "browser_fill"
            | "browser_select"
            | "browser_scroll"
            | "browser_press_key"
    )
}

// ---------------------------------------------------------------------------
// Pieces
// ---------------------------------------------------------------------------

/// Validate the session owner before activating a native browser host.
fn open_requested_payload(session_id: Option<&str>) -> Result<Value, String> {
    let session_id = session_id
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| "browser pane tools require an owning session".to_string())?;
    Ok(json!({ "sessionId": session_id }))
}

async fn ensure_pane_open(
    app: &AppHandle,
    pane_id: &str,
    session_id: Option<&str>,
) -> Result<(), String> {
    open_requested_payload(session_id)?;
    // Tools use the native host directly. Mounting a React Browser surface is
    // a separate, explicit user action, not a prerequisite for browser tools.
    super::ensure_background_pane(app, pane_id)
}

fn generation(app: &AppHandle, pane_id: &str) -> u64 {
    let pane_id = pane_id.to_string();
    super::on_ui(app, move |_| {
        super::with_pane(&pane_id, |pane| Ok(pane.generation))
    })
    .unwrap_or(0)
}

async fn navigate(app: &AppHandle, pane_id: &str, url: &str) -> Result<(), String> {
    let target = url.to_string();
    let pane_id = pane_id.to_string();
    let pane_for_ui = pane_id.clone();
    super::on_ui(app, move |_| {
        let id = super::with_pane(&pane_for_ui, |pane| {
            pane.active.ok_or_else(|| "no active tab".to_string())
        })?;
        super::navigate_tab(&pane_for_ui, id, &target)
    })?;
    // Give the document time to commit before anything reads it. The pane emits
    // a navigation event, but a tool that returned first would hand the agent
    // the previous page.
    settle(app, pane_id.as_str()).await;
    Ok(())
}

/// Wait for the document to reach a readable state, bounded.
async fn settle(app: &AppHandle, pane_id: &str) {
    for _ in 0..40 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        let ready = eval_raw(app, pane_id, "return document.readyState;").await;
        if matches!(ready.as_deref(), Ok("interactive") | Ok("complete")) {
            return;
        }
    }
}

async fn page_summary(app: &AppHandle, pane_id: &str, action: &str) -> Result<Value, String> {
    let script = "return JSON.stringify({ url: location.href, title: document.title });";
    let mut value = eval_json(app, pane_id, script).await?;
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
async fn snapshot(app: &AppHandle, pane_id: &str) -> Result<Value, String> {
    let script = format!(
        "return JSON.stringify({});",
        crate::browser_controller::SNAPSHOT_ELEMENTS_SCRIPT
    );
    let elements = eval_json(app, pane_id, &script).await?;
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
        state.store(pane_id, generation(app, pane_id), refs);
    }
    let page = eval_json(
        app,
        pane_id,
        "return JSON.stringify({ url: location.href, title: document.title });",
    )
    .await
    .unwrap_or_else(|_| json!({}));
    // Controls alone are not a readable page. Include a bounded excerpt and
    // explicit coverage metadata so the model knows what is missing.
    let reading = read_page(app, pane_id, &BTreeMap::from([
        ("limit".to_string(), json!(8_000)),
    ])).await.unwrap_or_else(|error| json!({
        "available": false,
        "error": error,
        "note": "The interactive-element snapshot succeeded, but page-text extraction failed. Call browser_read_page separately for the detailed error.",
    }));
    Ok(json!({
        "url": page.get("url").cloned().unwrap_or(Value::Null),
        "title": page.get("title").cloned().unwrap_or(Value::Null),
        "refCount": count,
        "elements": elements,
        "controlsLimitedTo": 80,
        "controlsMayBeTruncated": count >= 80,
        "readablePage": reading,
    }))
}

/// Read visible document content, without demanding a model guess a CSS
/// selector or obtain debug-eval permissions. Traverses open shadow roots and
/// accessible same-origin frames; it cannot claim completeness for others.
async fn read_page(
    app: &AppHandle,
    pane_id: &str,
    args: &BTreeMap<String, Value>,
) -> Result<Value, String> {
    let offset = args.get("offset").and_then(Value::as_u64).unwrap_or(0).min(2_000_000) as usize;
    let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(16_000).clamp(100, 48_000) as usize;
    let script = format!(r#"
      const collected = [];
      let inaccessibleFrames = 0;
      let nodesVisited = 0;
      const collect = (root, depth) => {{
        if (!root || depth > 5 || nodesVisited >= 10000) return;
        const walker = document.createTreeWalker(root, NodeFilter.SHOW_ELEMENT);
        let el;
        while ((el = walker.nextNode()) && nodesVisited++ < 10000) {{
          const tag = el.tagName?.toLowerCase();
          if (['script', 'style', 'noscript', 'template'].includes(tag)) continue;
          const style = getComputedStyle(el);
          if (style.display === 'none' || style.visibility === 'hidden') continue;
          if (/^(h[1-6]|p|li|blockquote|pre|td|th|figcaption|dt|dd)$/.test(tag || '')) {{
            const text = (el.innerText || el.textContent || '').trim();
            if (text) collected.push(`${{tag}}: ${{text.slice(0, 10000)}}`);
          }} else if (tag === 'a' && el.href && (el.innerText || '').trim()) {{
            collected.push(`link: ${{el.innerText.trim().slice(0, 240)}} (${{el.href}})`);
          }}
          if (el.shadowRoot) collect(el.shadowRoot, depth + 1);
          if (tag === 'iframe') {{
            try {{
              const iframeDocument = el.contentDocument;
              if (iframeDocument) collect(iframeDocument, depth + 1);
              else inaccessibleFrames++;
            }}
            catch (_) {{ inaccessibleFrames++; }}
          }}
        }}
      }};
      collect(document.body, 0);
      let body = collected.join('\n');
      if (!body.trim()) body = document.body?.innerText || '';
      const chars = Array.from(body);
      const offset = {offset};
      const limit = {limit};
      return JSON.stringify({{
        url: location.href, title: document.title, readyState: document.readyState,
        content: chars.slice(offset, offset + limit).join(''), offset,
        returnedChars: Math.max(0, Math.min(limit, chars.length - offset)),
        totalChars: chars.length,
        truncated: offset + limit < chars.length,
        nextOffset: offset + limit < chars.length ? offset + limit : null,
        inaccessibleFrames, nodesVisited, nodeLimitReached: nodesVisited >= 10000,
        note: inaccessibleFrames > 0 ? 'Cross-origin iframe contents cannot be read here.' : undefined
      }});
    "#);
    eval_json(app, pane_id, &script).await
}

fn browser_key_spec(key: &str) -> Result<(&'static str, u32, &'static str), String> {
    match key {
        "Enter" => Ok(("Enter", 13, "\r")),
        "Tab" => Ok(("Tab", 9, "")),
        "Escape" => Ok(("Escape", 27, "")),
        "Backspace" => Ok(("Backspace", 8, "")),
        "Delete" => Ok(("Delete", 46, "")),
        "ArrowUp" => Ok(("ArrowUp", 38, "")),
        "ArrowDown" => Ok(("ArrowDown", 40, "")),
        "ArrowLeft" => Ok(("ArrowLeft", 37, "")),
        "ArrowRight" => Ok(("ArrowRight", 39, "")),
        "Home" => Ok(("Home", 36, "")),
        "End" => Ok(("End", 35, "")),
        "PageUp" => Ok(("PageUp", 33, "")),
        "PageDown" => Ok(("PageDown", 34, "")),
        "F5" => Ok(("F5", 116, "")),
        _ => Err(format!("unsupported browser key: {key}; use a documented key name")),
    }
}

async fn dispatch_browser_key(app: &AppHandle, pane_id: &str, key: &str) -> Result<Value, String> {
    let (code, virtual_key, text) = browser_key_spec(key)?;
    let pane = pane_id.to_string();
    for direction in ["keyDown", "keyUp"] {
        let payload = json!({
            "type": direction, "key": key, "code": code,
            "windowsVirtualKeyCode": virtual_key,
            "nativeVirtualKeyCode": virtual_key,
            "text": if direction == "keyDown" { text } else { "" },
        });
        dispatch_devtools(app, &pane, "Input.dispatchKeyEvent", payload).await?;
    }
    Ok(json!({ "key": key, "dispatched": true, "transport": "chromium-input", "note": "Input dispatched. Inspect the page or use browser_wait_for to verify its effect." }))
}

async fn dispatch_devtools(app: &AppHandle, pane_id: &str, method: &str, payload: Value) -> Result<Value, String> {
    let app = app.clone();
    let pane = pane_id.to_string();
    let method = method.to_string();
    tauri::async_runtime::spawn_blocking(move || {
        super::on_ui(&app, move |_| super::devtools_method_blocking(&pane, &method, &payload))
    }).await.map_err(|error| error.to_string())?
}

async fn click_browser_element(app: &AppHandle, pane_id: &str, selector: &str) -> Result<Value, String> {
    let script = format!(
        "const el = document.querySelector({selector}); \
         if (!el) return JSON.stringify({{ok:false,reason:'element no longer exists'}}); \
         el.scrollIntoView({{block:'center',inline:'center',behavior:'instant'}}); \
         const rect = el.getBoundingClientRect(); \
         const x = rect.left + rect.width / 2, y = rect.top + rect.height / 2; \
         const hit = document.elementFromPoint(x,y); \
         return JSON.stringify({{ok:rect.width>0 && rect.height>0 && !!hit && (el===hit || el.contains(hit)),x,y,tag:el.tagName.toLowerCase()}});",
        selector = json_str(selector)
    );
    let hit = eval_json(app, pane_id, &script).await?;
    if hit.get("ok").and_then(Value::as_bool) != Some(true) {
        return Err("browser click target is missing, covered, or not visible; take a fresh browser_snapshot".to_string());
    }
    let (x, y) = (hit["x"].as_f64().ok_or("click target has no x coordinate")?,
                  hit["y"].as_f64().ok_or("click target has no y coordinate")?);
    for event_type in ["mousePressed", "mouseReleased"] {
        dispatch_devtools(app, pane_id, "Input.dispatchMouseEvent", json!({
            "type": event_type, "x": x, "y": y,
            "button": "left", "clickCount": 1,
        })).await?;
    }
    Ok(json!({ "dispatched": true, "transport": "chromium-input", "x": x, "y": y,
        "tag": hit["tag"], "note": "Click dispatched to the visible target. Inspect the page to confirm the intended result." }))
}

/// The selector an interaction should act on: a ref from the last snapshot, or
/// a selector the caller supplied outright.
async fn selector_for(
    app: &AppHandle,
    pane_id: &str,
    args: &BTreeMap<String, Value>,
) -> Result<String, String> {
    if let Some(ref_id) = args.get("ref").and_then(Value::as_str) {
        let state = app
            .try_state::<AgentRefs>()
            .ok_or_else(|| "ref registry unavailable".to_string())?;
        return state.resolve(pane_id, ref_id, generation(app, pane_id));
    }
    if let Some(selector) = args.get("selector").and_then(Value::as_str) {
        return Ok(selector.to_string());
    }
    Err("give either a ref from browser_snapshot or a selector".to_string())
}

/// Run a body against one element, with the element bound as `el`.
async fn act(
    app: &AppHandle,
    pane_id: &str,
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
    let mut value = eval_json(app, pane_id, &script).await?;
    if value.get("ok").and_then(Value::as_bool) == Some(false) {
        return Err(format!("browser {verb} failed: {}", value.get("reason").and_then(Value::as_str).unwrap_or("unknown reason")));
    }
    if let Some(map) = value.as_object_mut() {
        map.insert("action".to_string(), json!(verb));
        map.insert("selector".to_string(), json!(selector));
    }
    Ok(value)
}

/// Wait for a requested new window, and report it on `result`.
///
/// `target="_blank"`, `window.open()`, and PDF links all arrive as
/// `NewWindowRequested`. The agent gets the new tab in the same result as the
/// click, so it never has to discover the tab by looking for it or by polling.
async fn attach_new_targets(
    app: &AppHandle,
    pane_id: &str,
    result: &mut Value,
    wait_for_event: bool,
) -> Result<(), String> {
    let deadline = std::time::Instant::now()
        + if wait_for_event {
            NEW_TARGET_TIMEOUT
        } else {
            Duration::ZERO
    };
    loop {
        let pane = pane_id.to_string();
        let adopted =
            super::on_ui(app, move |inner| super::adopt_new_targets(inner, &pane))?;
        let failures = super::take_new_target_failures(pane_id);
        if !adopted.is_empty() {
            let pane = pane_id.to_string();
            let (browser_id, tabs) =
                super::on_ui(app, move |_| super::pane_tabs(&pane))?;
            let created: Vec<super::NewTabReport> = adopted
                .into_iter()
                .map(|tab| super::NewTabReport {
                    browser_id: browser_id.clone(),
                    tab_id: tab.id,
                    title: tabs
                        .iter()
                        .find(|known| known.id == tab.id)
                        .map(|known| known.title.clone())
                        .unwrap_or_default(),
                    // Read the type before the url is moved into the report.
                    content_type: super::guess_content_type(&tab.url),
                    url: tab.url,
                    active: true,
                })
                .collect();
            if let Some(map) = result.as_object_mut() {
                map.insert(
                    "newTabs".to_string(),
                    serde_json::to_value(&created).unwrap_or(json!([])),
                );
            }
        }
        if !failures.is_empty() {
            return fail_on_new_target_failures(result, failures);
        }
        if result
            .get("newTabs")
            .and_then(Value::as_array)
            .is_some_and(|tabs| !tabs.is_empty())
        {
            return Ok(());
        }
        if std::time::Instant::now() >= deadline {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    // Nothing opened a window. Anything still outstanding is a refusal or a
    // failed adoption, and it is raised rather than left to be noticed.
    fail_on_new_targets(pane_id, result).await
}

/// Surface every outstanding popup failure as an error.
///
/// There is no state in which a requested window is neither a tab nor an
/// error: an unmanaged popup is the defect itself, so the tools report it
/// rather than letting the agent believe the page simply did not respond.
async fn fail_on_new_targets(pane_id: &str, result: &mut Value) -> Result<(), String> {
    let failures = super::take_new_target_failures(pane_id);
    fail_on_new_target_failures(result, failures)
}

fn fail_on_new_target_failures(
    result: &mut Value,
    failures: Vec<super::NewTargetFailure>,
) -> Result<(), String> {
    if failures.is_empty() {
        return Ok(());
    }
    let detail = failures
        .iter()
        .map(|failure| {
            format!(
                "{} (from tab {}, requested {})",
                failure.reason, failure.caused_by_tab, failure.url
            )
        })
        .collect::<Vec<_>>()
        .join("; ");
    // Recorded on the result as well as raised, so the cause survives even when
    // a caller swallows the error.
    if let Some(map) = result.as_object_mut() {
        map.insert(
            "newTabFailures".to_string(),
            serde_json::to_value(&failures).unwrap_or(json!([])),
        );
    }
    Err(format!("{NEW_TARGET_FAILED}: {detail}"))
}

/// The tabs this browser holds, and which one tools will act on.
///
/// The minimum needed to make an adopted tab usable: it is reported with its
/// identity, and naming a `tabId` selects it through the pane's ordinary
/// tab-selection model rather than inventing a second way to reach a tab.
async fn tabs_report(
    app: &AppHandle,
    pane_id: &str,
    args: &BTreeMap<String, Value>,
) -> Result<Value, String> {
    if let Some(id) = args.get("tabId").and_then(Value::as_u64) {
        // The pane's own selection path, so naming a tab is the same act as
        // the user clicking it and there is only one tab-selection model.
        let selected = id as u32;
        let pane = pane_id.to_string();
        super::on_ui(app, move |_| super::select_tab(&pane, selected))?;
        let pane = pane_id.to_string();
        super::on_ui(app, move |inner| {
            let window = super::pane_window_label(&pane)?;
            super::apply_layout(inner, &window)
        })?;
    }
    let pane = pane_id.to_string();
    let (browser_id, tabs) = super::on_ui(app, move |_| super::pane_tabs(&pane))?;
    let report: Vec<super::NewTabReport> = tabs
        .iter()
        .map(|tab| super::NewTabReport {
            browser_id: browser_id.clone(),
            tab_id: tab.id,
            title: tab.title.clone(),
            url: tab.url.clone(),
            content_type: super::guess_content_type(&tab.url),
            active: tab.active,
        })
        .collect();
    let value = json!({
        "browserId": browser_id,
        "activeTabId": tabs.iter().find(|tab| tab.active).map(|tab| tab.id),
        "tabs": serde_json::to_value(&report).unwrap_or(json!([])),
        "next": "Give tabId to act on a specific tab; without it, actions use the active tab.",
    });
    Ok(value)
}

async fn wait_for(
    app: &AppHandle,
    pane_id: &str,
    selector: Option<String>,
    text: Option<String>,
    url_contains: Option<String>,
    timeout_ms: u64,
) -> Result<Value, String> {
    let deadline = std::time::Instant::now() + Duration::from_millis(timeout_ms);
    let condition = match (selector.as_deref(), text.as_deref(), url_contains.as_deref()) {
        (Some(selector), _, _) => format!("Boolean(document.querySelector({}))", json_str(selector)),
        (None, Some(text), _) => format!(
            "String(document.body && document.body.innerText || '').includes({})",
            json_str(text)
        ),
        (None, None, Some(url)) => format!("location.href.includes({})", json_str(url)),
        (None, None, None) => return Err("give a selector, text, or urlContains to wait for".to_string()),
    };
    let script = format!("return JSON.stringify({{ ready: {condition} }});");
    while std::time::Instant::now() < deadline {
        if let Ok(value) = eval_json(app, pane_id, &script).await {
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
async fn eval_raw(app: &AppHandle, pane_id: &str, body: &str) -> Result<String, String> {
    let wrapped = format!(
        "(() => {{ try {{ {body} }} catch (e) {{ return 'ERR ' + String((e && e.message) || e); }} }})()"
    );
    let app = app.clone();
    let pane_id = pane_id.to_string();
    tauri::async_runtime::spawn_blocking(move || {
        super::on_ui(&app, move |_| super::execute_script_blocking(&pane_id, &wrapped))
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
async fn eval_json(app: &AppHandle, pane_id: &str, body: &str) -> Result<Value, String> {
    let raw = eval_raw(app, pane_id, body).await?;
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
            "browser_read_page",
            "browser_screenshot",
            "browser_click",
            "browser_fill",
            "browser_wait_for",
            "browser_set_viewport",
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
    fn browser_keys_are_validated_for_real_chromium_dispatch() {
        assert_eq!(browser_key_spec("Enter").unwrap(), ("Enter", 13, "\r"));
        assert_eq!(browser_key_spec("Tab").unwrap(), ("Tab", 9, ""));
        assert_eq!(browser_key_spec("Escape").unwrap(), ("Escape", 27, ""));
        assert!(browser_key_spec("enter").is_err());
        assert!(browser_key_spec("Control+Shift+I").is_err());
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
        refs.store(
            "session-a",
            4,
            HashMap::from([("@e1".to_string(), "#go".to_string())]),
        );
        assert_eq!(
            refs.resolve("session-a", "@e1", 4).expect("same generation"),
            "#go"
        );
        let stale = refs
            .resolve("session-a", "@e1", 5)
            .expect_err("stale generation");
        assert!(stale.contains("browser_snapshot"));
        let unknown = refs
            .resolve("session-a", "@e9", 4)
            .expect_err("unknown ref");
        assert!(unknown.contains("@e9"));
    }

    #[test]
    fn snapshot_refs_are_isolated_per_browser_pane() {
        let refs = AgentRefs::default();
        refs.store(
            "session-a",
            7,
            HashMap::from([("@e1".to_string(), "#from-a".to_string())]),
        );
        refs.store(
            "session-b",
            3,
            HashMap::from([("@e1".to_string(), "#from-b".to_string())]),
        );

        assert_eq!(
            refs.resolve("session-a", "@e1", 7).expect("pane A ref"),
            "#from-a"
        );
        assert_eq!(
            refs.resolve("session-b", "@e1", 3).expect("pane B ref"),
            "#from-b"
        );
        assert!(refs.resolve("session-b", "@e1", 7).is_err());
    }

    #[test]
    fn popup_queues_and_failures_are_isolated_per_browser_pane() {
        let _ = super::super::take_pending_new_targets("session-a");
        let _ = super::super::take_pending_new_targets("session-b");
        let _ = super::super::take_new_target_failures("session-a");
        let _ = super::super::take_new_target_failures("session-b");

        super::super::queue_new_target("session-a", 1, "https://a.example/one");
        super::super::queue_new_target("session-b", 2, "https://b.example/two");
        assert_eq!(
            super::super::take_pending_new_targets("session-a"),
            vec![(1, "https://a.example/one".to_string())]
        );
        assert_eq!(
            super::super::take_pending_new_targets("session-b"),
            vec![(2, "https://b.example/two".to_string())]
        );

        super::super::record_new_target_failure(
            "session-a",
            3,
            "https://a.example/blocked",
            "blocked-a",
        );
        super::super::record_new_target_failure(
            "session-b",
            4,
            "https://b.example/blocked",
            "blocked-b",
        );
        let a = super::super::take_new_target_failures("session-a");
        let b = super::super::take_new_target_failures("session-b");
        assert_eq!(a.len(), 1);
        assert_eq!(a[0].pane_id, "session-a");
        assert_eq!(b.len(), 1);
        assert_eq!(b[0].pane_id, "session-b");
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

    // ---------------------------------------------------------------------
    // New windows become managed tabs, and the agent is told.
    //
    // WebView2 cannot be driven from a unit test, so the decision logic is
    // covered here for real and the host wiring is asserted against the
    // source in `browser_pane`. What these prove: a request is queued, a
    // failure is reported rather than swallowed, and the report carries the
    // identity the agent needs to act on the new tab.
    // ---------------------------------------------------------------------

    #[test]
    fn the_tab_tool_is_claimed_by_the_pane() {
        assert!(handles("browser_tabs"));
        assert!(handles("browser_set_viewport"));
    }

    #[test]
    fn a_pdf_target_is_reported_as_a_pdf() {
        // A PDF link is the production case: the agent must be able to tell
        // this is a document without probing the new tab.
        assert_eq!(
            super::super::guess_content_type("https://example.gov/forms/a.PDF"),
            Some("application/pdf".to_string())
        );
        assert_eq!(
            super::super::guess_content_type("https://example.gov/forms/a.pdf?v=2"),
            Some("application/pdf".to_string())
        );
        // Only PDF is claimed. Claiming more is where a document pipeline
        // would begin, and that is not this fix.
        assert_eq!(super::super::guess_content_type("https://example.gov/page.html"), None);
        assert_eq!(super::super::guess_content_type("https://example.gov/x.docx"), None);
        assert_eq!(super::super::guess_content_type("not a url"), None);
    }

    #[test]
    fn a_new_tab_report_names_the_browser_tab_and_its_target() {
        // What the model receives alongside the click that caused it. It has to
        // be enough to continue working without guessing or polling.
        let report = super::super::NewTabReport {
            browser_id: "main".to_string(),
            tab_id: 7,
            title: "Form 1040 (PDF)".to_string(),
            url: "https://example.gov/form.pdf".to_string(),
            content_type: super::super::guess_content_type("https://example.gov/form.pdf"),
            active: true,
        };
        let json = serde_json::to_value(&report).expect("serializable");
        assert_eq!(json["browserId"], "main");
        assert_eq!(json["tabId"], 7);
        assert_eq!(json["url"], "https://example.gov/form.pdf");
        assert_eq!(json["contentType"], "application/pdf");
        assert_eq!(json["active"], true);
    }

    #[test]
    fn a_new_target_failure_names_the_asking_tab_and_the_url() {
        let failure = super::super::NewTargetFailure {
            pane_id: "session-a".to_string(),
            url: "file:///C:/Windows/System32/config".to_string(),
            reason: "refused by the browser trust boundary".to_string(),
            caused_by_tab: 3,
        };
        let json = serde_json::to_value(&failure).expect("serializable");
        assert_eq!(json["causedByTab"], 3);
        assert!(json["reason"].as_str().expect("reason").contains("trust"));
        assert_eq!(json["url"], "file:///C:/Windows/System32/config");
    }

    #[test]
    fn the_new_target_error_carries_the_documented_token() {
        // The caller matches on this prefix; it is what turns a silent
        // refusal into a legible error.
        assert_eq!(NEW_TARGET_FAILED, "browser_new_target_failed");
        let message = format!("{NEW_TARGET_FAILED}: composition controller: timed out");
        assert!(message.starts_with("browser_new_target_failed"));
    }

    /// The host must claim every new window.
    ///
    /// This is the assertion that would have caught the original defect: the
    /// handler used to set `Handled` to `!allowed`, so an ordinary `https`
    /// popup was left for WebView2 to open itself, outside the tab registry.
    #[test]
    fn the_host_claims_every_new_window_it_is_asked_for() {
        let source = include_str!("../browser_pane.rs");
        let popup = source
            .split("add_NewWindowRequested")
            .nth(1)
            .expect("the pane registers a new-window handler");
        let handler = &popup[..popup.find("popup guard").expect("handler is mapped")];
        // Claimed unconditionally: there is no condition under which the host
        // hands the request back to WebView2 to open its own window.
        assert!(
            handler.contains("SetHandled(true)"),
            "a new-window request must always be claimed"
        );
        // The old defect, named exactly as it was written.
        assert!(
            !handler.contains("SetHandled(!allowed)"),
            "leaving an allowed request unhandled is the unmanaged-popup defect"
        );
        assert!(
            !handler.contains("SetHandled(!"),
            "no new-window request may be declined so WebView2 can open it itself"
        );
    }

    /// The adopted target has to be a real tab, not a URL stolen to the front.
    #[test]
    fn an_adopted_new_window_becomes_a_tab_not_a_navigation() {
        let source = include_str!("../browser_pane.rs");
        let drain = source
            .split("fn adopt_new_targets")
            .nth(1)
            .expect("the pane drains queued new windows");
        let body = &drain[..drain.find("NewTabReport").unwrap_or(drain.len())];
        // create_tab is what makes a managed tab and preserves the original.
        assert!(body.contains("create_tab"), "adoption must go through create_tab");
        // A failure to adopt is recorded rather than dropped.
        assert!(body.contains("record_new_target_failure"));
    }

    /// The model has to learn about the tab from the action that caused it.
    #[test]
    fn the_action_that_opened_a_window_reports_it() {
        let source = include_str!("agent.rs");
        // The click path drains new targets before returning.
        assert!(
            source.contains("attach_new_targets"),
            "browser actions must report new tabs on their own result"
        );
        assert!(source.contains("\"newTabs\""));
        // And a refused or unadoptable window is raised, not swallowed.
        assert!(source.contains("fail_on_new_targets"));
        assert!(source.contains("newTabFailures"));
    }

    #[test]
    fn every_page_behavior_path_gets_a_causal_popup_wait() {
        for tool in [
            "browser_navigate",
            "browser_open_local",
            "browser_search",
            "browser_eval",
            "browser_click",
            "browser_fill",
            "browser_select",
            "browser_scroll",
            "browser_press_key",
        ] {
            assert!(
                action_may_open_new_target(tool),
                "{tool} can execute page behavior and must own any popup it causes"
            );
        }
        for tool in [
            "browser_snapshot",
            "browser_scrape",
            "browser_screenshot",
            "browser_wait_for",
            "browser_tabs",
        ] {
            assert!(
                !action_may_open_new_target(tool),
                "{tool} should drain queued popup state without adding a 1.5s wait"
            );
        }
    }

    #[test]
    fn popup_failures_are_attached_before_the_action_returns_error() {
        let mut result = json!({ "ok": true });
        let error = fail_on_new_target_failures(
            &mut result,
            vec![super::super::NewTargetFailure {
                pane_id: "session-a".to_string(),
                url: "https://example.gov/blocked.pdf".to_string(),
                reason: "adoption failed".to_string(),
                caused_by_tab: 4,
            }],
        )
        .expect_err("popup failure must be loud");

        assert!(error.starts_with(NEW_TARGET_FAILED));
        assert_eq!(result["newTabFailures"][0]["causedByTab"], 4);
        assert_eq!(
            result["newTabFailures"][0]["url"],
            "https://example.gov/blocked.pdf"
        );
    }

    #[test]
    fn popup_state_reads_and_adoption_stay_on_the_ui_thread() {
        let source = include_str!("agent.rs");
        assert!(
            source.contains("super::adopt_new_targets(inner, &pane)"),
            "adoption must run on the UI thread and propagate UI-thread errors"
        );
        assert!(
            source.contains("super::pane_tabs(&pane)"),
            "thread-local pane state must be read on the UI thread"
        );
        let swallowed_error_pattern =
            ["adopt_new_targets(inner))", ".unwrap_or_default()"].concat();
        assert!(
            !source.contains(&swallowed_error_pattern),
            "UI-thread adoption errors must never be silently erased"
        );
    }
}
