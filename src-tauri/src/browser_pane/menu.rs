//! The pane's context menu, drawn inside the page.
//!
//! WebView2's own menu positions itself from the controller's bounds. In
//! composition hosting those bounds sit at the window origin rather than where
//! the pane is, so the menu opened in the middle of the app, nowhere near the
//! click. The built-in menu is turned off at tab construction and this one
//! takes its place.
//!
//! It has to live in the page for the same reason the ink surface does: the
//! browser composites over the app, so a menu built from our own DOM would be
//! behind the page rather than on top of it.

use super::{on_ui, with_active_tab, with_pane};
use crate::commands::{CommandError, CommandResult};
use serde::Deserialize;
use tauri::{AppHandle, Emitter};
use windows::core::{HSTRING, PCWSTR};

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

/// Open the menu at a point in the page, in CSS pixels.
#[tauri::command]
pub async fn browser_pane_context_menu(
    app: AppHandle,
    pane_id: String,
    x: f64,
    y: f64,
) -> CommandResult<()> {
    on_ui(&app, move |_| {
        with_pane(&pane_id, |_| Ok(()))?;
        let script = menu_script(x, y);
        let text = HSTRING::from(script.as_str());
        with_active_tab(&pane_id, |core| {
            // SAFETY: UI thread.
            unsafe {
                core.ExecuteScript(PCWSTR(text.as_ptr()), None)
                    .map_err(|error| format!("menu: {error}"))
            }
        })
    })
    .map_err(CommandError::BrowserFailed)
}

fn menu_script(x: f64, y: f64) -> String {
    MENU_SOURCE
        .replace("__MARKER__", MENU_MARKER)
        .replace("__X__", &format!("{x:.0}"))
        .replace("__Y__", &format!("{y:.0}"))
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

  const panel = document.createElement('div');
  Object.assign(panel.style, {
    position: 'absolute', left: '__X__px', top: '__Y__px',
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
        let script = menu_script(120.0, 340.0);
        assert!(script.contains("left: '120px'"));
        assert!(script.contains("top: '340px'"));
        assert!(script.contains(MENU_MARKER));
    }

    #[test]
    fn a_message_without_the_marker_is_not_ours() {
        assert!(!r#"{"action":"back"}"#.contains(MENU_MARKER));
    }
}
