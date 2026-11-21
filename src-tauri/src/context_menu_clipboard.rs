//! Text-only OS clipboard read for Code Dweller's own right-click Paste menu.
//! WebView2 may deny navigator.clipboard.read() despite a user menu click.
//! This command is limited to Code Dweller UI webviews; browser content is not
//! allowed to ask the host for clipboard data.

use windows_sys::Win32::System::{
    DataExchange::{CloseClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard},
    Memory::{GlobalLock, GlobalSize, GlobalUnlock},
};

const CF_UNICODETEXT: u32 = 13;
const MAX_TEXT_BYTES: usize = 8 * 1024 * 1024;

fn trusted_ui_webview(label: &str) -> bool {
    label == "main"
        || [
            "panel-files-", "panel-live-diff-", "panel-artifacts-",
            "panel-agent-runs-", "panel-console-", "panel-project-root-",
        ]
        .iter()
        .any(|prefix| label.starts_with(prefix))
}

fn decode_text(units: &[u16]) -> Result<String, String> {
    if units.len() > MAX_TEXT_BYTES / 2 {
        return Err("Clipboard text exceeds the 8 MiB paste limit".into());
    }
    let end = units.iter().position(|&unit| unit == 0).unwrap_or(units.len());
    String::from_utf16(&units[..end]).map_err(|_| "Clipboard contains invalid UTF-16 text".into())
}

struct OpenClipboardGuard;

impl Drop for OpenClipboardGuard {
    fn drop(&mut self) {
        // SAFETY: the command successfully opened the clipboard before creating this guard.
        unsafe { CloseClipboard(); }
    }
}

fn read_windows_text() -> Result<String, String> {
    // SAFETY: Win32 clipboard APIs require a balanced Open/Close pair; the
    // guard closes it on every error path. Data is locked only while copied.
    unsafe {
        if OpenClipboard(std::ptr::null_mut()) == 0 {
            return Err("Windows clipboard is busy; try Paste again".into());
        }
        let _guard = OpenClipboardGuard;
        if IsClipboardFormatAvailable(CF_UNICODETEXT) == 0 {
            return Err("The clipboard does not contain pasteable text".into());
        }
        let handle = GetClipboardData(CF_UNICODETEXT);
        if handle.is_null() {
            return Err("Windows could not read the clipboard text".into());
        }
        let size = GlobalSize(handle);
        if size == 0 || size % 2 != 0 {
            return Err("Windows clipboard text has an invalid buffer size".into());
        }
        if size > MAX_TEXT_BYTES {
            return Err("Clipboard text exceeds the 8 MiB paste limit".into());
        }
        let pointer = GlobalLock(handle);
        if pointer.is_null() {
            return Err("Windows could not lock the clipboard text".into());
        }
        let text = decode_text(std::slice::from_raw_parts(pointer.cast::<u16>(), size / 2));
        GlobalUnlock(handle);
        text
    }
}

#[tauri::command]
pub(crate) fn context_menu_read_clipboard_text(webview: tauri::Webview) -> Result<String, String> {
    if !trusted_ui_webview(webview.label()) {
        return Err("Clipboard access is not available to this webview".into());
    }
    read_windows_text()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_app_ui_webviews_can_read_host_clipboard() {
        assert!(trusted_ui_webview("main"));
        assert!(trusted_ui_webview("panel-files-1"));
        assert!(!trusted_ui_webview("panel-browser-1"));
        assert!(!trusted_ui_webview("main-browser"));
        assert!(!trusted_ui_webview("external"));
    }

    #[test]
    fn clipboard_decoding_stops_at_null_and_rejects_invalid_utf16() {
        assert_eq!(decode_text(&[72, 105, 0, 120]).unwrap(), "Hi");
        assert!(decode_text(&[0xD800]).is_err());
    }
}
