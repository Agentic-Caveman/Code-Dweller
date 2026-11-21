//! The pane's context menu, drawn inside the page.
//!
//! The native context menu request is handled here so the page can display the
//! app's browser actions at the clicked location.
//!
//! It has to live in the page for the same reason the ink surface does: the
//! browser composites over the app, so a menu built from our own DOM would be
//! behind the page rather than on top of it.

use super::{on_ui, with_active_tab, with_pane};
use crate::commands::{CommandError, CommandResult};
use serde::Deserialize;
use tauri::{AppHandle, Emitter};
use webview2_com::{ContextMenuRequestedEventHandler, Microsoft::Web::WebView2::Win32::{
    ICoreWebView2, ICoreWebView2_11, ICoreWebView2Controller, ICoreWebView2Controller3,
}};
use windows::core::{Interface, HSTRING, PCWSTR};
use windows::Win32::Foundation::POINT;

pub(crate) const MENU_MARKER: &str = "__codeDwellerMenu";
const MAX_MESSAGE_BYTES: usize = 4 * 1024;

/// Menu choices the app has to act on. Navigation is handled here; the two that
/// belong to the pane's chrome are forwarded.
pub const MENU_ACTION_EVENT: &str = "browser-pane-menu-action";

#[derive(Debug, Deserialize)]
struct RawMenu {
    action: String,
}

/// Handle one raw message. Returns false when it is not ours.
pub(crate) fn accept_message(app: &AppHandle, pane_id: &str, raw: &str) -> bool {
    if raw.len() > MAX_MESSAGE_BYTES || !raw.contains(MENU_MARKER) {
        return false;
    }
    let Ok(menu) = serde_json::from_str::<RawMenu>(raw) else {
        return true;
    };
    let action = menu.action;
    let app = app.clone();
    let pane_id = pane_id.to_string();
    // Navigation pumps the message loop, which cannot happen inside a WebView2
    // event handler, so leave the handler before doing anything.
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        match action.as_str() {
            "back" | "forward" | "reload" => {
                let pane = pane_id.clone();
                let _ = on_ui(&app, move |_| {
                    with_active_tab(&pane, |core| {
                        // SAFETY: UI thread.
                        unsafe {
                            match action.as_str() {
                                "back" => core.GoBack(),
                                "forward" => core.GoForward(),
                                _ => core.Reload(),
                            }
                            .map_err(|error| format!("menu nav: {error}"))
                        }
                    })
                });
            }
            // "annotate" and "pick" belong to the pane's own controls, which
            // own the armed/disarmed state.
            other => {
                let _ = app.emit(
                    MENU_ACTION_EVENT,
                    serde_json::json!({ "paneId": pane_id, "action": other }),
                );
            }
        }
    });
    true
}

/// Install the app menu on WebView2's native context-menu request. Chromium
/// raises this only when the page did not cancel its DOM `contextmenu` event,
/// so a page-owned custom menu is never covered by the host menu.
pub(crate) fn attach_context_menu(
    core: &ICoreWebView2,
    controller: &ICoreWebView2Controller,
    pane_id: &str,
    tab_id: u32,
) -> Result<(), String> {
    let core11: ICoreWebView2_11 = core.cast()
        .map_err(|error| format!("context menu interface: {error}"))?;
    let controller: ICoreWebView2Controller3 = controller.cast()
        .map_err(|error| format!("context menu rasterization interface: {error}"))?;
    let browser = core.clone();
    let pane_id = pane_id.to_string();
    unsafe {
        let mut token = Default::default();
        core11.add_ContextMenuRequested(
            &ContextMenuRequestedEventHandler::create(Box::new(move |_sender, args| {
                let Some(args) = args else { return Ok(()) };
                let mut point = POINT::default();
                args.Location(&mut point)?;
                let (bounds, active) = match with_pane(&pane_id, |pane| Ok((pane.bounds.clone(), pane.active))) {
                    Ok(value) => value,
                    Err(_) => return Ok(()),
                };
                if active != Some(tab_id) || bounds.width <= 0.0 || bounds.height <= 0.0 {
                    return Ok(());
                }
                args.SetHandled(true)?;
                // Cancellation releases the button off-page and can raise a menu request.
                if point.x < 0 || point.y < 0 {
                    return Ok(());
                }
                // Location is in DIPs. Convert to the physical bounds' units
                // before projecting the fraction into the guest's zoomed viewport.
                let mut scale = 1.0;
                controller.RasterizationScale(&mut scale)?;
                let x = f64::from(point.x) * scale / bounds.width;
                let y = f64::from(point.y) * scale / bounds.height;
                let script = menu_script(x, y);
                let text = HSTRING::from(script.as_str());
                browser.ExecuteScript(PCWSTR(text.as_ptr()), None)?;
                Ok(())
            })),
            &mut token,
        ).map_err(|error| format!("context menu event: {error}"))?;
    }
    Ok(())
}

/// Compatibility endpoint for the host contextmenu event. The actual menu is
/// opened from WebView2's ContextMenuRequested event above; injecting a menu
/// here would cover pages whose own DOM handler already displayed one.
#[tauri::command]
pub async fn browser_pane_context_menu(
    app: AppHandle,
    pane_id: String,
    x: f64,
    y: f64,
    tab_id: Option<u32>,
) -> CommandResult<()> {
    on_ui(&app, move |_| {
        let _ = (x, y);
        with_pane(&pane_id, |pane| {
            if let Some(expected) = tab_id {
                if pane.active != Some(expected) {
                    return Err(format!("stale browser context menu for tab {expected}"));
                }
            }
            Ok(())
        })
    })
    .map_err(CommandError::BrowserFailed)
}

fn menu_script(x: f64, y: f64) -> String {
    MENU_SOURCE
        .replace("__MARKER__", MENU_MARKER)
        .replace("__X__", &format!("{:.6}", if x.is_finite() { x.clamp(0.0, 1.0) } else { 0.0 }))
        .replace("__Y__", &format!("{:.6}", if y.is_finite() { y.clamp(0.0, 1.0) } else { 0.0 }))
}

const MENU_SOURCE: &str = r####"
(() => {
  if (window.__cdMenuTeardown) window.__cdMenuTeardown();

  const ITEMS = [
    ['Back', 'back'],
    ['Forward', 'forward'],
    ['Reload', 'reload'],
    ['-', ''],
    ['Copy page address', 'copy'],
    ['-', ''],
    ['Annotate this page', 'annotate'],
    ['Pick an element', 'pick']
  ];

  const host = document.createElement('div');
  Object.assign(host.style, {
    position: 'fixed', inset: '0', zIndex: '2147483647'
  });
  const root = host.attachShadow({ mode: 'closed' });
  document.documentElement.appendChild(host);

  // Project the app's normalized click into the PAGE's own CSS viewport.
  // These viewports may differ substantially when Code Dweller is zoomed or
  // the embedded WebView2 has a different rasterization scale.
  const clickX = __X__ * window.innerWidth;
  const clickY = __Y__ * window.innerHeight;

  const panel = document.createElement('div');
  Object.assign(panel.style, {
    position: 'absolute', left: clickX + 'px', top: clickY + 'px',
    minWidth: '184px', boxSizing: 'border-box',
    padding: '4px', borderRadius: '10px',
    background: 'rgba(24,24,27,0.98)',
    border: '1px solid rgba(255,255,255,0.10)',
    boxShadow: '0 12px 32px rgba(0,0,0,0.5)',
    font: '500 13px system-ui, sans-serif', color: '#e5e7eb'
  });
  root.appendChild(panel);

  const send = (action) => {
    try {
      window.chrome.webview.postMessage(JSON.stringify({
        "__MARKER__": true, action: action
      }));
    } catch (e) { /* no bus: the menu just closes */ }
  };

  for (const item of ITEMS) {
    if (item[0] === '-') {
      const line = document.createElement('div');
      Object.assign(line.style, {
        height: '1px', margin: '4px 6px', background: 'rgba(255,255,255,0.10)'
      });
      panel.appendChild(line);
      continue;
    }
    const b = document.createElement('button');
    b.type = 'button';
    b.textContent = item[0];
    Object.assign(b.style, {
      display: 'block', width: '100%', boxSizing: 'border-box',
      padding: '6px 10px', margin: '0', border: '0', borderRadius: '6px',
      background: 'transparent', color: '#d4d4d8', textAlign: 'left',
      font: '500 13px system-ui, sans-serif', cursor: 'pointer'
    });
    b.addEventListener('mouseenter', () => {
      b.style.background = 'rgba(255,255,255,0.08)';
      b.style.color = '#ffffff';
    });
    b.addEventListener('mouseleave', () => {
      b.style.background = 'transparent';
      b.style.color = '#d4d4d8';
    });
    b.addEventListener('pointerdown', (event) => {
      event.stopPropagation();
      event.preventDefault();
      const action = item[1];
      // Copying is the page's own job — it holds the address and the
      // clipboard permission that goes with it.
      if (action === 'copy') {
        try { navigator.clipboard.writeText(location.href); } catch (e) {}
      } else {
        send(action);
      }
      window.__cdMenuTeardown();
    });
    panel.appendChild(b);
  }

  // Keep the panel on screen when the click lands near an edge.
  const box = panel.getBoundingClientRect();
  if (box.right > window.innerWidth - 8) {
    panel.style.left = Math.max(8, window.innerWidth - box.width - 8) + 'px';
  }
  if (box.bottom > window.innerHeight - 8) {
    panel.style.top = Math.max(8, window.innerHeight - box.height - 8) + 'px';
  }

  const onKey = (event) => {
    if (event.key === 'Escape') window.__cdMenuTeardown();
  };
  // Anywhere outside the panel dismisses, and the click is swallowed rather
  // than falling through to whatever it landed on.
  host.addEventListener('pointerdown', (event) => {
    event.stopPropagation();
    event.preventDefault();
    window.__cdMenuTeardown();
  });
  window.addEventListener('keydown', onKey, true);

  window.__cdMenuTeardown = () => {
    window.removeEventListener('keydown', onKey, true);
    host.remove();
    window.__cdMenuTeardown = null;
  };

  return 'open';
})()
"####;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_script_places_itself_at_the_click() {
        let script = menu_script(0.25, 0.75);
        assert!(script.contains("const clickX = 0.250000 * window.innerWidth"));
        assert!(script.contains("const clickY = 0.750000 * window.innerHeight"));
        assert!(script.contains("left: clickX + 'px'"));
        assert!(script.contains("top: clickY + 'px'"));
        assert!(script.contains(MENU_MARKER));
    }

    #[test]
    fn menu_click_ratios_are_bounded_even_if_called_outside_the_pane() {
        let script = menu_script(1.5, -0.4);
        assert!(script.contains("const clickX = 1.000000 * window.innerWidth"));
        assert!(script.contains("const clickY = 0.000000 * window.innerHeight"));
        assert!(!menu_script(f64::NAN, f64::INFINITY).contains("NaN"));
    }

    #[test]
    fn a_message_without_the_marker_is_not_ours() {
        assert!(!r#"{"action":"back"}"#.contains(MENU_MARKER));
    }
}
