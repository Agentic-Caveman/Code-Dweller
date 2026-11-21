//! WebView2's original editing commands presented by Code Dweller's own UI.
//! The host never synthesizes clipboard/spelling commands: it returns the
//! selected CommandId to the same deferred ContextMenuRequested event.
//! COM values stay on the WebView2 UI apartment, never in Tauri shared state.
use std::{cell::RefCell, sync::atomic::{AtomicBool, AtomicU64, Ordering}, time::Duration};

use serde::Serialize;
use tauri::{Emitter, Manager};
use webview2_com::{ContextMenuRequestedEventHandler, Microsoft::Web::WebView2::Win32::{
    ICoreWebView2ContextMenuItemCollection, ICoreWebView2ContextMenuRequestedEventArgs,
    ICoreWebView2Deferral, ICoreWebView2_11,
    COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND, COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND_CHECK_BOX,
    COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND_COMMAND, COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND_RADIO,
    COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND_SEPARATOR, COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND_SUBMENU,
}};
use windows::core::{Interface, PWSTR, BOOL};

pub const EVENT: &str = "composer-native-context-menu";
static NEXT_ID: AtomicU64 = AtomicU64::new(1);
static UI_READY: AtomicBool = AtomicBool::new(false);

struct Pending {
    id: u64,
    args: ICoreWebView2ContextMenuRequestedEventArgs,
    deferral: ICoreWebView2Deferral,
    commands: Vec<i32>,
}

thread_local! { static PENDING: RefCell<Option<Pending>> = const { RefCell::new(None) }; }

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NativeMenuItem {
    id: i32,
    name: String,
    label: String,
    shortcut: String,
    kind: &'static str,
    enabled: bool,
    checked: bool,
    children: Vec<NativeMenuItem>,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct NativeMenuRequest { id: u64, items: Vec<NativeMenuItem> }

fn kind_name(kind: COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND) -> &'static str {
    if kind == COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND_SEPARATOR { "separator" }
    else if kind == COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND_SUBMENU { "submenu" }
    else if kind == COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND_CHECK_BOX { "checkbox" }
    else if kind == COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND_RADIO { "radio" }
    else if kind == COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND_COMMAND { "command" }
    else { "command" }
}

// An SDK menu is recursive and dynamic (including spelling replacements).
// Keep its order and native IDs, and bound untrusted or malformed collections.
unsafe fn describe_items(
    collection: &ICoreWebView2ContextMenuItemCollection,
    depth: usize,
    commands: &mut Vec<i32>,
) -> Vec<NativeMenuItem> {
    if depth > 6 { return Vec::new(); }
    let mut count = 0;
    if unsafe { collection.Count(&mut count) }.is_err() { return Vec::new(); }
    let mut items = Vec::new();
    for index in 0..count.min(100) {
        let Ok(item) = (unsafe { collection.GetValueAtIndex(index) }) else { continue };
        let mut kind = COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND_COMMAND;
        let mut id = -1;
        let mut enabled = BOOL(0);
        let mut checked = BOOL(0);
        let mut label = PWSTR::null();
        let mut name = PWSTR::null();
        let mut shortcut = PWSTR::null();
        unsafe {
            let _ = item.Kind(&mut kind);
            let _ = item.CommandId(&mut id);
            let _ = item.IsEnabled(&mut enabled);
            let _ = item.IsChecked(&mut checked);
            let _ = item.Label(&mut label);
            let _ = item.Name(&mut name);
            let _ = item.ShortcutKeyDescription(&mut shortcut);
        }
        let children = if kind == COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND_SUBMENU {
            unsafe { item.Children() }.ok()
                .map(|collection| unsafe { describe_items(&collection, depth + 1, commands) })
                .unwrap_or_default()
        } else { Vec::new() };
        if kind != COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND_SEPARATOR
            && kind != COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND_SUBMENU && enabled.as_bool() {
            commands.push(id);
        }
        items.push(NativeMenuItem {
            id, name: webview2_com::take_pwstr(name), label: webview2_com::take_pwstr(label),
            shortcut: webview2_com::take_pwstr(shortcut),
            kind: kind_name(kind), enabled: enabled.as_bool(), checked: checked.as_bool(), children,
        });
    }
    items
}

/// WebView2 has a confirmed SDK limitation: spell-check items may have empty
/// labels despite their command IDs being valid. Never render blank, clickable
/// correction rows. Instead let WebView2 paint its own menu for that gesture,
/// retaining spelling replacements and every other native action.
fn requires_native_menu(items: &[NativeMenuItem]) -> bool {
    items.iter().any(|item| {
        (item.kind != "separator" && item.kind != "submenu"
            && item.label.trim().is_empty()) || requires_native_menu(&item.children)
    })
}

fn finish(id: u64, command_id: Option<i32>, use_native: bool) -> Result<(), String> {
    PENDING.with(|state| {
        let mut pending = state.borrow_mut();
        if pending.as_ref().is_none_or(|item| item.id != id) { return Ok(()); }
        let menu = pending.take().unwrap();
        unsafe {
            if let Some(command) = command_id {
                if !menu.commands.contains(&command) {
                    let _ = menu.args.SetHandled(true);
                    let _ = menu.deferral.Complete();
                    return Err("Native context command is not in the requested menu".into());
                }
                if let Err(error) = menu.args.SetSelectedCommandId(command) {
                    let _ = menu.args.SetHandled(true);
                    let _ = menu.deferral.Complete();
                    return Err(format!("select WebView2 context command: {error}"));
                }
            }
            let handled = menu.args.SetHandled(!use_native);
            let completed = menu.deferral.Complete();
            handled.map_err(|error| error.to_string())?;
            completed.map_err(|error| error.to_string())?;
        }
        Ok(())
    })
}

pub fn install(window: &tauri::WebviewWindow) -> Result<(), String> {
    let app = window.app_handle().clone();
    window.with_webview(move |platform| {
        let result = (|| -> Result<(), String> {
            // SAFETY: with_webview and the callback run on WebView2's UI thread.
            unsafe {
                let core = platform.controller().CoreWebView2().map_err(|error| error.to_string())?;
                let core11 = core.cast::<ICoreWebView2_11>().map_err(|error| error.to_string())?;
                let handler_app = app.clone();
                let mut token = 0;
                core11.add_ContextMenuRequested(
                    &ContextMenuRequestedEventHandler::create(Box::new(move |_sender, args| {
                        let Some(args) = args else { return Ok(()); };
                        let Ok(target) = args.ContextMenuTarget() else { return Ok(()) };
                        let mut editable = BOOL(0);
                        if !UI_READY.load(Ordering::Relaxed)
                            || target.IsEditable(&mut editable).is_err() || !editable.as_bool() {
                            return Ok(());
                        }
                        let Ok(collection) = args.MenuItems() else { return Ok(()) };
                        let Ok(deferral) = args.GetDeferral() else { return Ok(()) };
                        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
                        let mut commands = Vec::new();
                        let items = describe_items(&collection, 0, &mut commands);
                        if items.is_empty() { let _ = deferral.Complete(); return Ok(()) }
                        if requires_native_menu(&items) {
                            // No deferred custom menu: original WebView2 menu
                            // owns this request and keeps the spelling labels.
                            let _ = deferral.Complete();
                            return Ok(());
                        }
                        PENDING.with(|state| {
                            if let Some(previous) = state.borrow_mut().replace(Pending {
                                id, args: args.clone(), deferral, commands,
                            }) {
                                let _ = previous.args.SetHandled(true);
                                let _ = previous.deferral.Complete();
                            }
                        });
                        args.SetHandled(true)?;
                        if handler_app.emit_to("main", EVENT, NativeMenuRequest { id, items }).is_err() {
                            let _ = finish(id, None, true);
                        } else {
                            // An unmounted/reloaded UI must never leave WebView2's
                            // deferral pending forever. Never choose a command on timeout.
                            let expiry_app = handler_app.clone();
                            tauri::async_runtime::spawn(async move {
                                tokio::time::sleep(Duration::from_secs(45)).await;
                                let _ = expiry_app.run_on_main_thread(move || {
                                    // Restore WebView2's original menu when the
                                    // custom frontend never completes the request.
                                    let _ = finish(id, None, true);
                                });
                            });
                        }
                        Ok(())
                    })),
                    &mut token,
                ).map_err(|error| error.to_string())?;
                Ok(())
            }
        })();
        if let Err(error) = result { eprintln!("[composer-native-menu] setup: {error}"); }
    }).map_err(|error| error.to_string())
}

#[tauri::command]
pub fn context_menu_native_ready(webview: tauri::Webview, ready: bool) -> Result<(), String> {
    if webview.label() != "main" {
        return Err("Only the main app UI can register its composer context menu".into());
    }
    UI_READY.store(ready, Ordering::Relaxed);
    Ok(())
}

#[tauri::command]
pub async fn context_menu_native_reply(
    webview: tauri::Webview,
    id: u64,
    command_id: Option<i32>,
    use_native: bool,
) -> Result<(), String> {
    if webview.label() != "main" {
        return Err("Native composer context menu is only available in the main app UI".into());
    }
    let (tx, rx) = tokio::sync::oneshot::channel();
    webview.with_webview(move |_| {
        let _ = tx.send(finish(id, command_id, use_native));
    }).map_err(|error| error.to_string())?;
    tokio::time::timeout(Duration::from_secs(3), rx)
        .await.map_err(|_| "WebView2 context-menu reply timed out".to_string())?
        .map_err(|_| "WebView2 context-menu reply cancelled".to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn native_item_kinds_are_never_guessed_from_labels() {
        assert_eq!(kind_name(COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND_SUBMENU), "submenu");
        assert_eq!(kind_name(COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND_SEPARATOR), "separator");
        assert_eq!(kind_name(COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND_RADIO), "radio");
    }

    #[test]
    fn blank_webview2_spellcheck_labels_fall_back_to_native_context_menu() {
        fn item(name: &str, label: &str, kind: &'static str, children: Vec<NativeMenuItem>) -> NativeMenuItem {
            NativeMenuItem { id: 1, name: name.into(), label: label.into(), shortcut: String::new(),
                kind, enabled: true, checked: false, children }
        }
        let spellcheck = item("spellCheck", "", "command", vec![]);
        let paste = item("paste", "&Paste", "command", vec![]);
        assert!(requires_native_menu(&[spellcheck]));
        assert!(requires_native_menu(&[item("moreTools", "More too&ls", "submenu", vec![
            item("spellCheck", "", "command", vec![]),
        ])]));
        assert!(!requires_native_menu(&[paste, item("other", "", "separator", vec![])]));
    }
}
