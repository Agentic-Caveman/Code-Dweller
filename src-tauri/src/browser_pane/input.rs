//! Translation and state for the composition-hosted WebView2 mouse bridge.
use std::collections::HashMap;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::POINT;

const MOUSE_MOVE: i32 = 0x0200;
const MOUSE_LEFT_DOWN: i32 = 0x0201;
const MOUSE_LEFT_UP: i32 = 0x0202;
const MOUSE_LEFT_DOUBLE_CLICK: i32 = 0x0203;
const MOUSE_RIGHT_DOWN: i32 = 0x0204;
const MOUSE_RIGHT_UP: i32 = 0x0205;
const MOUSE_RIGHT_DOUBLE_CLICK: i32 = 0x0206;
const MOUSE_MIDDLE_DOWN: i32 = 0x0207;
const MOUSE_MIDDLE_UP: i32 = 0x0208;
const MOUSE_MIDDLE_DOUBLE_CLICK: i32 = 0x0209;
const MOUSE_WHEEL: i32 = 0x020A;
const MOUSE_X_DOWN: i32 = 0x020B;
const MOUSE_X_UP: i32 = 0x020C;
const MOUSE_X_DOUBLE_CLICK: i32 = 0x020D;
const MOUSE_HORIZONTAL_WHEEL: i32 = 0x020E;
const MOUSE_LEAVE: i32 = 0x02A3;

const DOM_LEFT: u32 = 1;
const DOM_RIGHT: u32 = 2;
const DOM_MIDDLE: u32 = 4;
const DOM_BACK: u32 = 8;
const DOM_FORWARD: u32 = 16;
const DOM_BUTTONS: u32 = DOM_LEFT | DOM_RIGHT | DOM_MIDDLE | DOM_BACK | DOM_FORWARD;

#[derive(Clone, Copy, Debug)]
pub(super) struct MouseInputArgs {
    pub event: i32,
    pub keys: u32,
    pub data: u32,
    pub point: POINT,
}

#[derive(Clone, Copy)]
struct ButtonKind {
    bit: u32,
    down: i32,
    up: i32,
    double_click: i32,
}

fn button_kind(kind: &str) -> Option<(ButtonKind, bool)> {
    let (name, down) = match kind {
        "leftdown" | "down" => ("left", true),
        "leftup" | "up" => ("left", false),
        "rightdown" => ("right", true),
        "rightup" => ("right", false),
        "middledown" => ("middle", true),
        "middleup" => ("middle", false),
        "backdown" => ("back", true),
        "backup" => ("back", false),
        "forwarddown" => ("forward", true),
        "forwardup" => ("forward", false),
        _ => return None,
    };
    let button = match name {
        "left" => ButtonKind { bit: DOM_LEFT, down: MOUSE_LEFT_DOWN, up: MOUSE_LEFT_UP, double_click: MOUSE_LEFT_DOUBLE_CLICK },
        "right" => ButtonKind { bit: DOM_RIGHT, down: MOUSE_RIGHT_DOWN, up: MOUSE_RIGHT_UP, double_click: MOUSE_RIGHT_DOUBLE_CLICK },
        "middle" => ButtonKind { bit: DOM_MIDDLE, down: MOUSE_MIDDLE_DOWN, up: MOUSE_MIDDLE_UP, double_click: MOUSE_MIDDLE_DOUBLE_CLICK },
        "back" => ButtonKind { bit: DOM_BACK, down: MOUSE_X_DOWN, up: MOUSE_X_UP, double_click: MOUSE_X_DOUBLE_CLICK },
        "forward" => ButtonKind { bit: DOM_FORWARD, down: MOUSE_X_DOWN, up: MOUSE_X_UP, double_click: MOUSE_X_DOUBLE_CLICK },
        _ => unreachable!(),
    };
    Some((button, down))
}

pub(super) fn is_button_down(kind: &str) -> bool {
    button_kind(kind).is_some_and(|(_, down)| down)
}

pub(super) fn button_transition(kind: &str) -> Option<(u32, bool)> {
    button_kind(kind).map(|(button, down)| (button.bit, down))
}

pub(super) fn update_button_mask(kind: &str, current: u32, reported: u32) -> Result<u32, String> {
    let reported = reported & DOM_BUTTONS;
    if let Some((button, down)) = button_kind(kind) {
        if down {
            Ok((current | reported | button.bit) & DOM_BUTTONS)
        } else {
            Ok(((current & !button.bit) | (reported & !button.bit)) & DOM_BUTTONS)
        }
    } else if matches!(kind, "move" | "wheel" | "hwheel" | "leave") {
        Ok(reported)
    } else if kind == "cancel" {
        Ok(0)
    } else {
        Err(format!("unsupported browser mouse input kind: {kind}"))
    }
}

pub(super) fn up_kind(bit: u32) -> Option<&'static str> {
    match bit {
        DOM_LEFT => Some("leftup"),
        DOM_RIGHT => Some("rightup"),
        DOM_MIDDLE => Some("middleup"),
        DOM_BACK => Some("backup"),
        DOM_FORWARD => Some("forwardup"),
        _ => None,
    }
}

pub(super) fn neutral_release_point() -> POINT {
    // Keep the release off-page after WebView2 rounds physical pixels to DIPs.
    POINT { x: -100, y: -100 }
}

fn virtual_keys(buttons: u32, modifiers: u32) -> u32 {
    let mut keys = 0;
    if buttons & DOM_LEFT != 0 { keys |= 0x0001; } // MK_LBUTTON
    if buttons & DOM_RIGHT != 0 { keys |= 0x0002; } // MK_RBUTTON
    if modifiers & 1 != 0 { keys |= 0x0004; } // MK_SHIFT
    if modifiers & 2 != 0 { keys |= 0x0008; } // MK_CONTROL
    if buttons & DOM_MIDDLE != 0 { keys |= 0x0010; } // MK_MBUTTON
    if buttons & DOM_BACK != 0 { keys |= 0x0020; } // MK_XBUTTON1
    if buttons & DOM_FORWARD != 0 { keys |= 0x0040; } // MK_XBUTTON2
    // WebView2's mouse virtual-key mask has no Alt or Meta flags. Those bits
    // remain accepted in IPC, but must not be aliased to X-button flags.
    keys
}

pub(super) fn mouse_event_args(
    kind: &str,
    x: i32,
    y: i32,
    wheel: i32,
    buttons: u32,
    modifiers: u32,
    double_click: bool,
) -> Result<Option<MouseInputArgs>, String> {
    if kind == "cancel" { return Ok(None); }
    let (event, data) = if let Some((button, down)) = button_kind(kind) {
        let event = if down && double_click { button.double_click }
            else if down { button.down }
            else { button.up };
        let data = if button.bit == DOM_BACK { 1 }
            else if button.bit == DOM_FORWARD { 2 }
            else { 0 };
        (event, data)
    } else {
        match kind {
            "move" => (MOUSE_MOVE, 0),
            "wheel" => (MOUSE_WHEEL, wheel as u32),
            "hwheel" => (MOUSE_HORIZONTAL_WHEEL, wheel as u32),
            "leave" => return Ok(Some(MouseInputArgs { event: MOUSE_LEAVE, keys: 0, data: 0, point: POINT { x: 0, y: 0 } })),
            _ => return Err(format!("unsupported browser mouse input kind: {kind}")),
        }
    };
    Ok(Some(MouseInputArgs { event, keys: virtual_keys(buttons, modifiers), data, point: POINT { x, y } }))
}

#[derive(Clone, Copy)]
struct ClickRecord {
    at: Instant,
    x: i32,
    y: i32,
}

#[derive(Clone, Default)]
pub(super) struct MouseState {
    pub buttons: u32,
    clicks: HashMap<u32, ClickRecord>,
}

impl MouseState {
    /// Model the second down in a Windows double-click sequence. A detected
    /// pair consumes the prior click, so a third down begins a new sequence.
    pub fn register_down(
        &mut self,
        button: u32,
        x: i32,
        y: i32,
        now: Instant,
        interval: Duration,
        width: i32,
        height: i32,
    ) -> bool {
        let previous = self.clicks.remove(&button);
        let double_click = previous.is_some_and(|click| {
            // GetSystemMetrics reports the full rectangle dimensions; the
            // double-click hitbox is centered on the first click.
            let half_width = (width.max(1) / 2).max(1);
            let half_height = (height.max(1) / 2).max(1);
            now.saturating_duration_since(click.at) <= interval
                && (i64::from(x) - i64::from(click.x)).abs() <= i64::from(half_width)
                && (i64::from(y) - i64::from(click.y)).abs() <= i64::from(half_height)
        });
        if !double_click {
            self.clicks.insert(button, ClickRecord { at: now, x, y });
        }
        double_click
    }

    pub fn clear(&mut self) {
        self.buttons = 0;
        self.clicks.clear();
    }
}
