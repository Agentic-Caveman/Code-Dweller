//! Give physical mouse input to the browser before the app webview can take focus.
use super::{dispatch_mouse, input, Bounds, HOST};
use std::ptr::null_mut;
use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::Graphics::Gdi::{ScreenToClient, ValidateRect};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetCapture, ReleaseCapture, SetCapture, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT,
};
use windows_sys::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

const MOUSE_LEAVE: u32 = 0x02a3;

pub(super) struct MouseWindow(HWND);

impl MouseWindow {
    pub(super) fn new(parent: HWND) -> Result<Self, String> {
        // This child owns hit testing. The WebView2 composition visual paints the pane.
        let class = windows::core::w!("STATIC");
        let hwnd = unsafe {
            CreateWindowExW(WS_EX_NOREDIRECTIONBITMAP | WS_EX_NOPARENTNOTIFY,
                class.as_ptr(), std::ptr::null(), WS_CHILD, 0, 0, 0, 0,
                parent.0, null_mut(), null_mut(), std::ptr::null())
        };
        if hwnd.is_null() {
            return Err(format!("create browser mouse window: {}", std::io::Error::last_os_error()));
        }
        let window = Self(HWND(hwnd));
        if unsafe { SetWindowSubclass(hwnd, Some(mouse_window_proc), 0, 0) } == 0 {
            return Err("could not observe browser mouse window input".into());
        }
        Ok(window)
    }

    pub(super) fn hwnd(&self) -> HWND { self.0 }
}

impl Drop for MouseWindow {
    fn drop(&mut self) {
        unsafe { DestroyWindow(self.0.0); }
    }
}

pub(super) fn place(hwnd: HWND, bounds: &Bounds, visible: bool) -> Result<(), String> {
    let visibility = if visible { SWP_SHOWWINDOW } else { SWP_HIDEWINDOW };
    if unsafe { SetWindowPos(hwnd.0, HWND_TOP, bounds.x as i32, bounds.y as i32,
        bounds.width as i32, bounds.height as i32, SWP_NOACTIVATE | visibility) } == 0
    {
        return Err(format!("place browser mouse window: {}", std::io::Error::last_os_error()));
    }
    Ok(())
}

pub(super) fn release_capture(hwnd: HWND) {
    unsafe {
        if GetCapture() == hwnd { let _ = ReleaseCapture(); }
    }
}

fn target(hwnd: HWND) -> Option<(String, u32, u32)> {
    HOST.with(|cell| {
        let registry = cell.try_borrow().ok()?;
        let pane = registry.windows.values().flat_map(|host| host.panes.values())
            .find(|pane| pane.mouse_window.hwnd() == hwnd)?;
        let tab = pane.active?;
        let buttons = pane.mouse_input.get(&tab).map_or(0, |state| state.buttons);
        Some((pane.id.clone(), tab, buttons))
    })
}

fn kind(message: u32, high: u16) -> Option<&'static str> {
    Some(match message {
        WM_MOUSEMOVE => "move",
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => "leftdown",
        WM_LBUTTONUP => "leftup",
        WM_RBUTTONDOWN | WM_RBUTTONDBLCLK => "rightdown",
        WM_RBUTTONUP => "rightup",
        WM_MBUTTONDOWN | WM_MBUTTONDBLCLK => "middledown",
        WM_MBUTTONUP => "middleup",
        WM_XBUTTONDOWN | WM_XBUTTONDBLCLK if high == 1 => "backdown",
        WM_XBUTTONUP if high == 1 => "backup",
        WM_XBUTTONDOWN | WM_XBUTTONDBLCLK if high == 2 => "forwarddown",
        WM_XBUTTONUP if high == 2 => "forwardup",
        WM_MOUSEWHEEL => "wheel",
        WM_MOUSEHWHEEL => "hwheel",
        MOUSE_LEAVE => "leave",
        WM_CAPTURECHANGED | WM_CANCELMODE => "cancel",
        _ => return None,
    })
}

unsafe extern "system" fn mouse_window_proc(
    raw: windows_sys::Win32::Foundation::HWND, message: u32, wparam: usize,
    lparam: isize, subclass: usize, _: usize,
) -> isize {
    let hwnd = HWND(raw);
    match message {
        WM_NCHITTEST => return HTCLIENT as isize,
        WM_MOUSEACTIVATE if unsafe { GetForegroundWindow() == GetParent(raw) } => return MA_NOACTIVATE as isize,
        WM_ERASEBKGND => return 1,
        WM_PAINT => {
            unsafe { let _ = ValidateRect(Some(hwnd), None); }
            return 0;
        }
        WM_NCDESTROY => unsafe { RemoveWindowSubclass(raw, Some(mouse_window_proc), subclass); },
        _ => {}
    }

    let high = (wparam >> 16) as u16;
    if let Some(kind) = kind(message, high) {
        if let Some((pane, tab, held)) = target(hwnd) {
            if kind == "cancel" && held == 0 { return 0; }
            let button = input::button_transition(kind);
            if let Some((bit, false)) = button {
                if held & bit == 0 { return 0; }
            }

            let mut point = POINT { x: lparam as i16 as i32, y: (lparam >> 16) as i16 as i32 };
            let wheel = if matches!(message, WM_MOUSEWHEEL | WM_MOUSEHWHEEL) {
                if !unsafe { ScreenToClient(hwnd, &mut point) }.as_bool() { return 0; }
                high as i16 as i32
            } else { 0 };
            let modifiers = ((wparam >> 2) & 3) as u32;
            if message == WM_MOUSEMOVE {
                let mut tracking = TRACKMOUSEEVENT {
                    cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0,
                };
                unsafe { let _ = TrackMouseEvent(&mut tracking); }
            }
            if matches!(button, Some((_, true))) && held == 0 {
                unsafe { SetCapture(hwnd); }
            }
            let result = dispatch_mouse(&pane, kind, point.x, point.y, wheel, held, Some(tab), modifiers);
            if result.is_err() || kind == "cancel" || button == Some((held, false)) {
                release_capture(hwnd);
            }
            if let Err(error) = result {
                eprintln!("[browser-pane] native {kind} failed: {error}");
            }
        }
        return if matches!(message, WM_XBUTTONDOWN | WM_XBUTTONUP | WM_XBUTTONDBLCLK) { 1 } else { 0 };
    }

    unsafe { DefSubclassProc(raw, message, wparam, lparam) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_mouse_messages_keep_button_and_cancellation_identity() {
        assert_eq!(kind(WM_LBUTTONDBLCLK, 0), Some("leftdown"));
        assert_eq!(kind(WM_RBUTTONUP, 0), Some("rightup"));
        assert_eq!(kind(WM_XBUTTONDOWN, 1), Some("backdown"));
        assert_eq!(kind(WM_XBUTTONUP, 2), Some("forwardup"));
        assert_eq!(kind(WM_XBUTTONDOWN, 3), None);
        assert_eq!(kind(WM_MOUSEHWHEEL, 0), Some("hwheel"));
        assert_eq!(kind(WM_CAPTURECHANGED, 0), Some("cancel"));
        assert_eq!(kind(WM_CANCELMODE, 0), Some("cancel"));
    }
}
