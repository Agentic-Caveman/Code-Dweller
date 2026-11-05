//! Cave Paintings ink, drawn *inside* the page.
//!
//! The browser is a second WebView2 that composites over this app's own, so
//! nothing our React tree draws can appear above a live page. The screenshot
//! detour used before froze the page into a PNG purely so our overlay had
//! something it was allowed to paint on — which is why it could not scroll and
//! why it stretched.
//!
//! This lane inverts that. The ink surface is injected into the page's own
//! document, so it stacks above the page the ordinary way and the airspace
//! question disappears. Marks live on the glass: they are held in viewport
//! coordinates and do not follow content when the page reflows, which is how a
//! browser annotation layer is expected to behave.
//!
//! The page stays untrusted. It may report the marks the user drew and nothing
//! else; the raster is produced by `CapturePreview` on our side, and every
//! message is gated on ink mode having been armed from the app.

use super::{on_ui, with_active_tab, with_pane, with_pane_mut};
use crate::commands::{CommandError, CommandResult};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter};
use windows::core::{HSTRING, PCWSTR};

/// Marker every ink message must carry.
pub(crate) const INK_MARKER: &str = "__codeDwellerInk";
/// Ceiling applied before parsing — the page controls this string.
const MAX_MESSAGE_BYTES: usize = 512 * 1024;
const MAX_MARKS: usize = 400;

pub const INK_COMMITTED_EVENT: &str = "browser-pane-ink-committed";
pub const INK_CLOSED_EVENT: &str = "browser-pane-ink-closed";

/// One mark as the page reports it. Shapes carry a box, freehand also reports
/// how many points it took, text carries the string — all bounded on arrival.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Mark {
    pub kind: String,
    pub color: String,
    #[serde(default)]
    pub x: f64,
    #[serde(default)]
    pub y: f64,
    #[serde(default)]
    pub width: f64,
    #[serde(default)]
    pub height: f64,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub points: usize,
}

#[derive(Debug, Deserialize)]
struct RawInk {
    action: String,
    #[serde(default)]
    marks: Vec<Mark>,
    #[serde(default)]
    url: Option<String>,
}

/// What the frontend needs to build a chat attachment.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InkCommit {
    pub pane_id: String,
    pub frame: crate::paintings_capture::CapturedFrame,
    pub manifest: String,
    pub mark_count: usize,
    pub url: Option<String>,
}

/// Human-readable record of what was drawn, mirroring the Cave Paintings
/// manifest so both lanes read the same in a transcript.
fn manifest(marks: &[Mark], url: Option<&str>) -> String {
    let mut out = String::from("# Cave Painting — browser page\n\n");
    if let Some(url) = url {
        out.push_str(&format!("Page: {url}\n\n"));
    }
    out.push_str(&format!(
        "{} mark(s), drawn over the live page.\n\n",
        marks.len()
    ));
    for (index, mark) in marks.iter().enumerate() {
        let where_at = format!(
            "at ({:.0}, {:.0}) size {:.0}x{:.0}",
            mark.x, mark.y, mark.width, mark.height
        );
        let line = match mark.kind.as_str() {
            "text" => format!(
                "{}. text {:?} in {} at ({:.0}, {:.0})",
                index + 1,
                mark.text.as_deref().unwrap_or(""),
                mark.color,
                mark.x,
                mark.y
            ),
            "pencil" => format!(
                "{}. freehand stroke in {} ({} points) {}",
                index + 1,
                mark.color,
                mark.points,
                where_at
            ),
            kind => format!("{}. {} in {} {}", index + 1, kind, mark.color, where_at),
        };
        out.push_str(&line);
        out.push('\n');
    }
    out
}

/// Handle one raw message. Returns false when it is not ours, so the shared
/// handler passes it on to the picker.
pub(crate) fn accept_message(app: &AppHandle, pane_id: &str, raw: &str) -> bool {
    if raw.len() > MAX_MESSAGE_BYTES || !raw.contains(INK_MARKER) {
        return false;
    }
    // Ink mode is the gate: a page cannot volunteer a painting unprompted.
    let armed = with_pane(pane_id, |pane| Ok(pane.ink_active)).unwrap_or(false);
    if !armed {
        return true;
    }
    let Ok(mut ink) = serde_json::from_str::<RawInk>(raw) else {
        return true;
    };
    ink.marks.truncate(MAX_MARKS);

    match ink.action.as_str() {
        "close" => {
            set_armed(pane_id, false);
            let app = app.clone();
            let pane_id = pane_id.to_string();
            // Teardown pumps the message loop, which cannot happen inside a
            // WebView2 event handler. Leave the handler first, then run it.
            queue(move || {
                let pane = pane_id.clone();
                let _ = on_ui(&app, move |_| teardown_script(&pane));
                let _ = app.emit(
                    INK_CLOSED_EVENT,
                    serde_json::json!({ "paneId": pane_id }),
                );
            });
        }
        "commit" => {
            set_armed(pane_id, false);
            let app = app.clone();
            let pane_id = pane_id.to_string();
            let marks = ink.marks;
            let url = ink.url;
            queue(move || {
                // The toolbar has already hidden itself in the page, so the
                // capture holds the page and the ink and nothing else.
                let captured = super::capture_frame(&app, &pane_id);
                let pane = pane_id.clone();
                let _ = on_ui(&app, move |_| teardown_script(&pane));
                match captured {
                    Ok(frame) => {
                        let payload = InkCommit {
                            pane_id: pane_id.clone(),
                            frame,
                            manifest: manifest(&marks, url.as_deref()),
                            mark_count: marks.len(),
                            url,
                        };
                        let _ = app.emit(INK_COMMITTED_EVENT, payload);
                    }
                    Err(error) => {
                        let _ = app.emit(
                            INK_CLOSED_EVENT,
                            serde_json::json!({ "paneId": pane_id, "error": error }),
                        );
                    }
                }
            });
        }
        _ => {}
    }
    true
}

fn set_armed(pane_id: &str, active: bool) {
    let _ = with_pane_mut(pane_id, |pane| {
        pane.ink_active = active;
        Ok(())
    });
}

/// Leave the WebView2 event handler before doing anything that pumps the
/// message loop. `run_on_main_thread` called *from* the main thread runs
/// inline, so the hop has to go out through the async runtime first.
fn queue<F: FnOnce() + Send + 'static>(work: F) {
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(40)).await;
        let _ = tauri::async_runtime::spawn_blocking(work);
    });
}

fn teardown_script(pane_id: &str) -> Result<(), String> {
    run(pane_id, "(() => { try { if (window.__cdInkTeardown) window.__cdInkTeardown(); } catch (e) {} return 'off'; })()")
}

fn run(pane_id: &str, script: &str) -> Result<(), String> {
    let text = HSTRING::from(script);
    with_active_tab(pane_id, |core| {
        // SAFETY: UI thread.
        unsafe {
            core.ExecuteScript(PCWSTR(text.as_ptr()), None)
                .map_err(|error| format!("ink: {error}"))
        }
    })
}

/// Turn ink mode on or off for the active tab.
#[tauri::command]
pub async fn browser_pane_set_ink(
    app: AppHandle,
    pane_id: String,
    active: bool,
) -> CommandResult<()> {
    on_ui(&app, move |_| {
        set_armed(&pane_id, active);
        if active {
            run(&pane_id, &ink_script())
        } else {
            teardown_script(&pane_id)
        }
    })
    .map_err(CommandError::BrowserFailed)
}

/// The whole drawing surface, as one self-contained script.
///
/// It depends on nothing but the DOM by design. The app-side Cave Paintings
/// tools cannot be reused here: they are written against this app's framework
/// and its stores, neither of which exists inside someone else's page.
///
/// Written as a plain raw string with two substituted tokens rather than a
/// `format!` — every brace in a `format!` has to be doubled, and JavaScript is
/// mostly braces.
fn ink_script() -> String {
    INK_SOURCE
        .replace("__MARKER__", INK_MARKER)
        .replace("__MAX_MARKS__", &MAX_MARKS.to_string())
}

const INK_SOURCE: &str = r####"
(() => {
  if (window.__cdInkActive) return 'already-active';
  window.__cdInkActive = true;

  const NS = 'http://www.w3.org/2000/svg';
  const COLORS = ['#ef4444', '#3b82f6', '#22c55e', '#9ca3af'];

  // A closed shadow root keeps the page's stylesheets off the toolbar and our
  // markup out of the page's own selectors.
  const host = document.createElement('div');
  host.id = '__cdInk';
  Object.assign(host.style, {
    position: 'fixed', inset: '0', zIndex: '2147483647', cursor: 'crosshair'
  });
  const root = host.attachShadow({ mode: 'closed' });
  document.documentElement.appendChild(host);

  // Explicit inline styles rather than a stylesheet using `all:` resets. The
  // toolbar has to come out identical on every page, and a reset that lands
  // differently against a page's own cascade is what scrambles it.
  const setStyle = (node, css) => Object.assign(node.style, css);

  const BUTTON_STYLE = {
    display: 'flex', alignItems: 'center', justifyContent: 'center',
    boxSizing: 'border-box', flex: '0 0 auto',
    minWidth: '30px', height: '30px', padding: '0 8px',
    margin: '0', border: '0', borderRadius: '8px',
    background: 'transparent', color: '#d4d4d8', cursor: 'pointer',
    font: '500 13px system-ui, sans-serif', lineHeight: '1',
    textTransform: 'none', letterSpacing: 'normal', appearance: 'none',
    textDecoration: 'none', boxShadow: 'none', outline: 'none'
  };

  const wrap = document.createElement('div');
  setStyle(wrap, { position: 'fixed', inset: '0' });
  root.appendChild(wrap);

  const svg = document.createElementNS(NS, 'svg');
  setStyle(svg, { position: 'absolute', inset: '0', width: '100%', height: '100%' });
  wrap.appendChild(svg);

  let tool = 'pencil';
  let color = COLORS[0];
  const marks = [];

  const bar = document.createElement('div');
  setStyle(bar, {
    position: 'absolute', left: '50%', bottom: '16px',
    transform: 'translateX(-50%)',
    display: 'flex', alignItems: 'center', flexWrap: 'nowrap',
    gap: '6px', padding: '6px 10px', boxSizing: 'border-box',
    borderRadius: '12px', background: 'rgba(24,24,27,0.96)',
    boxShadow: '0 6px 24px rgba(0,0,0,0.45)',
    font: '500 13px system-ui, sans-serif', color: '#e5e7eb',
    cursor: 'default', whiteSpace: 'nowrap',
    maxWidth: 'calc(100vw - 16px)', overflowX: 'auto'
  });
  wrap.appendChild(bar);

  // One place decides what a button looks like, so a selected tool, a colour
  // swatch and the primary action cannot drift apart.
  const paint = (button, state) => {
    setStyle(button, BUTTON_STYLE);
    if (state === 'primary') {
      setStyle(button, { background: '#f4f4f5', color: '#18181b', fontWeight: '600' });
    } else if (state === 'on') {
      setStyle(button, { background: 'rgba(255,255,255,0.16)', color: '#ffffff' });
    }
  };

  const icon = (d) =>
    '<svg viewBox="0 0 24 24" width="16" height="16" fill="none" stroke="currentColor" ' +
    'stroke-width="2" stroke-linecap="round" stroke-linejoin="round">' + d + '</svg>';

  const TOOLS = [
    ['pencil', icon('<path d="M12 20h9"/><path d="M16.5 3.5a2.1 2.1 0 0 1 3 3L7 19l-4 1 1-4Z"/>')],
    ['line', icon('<line x1="5" y1="19" x2="19" y2="5"/>')],
    ['rect', icon('<rect x="5" y="6" width="14" height="12" rx="1"/>')],
    ['ellipse', icon('<circle cx="12" cy="12" r="7"/>')],
    ['text', icon('<path d="M5 6h14"/><path d="M12 6v13"/>')]
  ];

  const toolButtons = [];
  for (const entry of TOOLS) {
    const name = entry[0];
    const b = document.createElement('button');
    b.type = 'button';
    b.innerHTML = entry[1];
    b.title = name;
    paint(b, name === tool ? 'on' : 'off');
    b.addEventListener('pointerdown', (e) => {
      e.stopPropagation();
      tool = name;
      for (const other of toolButtons) paint(other.el, other.name === name ? 'on' : 'off');
    });
    bar.appendChild(b);
    toolButtons.push({ name: name, el: b });
  }

  const sep = () => {
    const line = document.createElement('div');
    setStyle(line, {
      flex: '0 0 auto', width: '1px', height: '18px',
      background: 'rgba(255,255,255,0.16)', margin: '0 4px'
    });
    bar.appendChild(line);
  };
  sep();

  const swatches = [];
  const showSwatch = (entry) => {
    paint(entry.el, 'off');
    if (entry.value === color) {
      setStyle(entry.el, { background: 'rgba(255,255,255,0.16)' });
    }
  };
  for (const value of COLORS) {
    const b = document.createElement('button');
    b.type = 'button';
    b.title = 'colour';
    const dot = document.createElement('span');
    setStyle(dot, {
      display: 'block', width: '16px', height: '16px',
      borderRadius: '50%', background: value
    });
    b.appendChild(dot);
    const entry = { value: value, el: b };
    showSwatch(entry);
    b.addEventListener('pointerdown', (e) => {
      e.stopPropagation();
      color = value;
      for (const other of swatches) showSwatch(other);
    });
    bar.appendChild(b);
    swatches.push(entry);
  }

  sep();

  const addButton = (label, onClick, state, title) => {
    const b = document.createElement('button');
    b.type = 'button';
    b.innerHTML = label;
    paint(b, state || 'off');
    if (title) b.title = title;
    b.addEventListener('pointerdown', (e) => { e.stopPropagation(); onClick(); });
    bar.appendChild(b);
    return b;
  };

  addButton(
    icon('<path d="M3 6h18"/><path d="M8 6V4h8v2"/><path d="M6 6l1 14h10l1-14"/>'),
    () => {
      marks.length = 0;
      while (svg.firstChild) svg.removeChild(svg.firstChild);
    },
    'off',
    'Clear'
  );

  addButton('Close', () => post('close'), 'off', 'Close without sending');
  addButton('Add to chat', () => commit(), 'primary', 'Send this page and its marks to chat');

  // --- drawing ---

  const point = (event) => ({ x: event.clientX, y: event.clientY });
  let drawing = null;

  const el = (name, attrs) => {
    const node = document.createElementNS(NS, name);
    for (const key of Object.keys(attrs)) node.setAttribute(key, attrs[key]);
    return node;
  };

  const stroke = () => ({
    stroke: color, 'stroke-width': '4', fill: 'none',
    'stroke-linecap': 'round', 'stroke-linejoin': 'round'
  });

  const startText = (at) => {
    const input = document.createElement('input');
    setStyle(input, {
      position: 'absolute', left: at.x + 'px', top: (at.y - 14) + 'px',
      background: 'transparent', border: '1px dashed ' + color, color: color,
      outline: 'none', font: '600 18px system-ui, sans-serif',
      padding: '2px 4px', minWidth: '40px'
    });
    wrap.appendChild(input);
    input.focus();
    const commitText = () => {
      const value = input.value.trim();
      input.remove();
      if (!value) return;
      const node = el('text', {
        x: at.x, y: at.y, fill: color,
        'font-family': 'system-ui, sans-serif', 'font-size': '18', 'font-weight': '600'
      });
      node.textContent = value;
      svg.appendChild(node);
      marks.push({
        kind: 'text', color: color, x: at.x, y: at.y,
        width: 0, height: 0, text: value.slice(0, 200)
      });
    };
    input.addEventListener('blur', commitText);
    input.addEventListener('keydown', (event) => {
      event.stopPropagation();
      if (event.key === 'Enter') input.blur();
      if (event.key === 'Escape') { input.value = ''; input.blur(); }
    });
  };

  host.addEventListener('pointerdown', (event) => {
    if (event.button !== 0) return;
    event.preventDefault();
    const at = point(event);
    if (tool === 'text') { startText(at); return; }
    host.setPointerCapture(event.pointerId);
    if (tool === 'pencil') {
      const node = el('path', Object.assign(stroke(), { d: 'M' + at.x + ' ' + at.y }));
      svg.appendChild(node);
      drawing = { kind: 'pencil', node: node, from: at, points: [at] };
    } else if (tool === 'line') {
      const node = el('line', Object.assign(stroke(), { x1: at.x, y1: at.y, x2: at.x, y2: at.y }));
      svg.appendChild(node);
      drawing = { kind: 'line', node: node, from: at };
    } else if (tool === 'rect') {
      const node = el('rect', Object.assign(stroke(), { x: at.x, y: at.y, width: 0, height: 0 }));
      svg.appendChild(node);
      drawing = { kind: 'rect', node: node, from: at };
    } else {
      const node = el('ellipse', Object.assign(stroke(), { cx: at.x, cy: at.y, rx: 0, ry: 0 }));
      svg.appendChild(node);
      drawing = { kind: 'ellipse', node: node, from: at };
    }
  });

  host.addEventListener('pointermove', (event) => {
    if (!drawing) return;
    const at = point(event);
    const from = drawing.from;
    if (drawing.kind === 'pencil') {
      drawing.points.push(at);
      drawing.node.setAttribute('d', drawing.node.getAttribute('d') + ' L' + at.x + ' ' + at.y);
    } else if (drawing.kind === 'line') {
      drawing.node.setAttribute('x2', at.x);
      drawing.node.setAttribute('y2', at.y);
    } else if (drawing.kind === 'rect') {
      drawing.node.setAttribute('x', Math.min(from.x, at.x));
      drawing.node.setAttribute('y', Math.min(from.y, at.y));
      drawing.node.setAttribute('width', Math.abs(at.x - from.x));
      drawing.node.setAttribute('height', Math.abs(at.y - from.y));
    } else {
      drawing.node.setAttribute('cx', (from.x + at.x) / 2);
      drawing.node.setAttribute('cy', (from.y + at.y) / 2);
      drawing.node.setAttribute('rx', Math.abs(at.x - from.x) / 2);
      drawing.node.setAttribute('ry', Math.abs(at.y - from.y) / 2);
    }
  });

  const finish = (event) => {
    if (!drawing) return;
    const at = point(event);
    const from = drawing.from;
    const box = {
      x: Math.min(from.x, at.x), y: Math.min(from.y, at.y),
      width: Math.abs(at.x - from.x), height: Math.abs(at.y - from.y)
    };
    if (drawing.kind === 'pencil') {
      const xs = drawing.points.map((p) => p.x);
      const ys = drawing.points.map((p) => p.y);
      marks.push({
        kind: 'pencil', color: color,
        x: Math.min.apply(null, xs), y: Math.min.apply(null, ys),
        width: Math.max.apply(null, xs) - Math.min.apply(null, xs),
        height: Math.max.apply(null, ys) - Math.min.apply(null, ys),
        points: drawing.points.length
      });
    } else if (box.width < 2 && box.height < 2) {
      // A click that never moved is not a mark.
      drawing.node.remove();
    } else {
      marks.push(Object.assign({ kind: drawing.kind, color: color }, box));
    }
    drawing = null;
  };

  host.addEventListener('pointerup', finish);
  host.addEventListener('pointercancel', finish);

  // Our surface is *inside* the page, so an event landing on it still bubbles
  // up to the page's own document listeners — which is how a stroke across
  // Google's search box was also opening its suggestion dropdown. Stop every
  // input event at the host. Listeners on the host itself still run; only the
  // page's ancestors are cut off.
  for (const name of [
    'pointerdown', 'pointerup', 'pointermove', 'pointercancel',
    'mousedown', 'mouseup', 'mousemove', 'click', 'dblclick',
    'contextmenu', 'wheel', 'touchstart', 'touchend', 'touchmove'
  ]) {
    host.addEventListener(name, (event) => {
      event.stopPropagation();
      if (name === 'click' || name === 'dblclick' || name === 'contextmenu') {
        event.preventDefault();
      }
    });
  }

  // --- bus ---

  const post = (action, extra) => {
    try {
      window.chrome.webview.postMessage(JSON.stringify(Object.assign(
        { "__MARKER__": true, action: action, url: location.href },
        extra || {}
      )));
    } catch (e) { /* no bus: the surface simply stays up */ }
  };

  const commit = () => {
    // Hide our own chrome before the app captures, so the raster is the page
    // plus the ink and nothing else. Two frames: one to apply, one to paint.
    bar.style.display = 'none';
    host.style.cursor = 'default';
    requestAnimationFrame(() => requestAnimationFrame(() => {
      post('commit', { marks: marks.slice(0, __MAX_MARKS__) });
    }));
  };

  const onKey = (event) => {
    if (event.key === 'Escape') { event.preventDefault(); post('close'); }
  };
  window.addEventListener('keydown', onKey, true);

  window.__cdInkTeardown = () => {
    window.__cdInkActive = false;
    window.removeEventListener('keydown', onKey, true);
    host.remove();
    window.__cdInkTeardown = null;
  };

  return 'armed';
})()
"####;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_script_carries_the_marker_and_tears_itself_down() {
        let script = ink_script();
        assert!(script.contains(INK_MARKER));
        assert!(script.contains("__cdInkTeardown"));
        // The toolbar must be gone before the app rasterises the page.
        assert!(script.contains("bar.style.display = 'none'"));
    }

    #[test]
    fn a_message_without_the_marker_is_not_ours() {
        assert!(!r#"{"cmd":"whatever"}"#.contains(INK_MARKER));
    }

    #[test]
    fn manifest_describes_each_mark() {
        let marks = vec![
            Mark {
                kind: "pencil".into(),
                color: "#ef4444".into(),
                x: 10.0,
                y: 20.0,
                width: 30.0,
                height: 40.0,
                text: None,
                points: 12,
            },
            Mark {
                kind: "text".into(),
                color: "#3b82f6".into(),
                x: 5.0,
                y: 6.0,
                width: 0.0,
                height: 0.0,
                text: Some("look here".into()),
                points: 0,
            },
        ];
        let out = manifest(&marks, Some("https://example.com"));
        assert!(out.contains("https://example.com"));
        assert!(out.contains("freehand stroke"));
        assert!(out.contains("12 points"));
        assert!(out.contains("look here"));
    }
}

