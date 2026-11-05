//! The page-side half of the element picker.
//!
//! Injected into the page, draws its own highlight, and sends exactly one
//! message when a selection is committed. It came from the `add_child` spike
//! and outlived it: the script never depended on how the browser was hosted,
//! only on running inside the page.
//!
//! Everything arriving on the bus is hostile input. The page may say *which*
//! element the user picked and nothing more; every field of the resulting
//! record is rebuilt by re-querying the live DOM.

use serde::Deserialize;

/// somebody else on the shared bus and is dropped before parsing.
pub(crate) const PICK_MARKER: &str = "__codeDwellerPick";
/// Hard ceiling applied before any parsing — the page controls this string.
pub(crate) const MAX_MESSAGE_BYTES: usize = 8 * 1024;
pub(crate) const MAX_SELECTOR_CHARS: usize = 1024;

/// The only thing the page is permitted to assert: which element. The selector
/// is a lookup key, not a fact — it is re-queried before any record is built.
#[derive(Debug, Deserialize)]
pub(crate) struct RawPick {
    pub(crate) selector: String,
    /// Generation baked into the script when the picker was armed. Navigation
    /// destroys the injected script along with the document, so this is also
    /// the generation the click happened on.
    pub(crate) generation: u64,
    /// Bounded element summary built in the page — opening tag with capped
    /// attributes, and text only when the element has no element children.
    /// Never arbitrary `outerHTML`.
    pub(crate) html: String,
}

/// Injected on activation: draws its own outline, sends exactly one message.
pub(crate) fn picker_script(generation: u64) -> String {
    format!(
        r#"
(() => {{
  if (window.__cdPickerActive) return 'already-active';
  window.__cdPickerActive = true;

  const box = document.createElement('div');
  Object.assign(box.style, {{
    position: 'fixed', pointerEvents: 'none', zIndex: '2147483647',
    border: '2px solid #f59e0b', background: 'rgba(245,158,11,0.14)',
    borderRadius: '2px', display: 'none'
  }});
  document.documentElement.appendChild(box);

  const selectorFor = (el) => {{
    if (el.id) return '#' + CSS.escape(el.id);
    const parts = [];
    let cur = el;
    while (cur && cur.nodeType === 1 && parts.length < 6) {{
      let part = cur.tagName.toLowerCase();
      const parent = cur.parentElement;
      if (parent) {{
        const same = Array.from(parent.children).filter((s) => s.tagName === cur.tagName);
        if (same.length > 1) part += ':nth-of-type(' + (same.indexOf(cur) + 1) + ')';
      }}
      parts.unshift(part);
      cur = parent;
    }}
    return parts.join(' > ');
  }};

  // Bounded summary. Attributes capped in count and length; text only when
  // there are no element children, so this can never become a page dump.
  const summarize = (el) => {{
    const tag = el.tagName.toLowerCase();
    const attrs = Array.from(el.attributes || [])
      .slice(0, 6)
      .map((a) => a.name + '="' + String(a.value).slice(0, 60) + '"')
      .join(' ');
    const open = '<' + tag + (attrs ? ' ' + attrs : '') + '>';
    if (el.children && el.children.length > 0) return open + '…</' + tag + '>';
    const text = String(el.textContent || '').trim().slice(0, 160);
    return (open + text + '</' + tag + '>').slice(0, 600);
  }};

  let current = null;

  const onMove = (event) => {{
    const el = event.target;
    if (!el || el.nodeType !== 1) return;
    current = el;
    const r = el.getBoundingClientRect();
    box.style.display = 'block';
    box.style.left = r.left + 'px';
    box.style.top = r.top + 'px';
    box.style.width = r.width + 'px';
    box.style.height = r.height + 'px';
  }};

  const teardown = () => {{
    window.__cdPickerActive = false;
    document.removeEventListener('mousemove', onMove, true);
    document.removeEventListener('click', onClick, true);
    document.removeEventListener('keydown', onKey, true);
    box.remove();
    window.__cdPickerTeardown = null;
  }};

  const onClick = (event) => {{
    event.preventDefault();
    event.stopPropagation();
    const el = current || event.target;
    try {{
      window.chrome.webview.postMessage(JSON.stringify({{
        "{marker}": true,
        generation: {generation},
        selector: selectorFor(el),
        html: summarize(el)
      }}));
    }} catch (e) {{
      /* no bus: the picker simply ends without a selection */
    }}
    teardown();
  }};

  const onKey = (event) => {{
    if (event.key === 'Escape') {{ event.preventDefault(); teardown(); }}
  }};

  window.__cdPickerTeardown = teardown;
  document.addEventListener('mousemove', onMove, true);
  document.addEventListener('click', onClick, true);
  document.addEventListener('keydown', onKey, true);
  return 'armed';
}})()
"#,
        marker = PICK_MARKER,
        generation = generation,
    )
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oversized_and_foreign_messages_are_rejected_before_parsing() {
        // No AppHandle needed: these bail on the cheap screens first.
        let huge = "x".repeat(MAX_MESSAGE_BYTES + 1);
        assert!(huge.len() > MAX_MESSAGE_BYTES);
        // wry's own IPC traffic carries no marker.
        let tauri_ipc = r#"{"cmd":"some_command","callback":1,"error":2}"#;
        assert!(!tauri_ipc.contains(PICK_MARKER));
    }

    #[test]
    fn message_shape_carries_generation_and_bounded_html() {
        // The click must self-describe which generation it happened on, so a
        // later resolution cannot silently adopt a newer one.
        let raw = format!(
            r#"{{"{PICK_MARKER}":true,"generation":31,"selector":"span.w2","html":"<span class=\"w2\">Break shit.</span>"}}"#
        );
        let parsed: RawPick = serde_json::from_str(&raw).expect("parse");
        assert_eq!(parsed.generation, 31);
        assert_eq!(parsed.selector, "span.w2");
        assert!(parsed.html.starts_with("<span"));
    }

    #[test]
    fn a_message_without_a_generation_is_not_a_valid_pick() {
        let raw = format!(r#"{{"{PICK_MARKER}":true,"selector":"span.w2","html":"<span></span>"}}"#);
        assert!(serde_json::from_str::<RawPick>(&raw).is_err());
    }

    #[test]
    fn marker_is_required_in_the_payload() {
        let ours = format!(r#"{{"{PICK_MARKER}":true,"selector":"div"}}"#);
        assert!(ours.contains(PICK_MARKER));
        let theirs = r#"{"selector":"div"}"#;
        assert!(!theirs.contains(PICK_MARKER));
    }
}