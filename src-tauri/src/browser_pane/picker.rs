//! Element picker for the composition-hosted browser.
//!
//! Same contract as the original: hover highlighting is drawn *inside* the page
//! so it is unaffected by which surface composites on top, and only the click
//! that commits a selection crosses the bus. The page may say which element was
//! picked and nothing more — every field of the record is rebuilt by
//! re-querying the live DOM, and a pick whose generation no longer matches is
//! dropped rather than resolved against a different document.
//!
//! The bus is exclusively ours. This webview is not a Tauri webview, so wry
//! never attaches its IPC handler to it — no shared traffic, and no injected
//! console noise from messages it cannot parse.

use super::{on_ui, with_active_tab, with_pane, with_pane_mut};
use super::page_picker::{picker_script, RawPick, MAX_MESSAGE_BYTES, MAX_SELECTOR_CHARS};
use crate::commands::{CommandError, CommandResult};
use serde::Serialize;
use tauri::{AppHandle, Emitter};
use webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2;
use windows::core::{HSTRING, PCWSTR};

pub(crate) const PICK_MARKER: &str = "__codeDwellerPick";
pub const PICKED_EVENT: &str = "browser-pane-element-picked";

/// The authoritative record, assembled from the live DOM.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PickedElement {
    pub pane_id: String,
    /// The generation the click actually happened on — never restamped with
    /// whatever is current after resolution.
    pub generation: u64,
    pub url: Option<String>,
    pub selector: String,
    pub tag: String,
    pub role: String,
    pub name: String,
    pub credential: bool,
    pub submit_like: bool,
    pub rect: serde_json::Value,
    /// Bounded `<span class="w2">…</span>` summary for the chat chip.
    pub html: String,
    pub resolved: bool,
}

/// Register our own message handler on this tab's webview. Called once per tab.
pub(crate) fn attach_bus(
    app: &AppHandle,
    core: &ICoreWebView2,
    pane_id: &str,
) -> Result<(), String> {
    use webview2_com::WebMessageReceivedEventHandler;

    let app = app.clone();
    let pane_id = pane_id.to_string();
    // SAFETY: UI thread; the handler fires on the same thread.
    unsafe {
        let mut token = Default::default();
        core.add_WebMessageReceived(
            &WebMessageReceivedEventHandler::create(Box::new(move |_sender, args| {
                let Some(args) = args else { return Ok(()) };
                let mut raw = windows::core::PWSTR::null();
                // Non-string messages are not ours.
                if args.TryGetWebMessageAsString(&mut raw).is_err() {
                    return Ok(());
                }
                let message = webview2_com::take_pwstr(raw);
                // One bus, three consumers, each claiming only its own
                // traffic; whatever none of them recognise reaches the picker.
                if !super::ink::accept_message(&app, &pane_id, &message)
                    && !super::menu::accept_message(&app, &pane_id, &message)
                {
                    accept_message(&app, &pane_id, &message);
                }
                Ok(())
            })),
            &mut token,
        )
        .map_err(|error| format!("web message bus: {error}"))?;
    }
    Ok(())
}

/// Screen a raw message and, if it is a valid pick on the current generation,
/// resolve it against the live DOM.
fn accept_message(app: &AppHandle, pane_id: &str, raw: &str) {
    // Bound and screen before parsing; the page controls this string.
    if raw.len() > MAX_MESSAGE_BYTES || !raw.contains(PICK_MARKER) {
        return;
    }
    // Picker mode is the gate: a page cannot volunteer a selection unprompted.
    let armed = with_pane(pane_id, |pane| Ok(pane.picker_active)).unwrap_or(false);
    if !armed {
        return;
    }
    let pick = match serde_json::from_str::<RawPick>(raw) {
        Ok(value) => value,
        Err(_) => {
            return;
        }
    };
    if pick.selector.is_empty() || pick.selector.chars().count() > MAX_SELECTOR_CHARS {
        return;
    }

    let current = with_pane(pane_id, |pane| Ok(pane.generation)).unwrap_or(0);
    // The click happened on the generation baked in at arming. If the page has
    // navigated since, that click refers to a document that no longer exists.
    if pick.generation != current {
        let _ = app.emit(
            PICKED_EVENT,
            serde_json::json!({
                "paneId": pane_id,
                "resolved": false,
                "error": "the page changed before that selection could be resolved",
            }),
        );
        return;
    }

    // One pick per arming.
    let _ = with_pane_mut(pane_id, |pane| {
        pane.picker_active = false;
        Ok(())
    });

    // Resolution runs ExecuteScript and pumps the message loop, which cannot
    // happen inside a WebView2 event handler — re-entering the loop from the
    // callback deadlocks. Queue it so it runs once this handler has returned.
    // Hop off the UI thread first: `run_on_main_thread` called *from* the main
    // thread runs inline, which would put us straight back inside the handler.
    let queued = app.clone();
    let selector = pick.selector.clone();
    let html = pick.html.clone();
    let generation = pick.generation;
    let pane_id = pane_id.to_string();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(40)).await;
        let pane_for_ui = pane_id.clone();
        let outcome = super::on_ui(&queued, move |app| {
            Ok(resolve(app, &pane_for_ui, &selector, generation, &html))
        });
        match outcome {
            Ok(Ok(record)) => {
                let _ = queued.emit(PICKED_EVENT, record);
            }
            Ok(Err(error)) | Err(error) => {
                let _ = queued.emit(
                    PICKED_EVENT,
                    serde_json::json!({ "paneId": pane_id, "resolved": false, "error": error }),
                );
            }
        }
    });
}

/// Rebuild the record from the DOM as it is now, reusing the shared element
/// model so the picker cannot drift from what the agent sees.
fn resolve(
    _app: &AppHandle,
    pane_id: &str,
    selector: &str,
    picked_generation: u64,
    html: &str,
) -> Result<PickedElement, String> {
    let encoded = serde_json::to_string(selector).map_err(|error| error.to_string())?;
    let script = format!(
        "(() => {{ try {{\
           const el = document.querySelector({encoded});\
           if (!el) return JSON.stringify({{ resolved: false }});\
           const model = {model};\
           let hit = {{}};\
           for (const entry of model) {{\
             try {{ if (document.querySelector(entry.selector) === el) {{ hit = entry; break; }} }}\
             catch (err) {{ /* skip unusable selector */ }}\
           }}\
           const r = el.getBoundingClientRect();\
           return JSON.stringify({{\
             resolved: true,\
             url: location.href,\
             tag: el.tagName.toLowerCase(),\
             role: hit.role || el.getAttribute('role') || el.tagName.toLowerCase(),\
             name: hit.name || String(el.innerText || el.value || '').trim().slice(0, 200),\
             credential: Boolean(hit.credential),\
             submitLike: Boolean(hit.submitLike),\
             rect: {{ x: r.left, y: r.top, width: r.width, height: r.height }}\
           }});\
         }} catch (e) {{ return JSON.stringify({{ resolved: false }}); }} }})()",
        model = crate::browser_controller::SNAPSHOT_ELEMENTS_SCRIPT,
    );

    let raw = super::execute_script_blocking(pane_id, &script)?;
    // ExecuteScript returns the JSON-serialized return value, so our JSON
    // string arrives double-encoded.
    let outer: serde_json::Value =
        serde_json::from_str(&raw).map_err(|error| format!("decode: {error}"))?;
    let inner = outer
        .as_str()
        .map(str::to_string)
        .unwrap_or_else(|| "{}".to_string());
    let value: serde_json::Value = serde_json::from_str(&inner).unwrap_or_default();

    // Re-check after the round trip: navigation can land mid-resolution.
    let now = with_pane(pane_id, |pane| Ok(pane.generation)).unwrap_or(0);
    if now != picked_generation {
        return Err("the page changed before that selection could be resolved".to_string());
    }

    let text = |key: &str| {
        value
            .get(key)
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_string()
    };
    let flag = |key: &str| {
        value
            .get(key)
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false)
    };

    Ok(PickedElement {
        pane_id: pane_id.to_string(),
        generation: picked_generation,
        url: value.get("url").and_then(serde_json::Value::as_str).map(str::to_string),
        selector: selector.to_string(),
        tag: text("tag"),
        role: text("role"),
        name: text("name"),
        credential: flag("credential"),
        submit_like: flag("submitLike"),
        rect: value.get("rect").cloned().unwrap_or(serde_json::Value::Null),
        html: html.chars().take(600).collect(),
        resolved: flag("resolved"),
    })
}

/// Arm or disarm the picker on the active tab.
#[tauri::command]
pub async fn browser_pane_set_picker(
    app: AppHandle,
    pane_id: String,
    active: bool,
) -> CommandResult<()> {
    on_ui(&app, move |_| {
        let generation = with_pane_mut(&pane_id, |pane| {
            pane.picker_active = active;
            Ok(pane.generation)
        })?;
        let script = if active {
            // Generation baked in at arming; navigation destroys the injected
            // script with the document, so a click can only ever report the
            // generation it happened on.
            picker_script(generation)
        } else {
            "(() => { if (window.__cdPickerTeardown) window.__cdPickerTeardown(); \
             window.__cdPickerActive = false; return 'off'; })()"
                .to_string()
        };
        with_active_tab(&pane_id, |core| {
            let text = HSTRING::from(script.as_str());
            // SAFETY: UI thread.
            unsafe {
                core.ExecuteScript(PCWSTR(text.as_ptr()), None)
                    .map_err(|error| format!("picker: {error}"))
            }
        })
    })
    .map_err(CommandError::BrowserFailed)
}
