// input.rs — SendInput mouse/keyboard, text entry, key chords, and event strategy.
use anyhow::{anyhow, bail, Result};
use std::sync::atomic::{AtomicBool, Ordering};
use windows::Win32::Foundation::POINT;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, MapVirtualKeyW, SendInput, ToUnicodeEx, VkKeyScanW, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT,
    KEYBD_EVENT_FLAGS, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, MAPVK_VK_TO_VSC,
    MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_HWHEEL, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP,
    MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN,
    MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_VIRTUALDESK, MOUSEEVENTF_WHEEL, MOUSEEVENTF_XDOWN,
    MOUSEEVENTF_XUP, MOUSE_EVENT_FLAGS, MOUSEINPUT,
    VIRTUAL_KEY, VK_ADD, VK_APPS, VK_BACK, VK_CAPITAL, VK_CONTROL, VK_DECIMAL, VK_DELETE, VK_DIVIDE,
    VK_DOWN, VK_END, VK_ESCAPE, VK_F4, VK_HOME, VK_INSERT, VK_LEFT, VK_MENU, VK_MULTIPLY, VK_NEXT,
    VK_NUMLOCK, VK_PAUSE, VK_PRIOR, VK_RETURN, VK_RIGHT, VK_SHIFT, VK_SNAPSHOT, VK_SPACE,
    VK_SUBTRACT, VK_TAB, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;

use crate::win::screen_metrics;

pub struct MouseFlags;
impl MouseFlags {
    pub const DOWN_L: u32 = MOUSEEVENTF_LEFTDOWN.0;
    pub const UP_L: u32 = MOUSEEVENTF_LEFTUP.0;
    pub const DOWN_R: u32 = MOUSEEVENTF_RIGHTDOWN.0;
    pub const UP_R: u32 = MOUSEEVENTF_RIGHTUP.0;
    pub const DOWN_M: u32 = MOUSEEVENTF_MIDDLEDOWN.0;
    pub const UP_M: u32 = MOUSEEVENTF_MIDDLEUP.0;
}

// ---------------- user interrupt ----------------

/// Latched when a real-input sequence stops because the user holds Esc. The
/// CLI consumes it when it builds the action receipt; the resident Python host
/// reports it on the response object. Background (message-level) input is not
/// governed by this: it never takes the user's keyboard or pointer.
static USER_INTERRUPT: AtomicBool = AtomicBool::new(false);

/// Physical Esc state. `SendInput` updates the same async state, so every
/// check runs before cua injects a key of its own.
pub fn escape_down() -> bool {
    unsafe { (GetAsyncKeyState(VK_ESCAPE.0 as i32) as u16) & 0x8000 != 0 }
}

/// Clear the latch at command start: the resident executor and the Python host
/// both reuse one process, so a previous interrupt must not leak forward.
pub fn reset_user_interrupt() {
    USER_INTERRUPT.store(false, Ordering::SeqCst);
}

/// Consume the latch; true when the command was stopped by the user.
pub fn take_user_interrupted() -> bool {
    USER_INTERRUPT.swap(false, Ordering::SeqCst)
}

fn interrupted() -> bool {
    if USER_INTERRUPT.load(Ordering::SeqCst) {
        return true;
    }
    if escape_down() {
        USER_INTERRUPT.store(true, Ordering::SeqCst);
        return true;
    }
    false
}

fn check_escape() -> Result<()> {
    if interrupted() {
        bail!("interrupted by user (Esc)");
    }
    Ok(())
}

/// Which mouse button a click presses. UIA patterns only have left semantics,
/// so right/middle/X gestures always fall through to real coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClickBtn {
    Left,
    Right,
    Middle,
    X1,
    X2,
}

impl ClickBtn {
    /// (down flag, up flag, mouseData) for the SendInput path. X buttons share
    /// the XDOWN/XUP flags and carry their 1-based index in mouseData.
    pub fn mouse(self) -> (u32, u32, u32) {
        match self {
            ClickBtn::Left => (MouseFlags::DOWN_L, MouseFlags::UP_L, 0),
            ClickBtn::Right => (MouseFlags::DOWN_R, MouseFlags::UP_R, 0),
            ClickBtn::Middle => (MouseFlags::DOWN_M, MouseFlags::UP_M, 0),
            ClickBtn::X1 => (MOUSEEVENTF_XDOWN.0, MOUSEEVENTF_XUP.0, 1),
            ClickBtn::X2 => (MOUSEEVENTF_XDOWN.0, MOUSEEVENTF_XUP.0, 2),
        }
    }

    /// (down msg, up msg, dbl msg, mk mask, xbutton index) for window messages,
    /// mirroring post_click's existing L/R sequences (dbl reuses the down msg).
    pub fn msg(self) -> (u32, u32, u32, u32, usize) {
        match self {
            ClickBtn::Left => (
                WM_LBUTTONDOWN,
                WM_LBUTTONUP,
                WM_LBUTTONDBLCLK,
                0x0001,
                0,
            ),
            ClickBtn::Right => (
                WM_RBUTTONDOWN,
                WM_RBUTTONUP,
                WM_RBUTTONDOWN,
                0x0002,
                0,
            ),
            ClickBtn::Middle => (
                WM_MBUTTONDOWN,
                WM_MBUTTONUP,
                WM_MBUTTONDOWN,
                0x0010,
                0,
            ),
            ClickBtn::X1 => (
                WM_XBUTTONDOWN,
                WM_XBUTTONUP,
                WM_XBUTTONDOWN,
                0x0020,
                1,
            ),
            ClickBtn::X2 => (
                WM_XBUTTONDOWN,
                WM_XBUTTONUP,
                WM_XBUTTONDOWN,
                0x0020,
                2,
            ),
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            ClickBtn::Left => "left",
            ClickBtn::Right => "right",
            ClickBtn::Middle => "middle",
            ClickBtn::X1 => "x1",
            ClickBtn::X2 => "x2",
        }
    }
}

fn mouse_input(flags: u32, dx: i32, dy: i32, data: u32) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx,
                dy,
                mouseData: data,
                dwFlags: MOUSE_EVENT_FLAGS(flags | MOUSEEVENTF_MOVE.0),
                time: 0,
                dwExtraInfo: crate::activity::AGENT_TAG,
            },
        },
    }
}

fn kb_input(vk: u16, scan: u16, flags: u32) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(vk),
                wScan: scan,
                dwFlags: KEYBD_EVENT_FLAGS(flags),
                time: 0,
                dwExtraInfo: crate::activity::AGENT_TAG,
            },
        },
    }
}

/// Physical-px -> normalized absolute (virtual desktop span).
fn to_abs(x: i32, y: i32) -> (i32, i32) {
    let (vx, vy, vw, vh, _, _) = screen_metrics();
    let nx = ((x - vx) as i64 * 65535 / (vw.max(1) - 1) as i64) as i32;
    let ny = ((y - vy) as i64 * 65535 / (vh.max(1) - 1) as i64) as i32;
    (nx.clamp(0, 65535), ny.clamp(0, 65535))
}

pub fn move_to(x: i32, y: i32) -> Result<()> {
    let (nx, ny) = to_abs(x, y);
    let inp = INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx: nx,
                dy: ny,
                mouseData: 0,
                dwFlags: MOUSE_EVENT_FLAGS(MOUSEEVENTF_MOVE.0 | MOUSEEVENTF_ABSOLUTE.0 | MOUSEEVENTF_VIRTUALDESK.0),
                time: 0,
                dwExtraInfo: crate::activity::AGENT_TAG,
            },
        },
    };
    let n = unsafe { SendInput(&[inp], std::mem::size_of::<INPUT>() as i32) };
    if n != 1 {
        bail!("SendInput move failed: {}", windows::core::Error::from_win32());
    }
    Ok(())
}

pub fn cursor_pos() -> (i32, i32) {
    unsafe {
        let mut p = POINT::default();
        let _ = GetCursorPos(&mut p);
        (p.x, p.y)
    }
}

fn send_inputs(inputs: &[INPUT], what: &str) -> Result<()> {
    let n = unsafe { SendInput(inputs, std::mem::size_of::<INPUT>() as i32) };
    if n != inputs.len() as u32 {
        bail!("SendInput {what} partial/failed ({n}/{})", inputs.len());
    }
    Ok(())
}

fn release_entries(entries: &[crate::held::Entry]) -> Result<usize> {
    if entries.is_empty() {
        return Ok(0);
    }
    let mut done = Vec::new();
    let mut failed = 0usize;
    for entry in entries {
        let released = match entry.id.as_str() {
            "mouse:left" => send_inputs(&[mouse_input(MouseFlags::UP_L, 0, 0, 0)], "held recovery"),
            "mouse:right" => send_inputs(&[mouse_input(MouseFlags::UP_R, 0, 0, 0)], "held recovery"),
            "mouse:middle" => send_inputs(&[mouse_input(MouseFlags::UP_M, 0, 0, 0)], "held recovery"),
            other if other.starts_with("key:") => other[4..]
                .parse::<u16>()
                .map_err(|_| anyhow::anyhow!("bad held key id '{other}'"))
                .and_then(|vk| send_inputs(&[kb_input(vk, 0, KEYEVENTF_KEYUP.0)], "held recovery")),
            _ => Ok(()),
        };
        match released {
            Ok(()) => done.push(entry.clone()),
            Err(_) => failed += 1,
        }
    }
    crate::held::forget(&done);
    if failed > 0 {
        bail!(
            "{failed} of {} held inputs could not be released; the desktop state is unknown",
            entries.len()
        );
    }
    Ok(done.len())
}

/// Put the desktop back into a known state after a crashed cua process left a
/// button or key down. The ledger is written before every long press; a live
/// owner keeps its entries, a dead one is released here.
pub fn recover_stale_held() -> Result<usize> {
    release_entries(&crate::held::stale())
}

/// Release everything the ledger knows about, including entries owned by a
/// live process. Only the `cua held release` command asks for this.
pub fn release_all_held() -> Result<usize> {
    release_entries(&crate::held::list())
}

pub fn click(x: i32, y: i32, btn: ClickBtn, double: bool) -> Result<()> {
    // Esc before the pointer even moves: nothing was dispatched.
    check_escape()?;
    move_to(x, y)?;
    std::thread::sleep(std::time::Duration::from_millis(30));
    // Esc during the settle delay: the cursor moved, but no button went down.
    check_escape()?;
    let (down_flag, up_flag, data) = btn.mouse();
    let times = if double { 2 } else { 1 };
    for i in 0..times {
        // Between the two clicks of a double-click: stop without a held button.
        check_escape()?;
        send_inputs(&[mouse_input(down_flag, 0, 0, data)], "button down")?;
        // A down without its up would leave the physical button held.
        std::thread::sleep(std::time::Duration::from_millis(25));
        send_inputs(&[mouse_input(up_flag, 0, 0, data)], "button up")?;
        if i + 1 < times {
            std::thread::sleep(std::time::Duration::from_millis(60));
        }
    }
    Ok(())
}

/// Independent per-axis wheel notches; the old shared max-loop sent both axes
/// `max(|dx|,|dy|)` times, so `dx=1,dy=5` scrolled horizontally five notches.
fn wheel_events(dx: i32, dy: i32) -> Vec<(bool, u32)> {
    const WHEEL_DELTA: u32 = 120;
    let mut out = Vec::new();
    for _ in 0..dy.abs() {
        out.push((false, (dy.signum() as i32 * WHEEL_DELTA as i32) as u32));
    }
    for _ in 0..dx.abs() {
        out.push((true, (dx.signum() as i32 * WHEEL_DELTA as i32) as u32));
    }
    out
}

pub fn scroll(x: i32, y: i32, dx: i32, dy: i32) -> Result<()> {
    // One INPUT per notch. A caller that passes i32::MAX (the MCP layer forwards
    // whatever number it is given) would allocate billions of structures and
    // exhaust memory before any deadline could fire.
    const MAX_NOTCHES: i64 = 100;
    if (dx as i64).abs() > MAX_NOTCHES || (dy as i64).abs() > MAX_NOTCHES {
        bail!("scroll notches out of range (max {MAX_NOTCHES} per axis)");
    }
    check_escape()?;
    move_to(x, y)?;
    std::thread::sleep(std::time::Duration::from_millis(30));
    let mut events = Vec::new();
    for (horizontal, data) in wheel_events(dx, dy) {
        events.push(INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx: 0,
                    dy: 0,
                    mouseData: data,
                    dwFlags: MOUSE_EVENT_FLAGS(if horizontal { MOUSEEVENTF_HWHEEL.0 } else { MOUSEEVENTF_WHEEL.0 }),
                    time: 0,
                    dwExtraInfo: crate::activity::AGENT_TAG,
                },
            },
        });
    }
    if events.is_empty() {
        bail!("scroll needs a non-zero dx or dy");
    }
    // A large wheel count was previously one unbreakable batch. Three notches
    // per batch keeps the gesture smooth while giving Esc a chance to stop a
    // runaway scroll between batches.
    for chunk in events.chunks(3) {
        check_escape()?;
        send_inputs(chunk, "scroll")?;
    }
    Ok(())
}

#[derive(Debug, Clone, Copy)]
pub struct DragTiming {
    pub start_ms: u64,
    pub press_ms: u64,
    pub step_ms: u64,
    pub release_ms: u64,
}

impl Default for DragTiming {
    fn default() -> Self {
        // settle on the start point, hold after press, move between samples,
        // settle before the drop
        Self {
            start_ms: 40,
            press_ms: 25,
            step_ms: 8,
            release_ms: 60,
        }
    }
}

/// Multi-point drag. Every supplied point becomes its own SendInput move:
/// Windows pointer coalescing is bypassed by the per-point pacing, so a path
/// through a drag target is not straightened into one jump.
pub fn drag_path(points: &[(i32, i32)], timing: &DragTiming) -> Result<()> {
    if points.len() < 2 {
        bail!("drag-path needs at least 2 points");
    }
    if points.len() > 1024 {
        bail!("drag-path accepts at most 1024 points (got {})", points.len());
    }
    check_escape()?;
    move_to(points[0].0, points[0].1)?;
    std::thread::sleep(std::time::Duration::from_millis(timing.start_ms));
    check_escape()?;
    crate::held::press("mouse:left", "mouse", "left", 0);
    send_inputs(&[mouse_input(MouseFlags::DOWN_L, 0, 0, 0)], "drag-path button down")?;
    let finish = |why: Option<anyhow::Error>| -> Result<()> {
        // Never leave the physical button held after a failed sample.
        let up = send_inputs(&[mouse_input(MouseFlags::UP_L, 0, 0, 0)], "drag-path button up");
        crate::held::release("mouse:left");
        match why {
            Some(e) => Err(e),
            None => up,
        }
    };
    std::thread::sleep(std::time::Duration::from_millis(timing.press_ms));
    for p in &points[1..] {
        if interrupted() {
            return finish(Some(anyhow::anyhow!("interrupted by user (Esc)")));
        }
        if let Err(e) = move_to(p.0, p.1) {
            return finish(Some(e));
        }
        std::thread::sleep(std::time::Duration::from_millis(timing.step_ms));
    }
    std::thread::sleep(std::time::Duration::from_millis(timing.release_ms));
    finish(None)
}

pub fn drag(x1: i32, y1: i32, x2: i32, y2: i32) -> Result<()> {
    check_escape()?;
    move_to(x1, y1)?;
    std::thread::sleep(std::time::Duration::from_millis(80));
    check_escape()?;
    crate::held::press("mouse:left", "mouse", "left", 0);
    send_inputs(&[mouse_input(MouseFlags::DOWN_L, 0, 0, 0)], "drag button down")?;
    let finish = |why: Option<anyhow::Error>| -> Result<()> {
        // A failed step must not leave the physical button held down.
        let up = send_inputs(&[mouse_input(MouseFlags::UP_L, 0, 0, 0)], "drag button up");
        crate::held::release("mouse:left");
        match why {
            Some(e) => Err(e),
            None => up,
        }
    };
    std::thread::sleep(std::time::Duration::from_millis(80));
    let steps = 24;
    for i in 1..=steps {
        if interrupted() {
            // Release the button first, then report the stop.
            return finish(Some(anyhow!("interrupted by user (Esc)")));
        }
        let t = i as f32 / steps as f32;
        let x = (x1 as f32 + (x2 - x1) as f32 * t) as i32;
        let y = (y1 as f32 + (y2 - y1) as f32 * t) as i32;
        if let Err(e) = move_to(x, y) {
            return finish(Some(e));
        }
        std::thread::sleep(std::time::Duration::from_millis(12));
    }
    std::thread::sleep(std::time::Duration::from_millis(60));
    finish(None)
}

// ---------------- keyboard ----------------

/// (vk, needs_shift, resulting char for WM_CHAR)
fn char_key(ch: char) -> Option<(u16, bool, Option<u16>)> {
    if !ch.is_ascii_graphic() {
        return None;
    }
    let r = unsafe { VkKeyScanW(ch as u16) };
    if r == -1 {
        return None;
    }
    let vk = (r as u16) & 0xFF;
    let shift = (r as u16) & 0x100 != 0;
    Some((vk, shift, Some(ch as u16)))
}

fn named_vk(name: &str) -> Option<(u16, bool, Option<u16>)> {
    let n = name.to_ascii_lowercase();
    let named = match n.as_str() {
        "enter" | "return" => (VK_RETURN.0 as u16, Some(13u16)),
        "tab" => (VK_TAB.0 as u16, Some(9u16)),
        "esc" | "escape" => (VK_ESCAPE.0 as u16, None),
        "space" => (VK_SPACE.0 as u16, Some(32u16)),
        "backspace" | "bs" => (VK_BACK.0 as u16, Some(8u16)),
        "delete" | "del" => (VK_DELETE.0 as u16, None),
        "insert" | "ins" => (VK_INSERT.0 as u16, None),
        "up" => (VK_UP.0 as u16, None),
        "down" => (VK_DOWN.0 as u16, None),
        "left" => (VK_LEFT.0 as u16, None),
        "right" => (VK_RIGHT.0 as u16, None),
        "home" => (VK_HOME.0 as u16, None),
        "end" => (VK_END.0 as u16, None),
        "pageup" | "pgup" => (VK_PRIOR.0 as u16, None),
        "pagedown" | "pgdn" => (VK_NEXT.0 as u16, None),
        "shift" => (VK_SHIFT.0 as u16, None),
        "ctrl" | "control" => (VK_CONTROL.0 as u16, None),
        "alt" => (VK_MENU.0 as u16, None),
        "capslock" => (VK_CAPITAL.0 as u16, None),
        "numlock" => (VK_NUMLOCK.0 as u16, None),
        "printscreen" | "prtsc" => (VK_SNAPSHOT.0 as u16, None),
        "pause" => (VK_PAUSE.0 as u16, None),
        "apps" | "menu" => (VK_APPS.0 as u16, None),
        "multiply" => (VK_MULTIPLY.0 as u16, Some(b'*' as u16)),
        "add" => (VK_ADD.0 as u16, Some(b'+' as u16)),
        "subtract" => (VK_SUBTRACT.0 as u16, Some(b'-' as u16)),
        "decimal" => (VK_DECIMAL.0 as u16, Some(b'.' as u16)),
        "divide" => (VK_DIVIDE.0 as u16, Some(b'/' as u16)),
        s if s.len() == 4 && s.starts_with("num") && s.as_bytes()[3].is_ascii_digit() => {
            (0x60u16 + (s.as_bytes()[3] - b'0') as u16, Some(s.as_bytes()[3] as u16))
        }
        s if s.starts_with('f') && s[1..].parse::<u8>().map(|v| (1..=24).contains(&v)).unwrap_or(false) => {
            let f: u8 = s[1..].parse().unwrap();
            (0x70u16 + (f - 1) as u16, None)
        }
        _ => {
            let alias = match n.as_str() {
                "plus" => Some('+'),
                "minus" | "hyphen" | "dash" => Some('-'),
                "comma" => Some(','),
                "period" | "dot" | "fullstop" => Some('.'),
                "slash" => Some('/'),
                "backslash" => Some('\\'),
                "semicolon" => Some(';'),
                "quote" | "apostrophe" => Some('\''),
                "backtick" | "grave" => Some('`'),
                "leftbracket" | "lbracket" => Some('['),
                "rightbracket" | "rbracket" => Some(']'),
                "equal" | "equals" => Some('='),
                "tilde" => Some('~'),
                "exclam" | "bang" => Some('!'),
                "question" => Some('?'),
                "colon" => Some(':'),
                "at" => Some('@'),
                "hash" | "pound" => Some('#'),
                "dollar" => Some('$'),
                "percent" => Some('%'),
                "caret" => Some('^'),
                "ampersand" => Some('&'),
                "asterisk" | "star" => Some('*'),
                "lparen" | "leftparen" => Some('('),
                "rparen" | "rightparen" => Some(')'),
                "underscore" => Some('_'),
                "pipe" => Some('|'),
                "braceleft" | "lbrace" => Some('{'),
                "braceright" | "rbrace" => Some('}'),
                _ => None,
            };
            if let Some(ch) = alias {
                return char_key(ch);
            }
            // preserve original case for single-character keys ("A" vs "a")
            let mut it = name.chars();
            let (first, rest) = (it.next()?, it.next());
            if rest.is_none() {
                return char_key(first);
            }
            return None;
        }
    };
    Some((named.0, false, named.1))
}

/// Extended keys need KEYEVENTF_EXTENDEDKEY for correct scancode semantics.
fn is_extended_vk(vk: u16) -> bool {
    matches!(
        vk,
        0x21..=0x28 | 0x2D | 0x2E | 0x5B..=0x5D | 0x6F | 0x90 | 0x2C | 0x13
    )
}

#[derive(Debug, Clone)]
pub struct KeyCombo {
    pub modifiers: Vec<u16>,
    pub key: (u16, Option<u16>), // (vk, scan)
    pub ch: Option<u16>,         // WM_CHAR payload for message-level input
    pub text: Option<String>,    // intended printable text (IME-safe injection)
}

/// The character a chord produces under the active keyboard layout, with the
/// chord's own modifiers applied.
///
/// `named_vk` only knows the *unshifted* character, so `shift+1` carried `1`
/// and `shift+c` relied on an ASCII-uppercase patch. Asking the layout keeps
/// `!`, `?`, `:`, and non-Latin layouts honest.
fn layout_char(vk: u16, scan: u16, modifiers: &[u16]) -> Option<char> {
    let mut state = [0u8; 256];
    for m in modifiers {
        if (*m as usize) < state.len() {
            state[*m as usize] = 0x80; // high bit = key held
        }
    }
    let mut buf = [0u16; 8];
    let n = unsafe {
        ToUnicodeEx(
            vk as u32,
            scan as u32,
            &state,
            &mut buf,
            0,
            windows::Win32::UI::Input::KeyboardAndMouse::HKL::default(),
        )
    };
    // n > 1 is a surrogate pair or a composed string; n < 0 is a dead key,
    // which has no text of its own.
    if n == 1 {
        char::from_u32(buf[0] as u32)
    } else {
        None
    }
}

impl KeyCombo {
    /// The text this chord types, after applying its own modifiers. `None` for
    /// keys that produce no character (arrows, F-keys, Esc).
    pub fn typed_text(&self) -> Option<char> {
        let base = self.ch?;
        let scan = self.key.1.unwrap_or(0);
        layout_char(self.key.0, scan, &self.modifiers).or_else(|| char::from_u32(base as u32))
    }
}

/// Always-Confirm level: alt+f4 closes windows regardless of
/// modifier/key order or spacing, so it is matched on the parsed combo.
pub fn is_alt_f4(combo: &KeyCombo) -> bool {
    combo.modifiers.contains(&(VK_MENU.0 as u16)) && combo.key.0 == VK_F4.0 as u16
}

pub fn parse_combo(spec: &str) -> Result<KeyCombo> {
    let parts: Vec<&str> = spec.split('+').map(|s| s.trim()).filter(|s| !s.is_empty()).collect();
    if parts.is_empty() {
        bail!("empty key spec");
    }
    let (last, mods) = parts.split_last().unwrap();
    let mut vms: Vec<u16> = Vec::new();
    for m in mods {
        let low = m.to_ascii_lowercase();
        if ["win", "meta", "logo"].contains(&low.as_str()) {
            bail!("the Windows-logo key is refused by the no-negotiable safety policy: unpredictable focus stealing");
        }
        match named_vk(m) {
            Some((vk, _, _)) => vms.push(vk),
            None => bail!("unknown modifier '{m}'"),
        }
    }
    let user_shift = vms.contains(&(VK_SHIFT.0 as u16));
    let (vk, needs_shift, ch) = named_vk(last).ok_or_else(|| {
        if last.chars().count() > 1 {
            anyhow!(
                "unknown key '{last}': `--keys` takes one key name per token, not text; \
                 use `do type --text` for characters, or `do key --keys <one key>` for a keystroke"
            )
        } else {
            anyhow!("unknown key '{last}'")
        }
    })?;
    if needs_shift && !user_shift {
        vms.push(VK_SHIFT.0 as u16);
    }
    // No-negotiables matched on the parsed combo (a raw string guard would miss "alt + f4").
    // System surfaces that must never be automated even with --confirm:
    if vms.contains(&(VK_CONTROL.0 as u16))
        && vms.contains(&(VK_SHIFT.0 as u16))
        && vk == VK_ESCAPE.0 as u16
    {
        bail!("refused by safety policy: ctrl+shift+esc opens Task Manager, which is on the no-negotiable deny list");
    }
    if vms.contains(&(VK_CONTROL.0 as u16))
        && vms.contains(&(VK_MENU.0 as u16))
        && vk == VK_DELETE.0 as u16
    {
        bail!("refused by safety policy: ctrl+alt+del is a secure attention sequence and cannot be automated");
    }
    // Bare printable keys become text injection (unicode): with an IME active,
    // raw letter key events only start composition and never reach the edit.
    // Bare printable keys -> text injection. Explicit modifiers stay real
    // key gestures (shortcuts), even if an IME would consume them.
    let text = if mods.is_empty() {
        ch.and_then(|u| char::from_u32(u as u32)).and_then(|c| {
            if c.is_control() {
                return None;
            }
            Some(c.to_string())
        })
    } else {
        None
    };
    let scan = unsafe { MapVirtualKeyW(vk as u32, MAPVK_VK_TO_VSC) as u16 };
    Ok(KeyCombo {
        modifiers: vms,
        key: (vk, Some(scan)),
        ch,
        text,
    })
}

pub fn press_combo(combo: &KeyCombo) -> Result<()> {
    // Esc before any key goes down: nothing was dispatched. (A combo whose
    // own key is Esc is unaffected: the check runs before it is injected.)
    check_escape()?;
    let mut down: Vec<INPUT> = Vec::new();
    let mut up: Vec<INPUT> = Vec::new();
    for m in &combo.modifiers {
        down.push(kb_input(*m, 0, 0));
    }
    let ext = if is_extended_vk(combo.key.0) { KEYEVENTF_EXTENDEDKEY.0 } else { 0 };
    down.push(kb_input(combo.key.0, combo.key.1.unwrap_or(0), ext));
    up.insert(0, kb_input(combo.key.0, combo.key.1.unwrap_or(0), KEYEVENTF_KEYUP.0 | ext));
    for m in combo.modifiers.iter().rev() {
        up.push(kb_input(*m, 0, KEYEVENTF_KEYUP.0));
    }
    // key-down and key-up must not share one SendInput batch: a zero-hold-time
    // press never triggers close accelerators (Alt+F4 -> SC_CLOSE) in WinUI
    // apps, and games sampling held keys miss it too. ~40 ms hold matches a
    // real keystroke closely enough for every surface we drive.
    send_inputs(&down, "key down")?;
    std::thread::sleep(std::time::Duration::from_millis(40));
    send_inputs(&up, "key up")
}

pub fn type_text(text: &str) -> Result<()> {
    type_text_with_interval(text, std::time::Duration::ZERO)
}

/// Same as `type_text`, but waits `interval` between characters. Some controls
/// (editors with autocomplete, remote desktops, IME bridges) reorder a burst of
/// SendInput events; a small delay makes the visible text deterministic.
pub fn type_text_with_interval(text: &str, interval: std::time::Duration) -> Result<()> {
    // KEYEVENTF_UNICODE per UTF-16 unit; newlines become Enter presses (Safer than CRLF injection)
    let mut events = 0usize;
    for ch in text.chars() {
        // Every character is a complete down/up pair, so stopping here never
        // leaves a key held; the text simply ends early.
        if interrupted() {
            bail!("interrupted by user (Esc)");
        }
        if events > 0 && !interval.is_zero() {
            std::thread::sleep(interval);
        }
        if ch == '\n' {
            let combo = parse_combo("enter")?;
            press_combo(&combo)?;
            events += 1;
            continue;
        }
        if ch == '\r' {
            continue;
        }
        let mut buf = [0u16; 2];
        for unit in ch.encode_utf16(&mut buf) {
            let down = kb_input(0, *unit, KEYEVENTF_UNICODE.0);
            let up = kb_input(0, *unit, KEYEVENTF_UNICODE.0 | KEYEVENTF_KEYUP.0);
            let n = unsafe { SendInput(&[down, up], std::mem::size_of::<INPUT>() as i32) };
            if n != 2 {
                bail!("SendInput unicode failed");
            }
            events += 1;
        }
    }
    if events == 0 {
        bail!("nothing to type");
    }
    Ok(())
}

// ---------------- message-level input (PostMessage) ----------------
// For non-input desktops (sandbox): SendInput is blocked there, but window messages
// are deliverable. Covers plain typing into edit-like controls and mouse clicks.

use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    ChildWindowFromPointEx, CWP_SKIPINVISIBLE, PostMessageW, WM_CHAR, WM_KEYDOWN, WM_KEYUP,
    WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEMOVE,
    WM_RBUTTONDOWN, WM_RBUTTONUP, WM_XBUTTONDOWN, WM_XBUTTONUP,
};

/// Find the best child control for message-level typing (EDIT-like), else the window itself.
pub fn find_input_target(top: HWND) -> HWND {
    unsafe {
        let mut best: isize = 0;
        let ctx = &mut best as *mut isize;
        let _ = windows::Win32::UI::WindowsAndMessaging::EnumChildWindows(
            top,
            Some(find_edit_cb),
            windows::Win32::Foundation::LPARAM(ctx as isize),
        );
        if best != 0 {
            HWND(best as *mut _)
        } else {
            top
        }
    }
}

unsafe extern "system" fn find_edit_cb(hwnd: HWND, lparam: windows::Win32::Foundation::LPARAM) -> windows::Win32::Foundation::BOOL {
    let class = crate::win::window_class(hwnd);
    let cl = class.to_ascii_lowercase();
    if cl.contains("edit") || cl.contains("richedit") || cl.contains("renderwidget") || cl.contains("document") || cl.contains("scintilla") {
        let p = lparam.0 as *mut isize;
        if !p.is_null() && *p == 0 {
            *p = hwnd.0 as isize;
        }
    }
    windows::Win32::Foundation::BOOL(1)
}

/// The child window that should receive mouse messages for a screen point
/// (shared by post_click / post_scroll / post_drag / post_type_at_point).
/// Client coordinates are divided by the window's DPI virtualization factor:
/// an unaware window reads lParam in its own 96-DPI space.
fn child_at_point(top: HWND, x: i32, y: i32) -> (HWND, i32, i32) {
    let (target, cx, cy) = unsafe {
        let mut pt = windows::Win32::Foundation::POINT { x, y };
        let _ = ScreenToClient(top, &mut pt);
        let child = ChildWindowFromPointEx(top, pt, CWP_SKIPINVISIBLE);
        if !child.is_invalid() && child != top {
            let mut cp = windows::Win32::Foundation::POINT { x, y };
            let _ = ScreenToClient(child, &mut cp);
            (child, cp.x, cp.y)
        } else {
            (top, pt.x, pt.y)
        }
    };
    let scale = crate::win::frame_scale(target);
    if scale <= 1.0 {
        (target, cx, cy)
    } else {
        (target, (cx as f32 / scale).round() as i32, (cy as f32 / scale).round() as i32)
    }
}

fn post(hwnd: HWND, msg: u32, w: usize, l: isize, what: &str) -> Result<()> {
    unsafe { PostMessageW(hwnd, msg, WPARAM(w), LPARAM(l)) }
        .map_err(|e| anyhow!("PostMessageW {what} ({msg:#x}) failed: {e}"))
}

/// Replace a control's whole text with WM_SETTEXT.
///
/// This is the message-level twin of typing: one call, no focus change, no
/// per-character WM_CHAR stream, and it works for classic edits inside legacy
/// dialogs that expose no ValuePattern at all. SendMessageTimeout keeps a hung
/// app from holding the caller past the deadline.
pub fn set_text_message(target: HWND, text: &str) -> Result<bool> {
    use windows::Win32::UI::WindowsAndMessaging::{
        SendMessageTimeoutW, SMTO_ABORTIFHUNG, WM_SETTEXT,
    };
    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let mut result = 0usize;
    let r = unsafe {
        SendMessageTimeoutW(
            target,
            WM_SETTEXT,
            WPARAM(0),
            LPARAM(wide.as_ptr() as isize),
            SMTO_ABORTIFHUNG,
            2_000,
            Some(&mut result),
        )
    };
    Ok(r.0 != 0)
}

/// Read a control's text without changing focus (WM_GETTEXT). `None` when the
/// control refuses or the read timed out, so callers can report "unverified"
/// instead of inventing a value.
pub fn get_text_message(target: HWND, max_chars: usize) -> Option<String> {
    use windows::Win32::UI::WindowsAndMessaging::{
        SendMessageTimeoutW, SMTO_ABORTIFHUNG, WM_GETTEXTLENGTH,
    };
    let max = max_chars.clamp(1, 1_000_000);
    let mut len = 0usize;
    let r = unsafe {
        SendMessageTimeoutW(
            target,
            WM_GETTEXTLENGTH,
            WPARAM(0),
            LPARAM(0),
            SMTO_ABORTIFHUNG,
            2_000,
            Some(&mut len),
        )
    };
    if r.0 == 0 {
        return None;
    }
    let n = len.min(max);
    let mut buf = vec![0u16; n + 1];
    let mut copied = 0usize;
    let r = unsafe {
        SendMessageTimeoutW(
            target,
            windows::Win32::UI::WindowsAndMessaging::WM_GETTEXT,
            WPARAM(buf.len()),
            LPARAM(buf.as_mut_ptr() as isize),
            SMTO_ABORTIFHUNG,
            2_000,
            Some(&mut copied),
        )
    };
    if r.0 == 0 {
        return None;
    }
    let end = copied.min(buf.len());
    Some(String::from_utf16_lossy(&buf[..end]))
}

pub fn post_type(target: HWND, text: &str) -> Result<usize> {
    let mut n = 0usize;
    for ch in text.chars() {
        if ch == '\n' {
            post(target, WM_CHAR, 13, 0, "WM_CHAR newline")
                .map_err(|e| anyhow!("{e} after {n} units"))?;
            n += 1;
            continue;
        }
        for unit in ch.encode_utf16(&mut [0u16; 2]) {
            post(target, WM_CHAR, *unit as usize, 0, "WM_CHAR")
                .map_err(|e| anyhow!("{e} after {n} units"))?;
            n += 1;
        }
    }
    if n == 0 {
        bail!("nothing to type");
    }
    Ok(n)
}

/// Message-level typing aimed at a specific screen point: the edit-like child under
/// the point gets the WM_CHAR stream, so a window with several input fields can be
/// addressed without raising it. Falls back to the first edit-like child.
pub fn post_type_at_point(top: HWND, x: i32, y: i32, text: &str) -> Result<usize> {
    let (child, _, _) = child_at_point(top, x, y);
    let target = if child == top { find_input_target(top) } else { child };
    post_type(target, text)
}

/// Message-level hover: a WM_MOUSEMOVE stream at the point, no cursor movement.
/// Only apps that react to hover messages without tracking the global pointer care.
pub fn post_hover(top: HWND, x: i32, y: i32) -> Result<()> {
    let (target, cx, cy) = child_at_point(top, x, y);
    let lp = ((cy as isize) << 16) | (cx as isize & 0xFFFF);
    post(target, WM_MOUSEMOVE, 0, lp, "WM_MOUSEMOVE")
}

pub fn post_key(target: HWND, combo: &KeyCombo, raw: bool) -> Result<()> {
    let (vk, scan) = (combo.key.0, combo.key.1.unwrap_or(0));
    let ext = if is_extended_vk(vk) { 1usize } else { 0 };
    let lp_down = (1usize) | ((scan as usize) << 16) | (ext << 24);
    let lp_up = lp_down | (1 << 30) | (1 << 31);
    let gesture_text = match key_delivery(combo, raw) {
        KeyDelivery::Text(c) => {
            // A printable chord is delivered as one WM_CHAR and nothing else. Posting
            // the key-down beside it made the target synthesize a second character from
            // the real keyboard state (shift is not physically held for a posted
            // message), so `--keys shift+c --background` typed "Cc" and `shift+1` typed
            // "11". WM_CHAR alone is what `post_type` already does, and it inserts once.
            let mut buf = [0u16; 2];
            for unit in c.encode_utf16(&mut buf) {
                post(target, WM_CHAR, *unit as usize, 0, "WM_CHAR for key")?;
            }
            return Ok(());
        }
        KeyDelivery::Gesture(text) => text,
    };
    for m in &combo.modifiers {
        let s = unsafe { MapVirtualKeyW(*m as u32, MAPVK_VK_TO_VSC) } as usize;
        post(target, WM_KEYDOWN, *m as usize, (1 | (s << 16)) as isize, "modifier keydown")?;
    }
    post(target, WM_KEYDOWN, vk as usize, lp_down as isize, "keydown")?;
    if let Some(c) = gesture_text {
        let mut buf = [0u16; 2];
        for unit in c.encode_utf16(&mut buf) {
            post(target, WM_CHAR, *unit as usize, lp_down as isize, "WM_CHAR for key")?;
        }
    }
    // --raw means "a keycode, not text": no WM_CHAR, so a target that reads
    // event.keycode sees the key without a character being inserted.
    post(target, WM_KEYUP, vk as usize, lp_up as isize, "keyup")?;
    for m in combo.modifiers.iter().rev() {
        let s = unsafe { MapVirtualKeyW(*m as u32, MAPVK_VK_TO_VSC) } as usize;
        post(
            target,
            WM_KEYUP,
            *m as usize,
            (1 | (s << 16) | (1 << 30) | (1 << 31)) as isize,
            "modifier keyup",
        )?;
    }
    Ok(())
}

/// How `post_key` delivers a chord: as one `WM_CHAR`, or as the key sequence
/// followed by this `WM_CHAR` (controls that insert on `WM_CHAR` need it).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum KeyDelivery {
    Text(char),
    Gesture(Option<char>),
}

fn key_delivery(combo: &KeyCombo, raw: bool) -> KeyDelivery {
    // Shortcuts (ctrl/alt held) are gestures; everything printable is text.
    let has_command_mod = combo
        .modifiers
        .iter()
        .any(|m| *m == VK_CONTROL.0 as u16 || *m == VK_MENU.0 as u16);
    if has_command_mod || raw {
        return KeyDelivery::Gesture(None);
    }
    match combo.typed_text() {
        // Enter, tab and backspace carry a character too, but it is a control
        // character. The key-down is the gesture (a dialog's default button,
        // focus travel, deletion) and shift+enter has to keep its shift, so
        // they are never delivered as text.
        Some(c) if c.is_control() => KeyDelivery::Gesture(Some(c)),
        Some(c) => KeyDelivery::Text(c),
        None => KeyDelivery::Gesture(None),
    }
}

pub fn post_click(top: HWND, x: i32, y: i32, btn: ClickBtn, double: bool) -> Result<()> {
    let (target, client_x, client_y) = child_at_point(top, x, y);
    let (down, up, dbl, mk, xbtn) = btn.msg();
    // WM_XBUTTONDOWN carries the 1-based XBUTTON index in the high word of wParam.
    let wp = |msg_is_x: bool| -> usize {
        if msg_is_x {
            ((mk & 0xFFFF) as usize) | (xbtn << 16)
        } else {
            mk as usize
        }
    };
    let lp = ((client_y as isize) << 16) | (client_x as isize & 0xFFFF);
    let is_x = matches!(btn, ClickBtn::X1 | ClickBtn::X2);
    post(target, WM_MOUSEMOVE, 0, lp, "WM_MOUSEMOVE")?;
    post(target, down, wp(is_x), lp, "button down")?;
    post(target, up, wp(is_x), lp, "button up")?;
    if double {
        // The documented double-click sequence is DOWN, UP, DBLCLK, UP. Sending
        // DBLCLK as both downs loses the initial press for controls that care.
        post(target, dbl, wp(is_x), lp, "button dblclk")?;
        post(target, up, wp(is_x), lp, "button up (double)")?;
    }
    Ok(())
}

const MK_LBUTTON_DOWN: usize = 0x0001; // MK_LBUTTON while button held

/// Message-level wheel scroll (for sandbox desktops where SendInput is blocked).
/// dy>0 scrolls up (wheel away), matching WHEEL_DELTA=120 per notch.
pub fn post_scroll(top: HWND, x: i32, y: i32, dx: i32, dy: i32) -> Result<()> {
    use windows::Win32::UI::WindowsAndMessaging::{WM_MOUSEHWHEEL, WM_MOUSEWHEEL};
    if dx == 0 && dy == 0 {
        bail!("scroll needs a non-zero dx or dy");
    }
    let (target, _, _) = child_at_point(top, x, y);
    // Wheel messages carry screen coordinates in lParam (unlike the button
    // messages above); a DPI-unaware window reads them in its virtualized space.
    let scale = crate::win::frame_scale(target);
    let (sx, sy) = if scale > 1.0 {
        ((x as f32 / scale).round() as i32, (y as f32 / scale).round() as i32)
    } else {
        (x, y)
    };
    let lp = ((sy as isize) << 16) | (sx as isize & 0xFFFF);
    for (horizontal, data) in wheel_events(dx, dy) {
        let wp = ((data as usize) << 16) | 0; // delta<<16, no keys
        post(
            target,
            if horizontal { WM_MOUSEHWHEEL } else { WM_MOUSEWHEEL },
            wp,
            lp,
            "wheel",
        )?;
    }
    Ok(())
}

/// Message-level drag: button down, interpolated moves with button held, button up.
pub fn post_drag(top: HWND, x1: i32, y1: i32, x2: i32, y2: i32) -> Result<()> {
    let (target, cx1, cy1) = child_at_point(top, x1, y1);
    let scale = crate::win::frame_scale(target);
    let to_client = |x: i32, y: i32| -> (i32, i32) {
        let mut p = windows::Win32::Foundation::POINT { x, y };
        unsafe {
            let _ = ScreenToClient(target, &mut p);
        }
        if scale > 1.0 {
            ((p.x as f32 / scale).round() as i32, (p.y as f32 / scale).round() as i32)
        } else {
            (p.x, p.y)
        }
    };
    let lp = ((cy1 as isize) << 16) | (cx1 as isize & 0xFFFF);
    post(target, WM_MOUSEMOVE, 0, lp, "WM_MOUSEMOVE")?;
    post(target, WM_LBUTTONDOWN, MK_LBUTTON_DOWN, lp, "WM_LBUTTONDOWN")?;
    let mut interrupted: Option<anyhow::Error> = None;
    let steps = 20;
    for i in 1..=steps {
        let t = i as f32 / steps as f32;
        let (cx, cy) = to_client(
            (x1 as f32 + (x2 - x1) as f32 * t) as i32,
            (y1 as f32 + (y2 - y1) as f32 * t) as i32,
        );
        let lp = ((cy as isize) << 16) | (cx as isize & 0xFFFF);
        if let Err(e) = post(target, WM_MOUSEMOVE, MK_LBUTTON_DOWN, lp, "WM_MOUSEMOVE (drag)") {
            interrupted = Some(e);
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    // Always release the logical button, even if a move failed.
    let (cx2, cy2) = to_client(x2, y2);
    let lp = ((cy2 as isize) << 16) | (cx2 as isize & 0xFFFF);
    let up = post(target, WM_LBUTTONUP, 0, lp, "WM_LBUTTONUP");
    match interrupted {
        Some(e) => Err(e),
        None => up,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shift_count(c: &KeyCombo) -> usize {
        c.modifiers.iter().filter(|m| **m == VK_SHIFT.0 as u16).count()
    }

    #[test]
    fn auto_shift_is_added_exactly_once() {
        let c = parse_combo("ctrl+A").unwrap();
        assert_eq!(shift_count(&c), 1, "modifiers={:?}", c.modifiers);
    }

    #[test]
    fn explicit_shift_is_not_duplicated() {
        let c = parse_combo("ctrl+shift+a").unwrap();
        assert_eq!(shift_count(&c), 1, "modifiers={:?}", c.modifiers);
    }

    #[test]
    fn alt_f4_is_recognised_regardless_of_spacing_or_order() {
        for spec in ["alt+f4", "alt + f4", "alt + F4", "ALT+F4"] {
            let c = parse_combo(spec).unwrap();
            assert!(is_alt_f4(&c), "{spec} -> {:?}", c.key);
        }
    }

    #[test]
    fn dangerous_combos_stay_refused() {
        for spec in ["win+r", "ctrl+shift+esc", "ctrl+alt+del"] {
            assert!(parse_combo(spec).is_err(), "{spec} should be refused");
        }
    }

    #[test]
    fn sticky_keys_never_become_text() {
        assert!(parse_combo("ctrl+A").unwrap().text.is_none());
        assert_eq!(parse_combo("A").unwrap().text.as_deref(), Some("A"));
        assert_eq!(parse_combo("enter").unwrap().text, None);
    }

    #[test]
    fn gesture_keys_take_the_key_sequence() {
        // Enter, tab and backspace map to control characters under every layout.
        for spec in ["enter", "tab", "backspace", "shift+enter", "shift+tab"] {
            let c = parse_combo(spec).unwrap();
            let KeyDelivery::Gesture(Some(ch)) = key_delivery(&c, false) else {
                panic!("{spec} must take the key sequence, not WM_CHAR alone");
            };
            assert!(ch.is_control(), "{spec} -> {ch:?}");
        }
        assert_eq!(key_delivery(&parse_combo("ctrl+c").unwrap(), false), KeyDelivery::Gesture(None));
        assert_eq!(key_delivery(&parse_combo("esc").unwrap(), false), KeyDelivery::Gesture(None));
        // --raw is a keycode, never text.
        let c = parse_combo("a").unwrap();
        assert_eq!(key_delivery(&c, true), KeyDelivery::Gesture(None));
        let KeyDelivery::Text(ch) = key_delivery(&c, false) else {
            panic!("a printable key is delivered as text");
        };
        assert!(!ch.is_control());
    }

    #[test]
    fn wheel_axes_are_independent() {
        let ev = wheel_events(1, 5);
        assert_eq!(ev.iter().filter(|(h, _)| !*h).count(), 5);
        assert_eq!(ev.iter().filter(|(h, _)| *h).count(), 1);
        let neg = wheel_events(-2, 0);
        assert_eq!(neg.len(), 2);
        assert!(neg.iter().all(|(h, d)| *h && *d == (-120i32) as u32));
    }

    #[test]
    fn extended_keys_are_flagged() {
        assert!(is_extended_vk(VK_HOME.0 as u16));
        assert!(is_extended_vk(VK_INSERT.0 as u16));
        assert!(!is_extended_vk(VK_SPACE.0 as u16));
    }

    #[test]
    fn interrupt_latch_is_consumed_once() {
        reset_user_interrupt();
        assert!(!take_user_interrupted());
        USER_INTERRUPT.store(true, Ordering::SeqCst);
        assert!(take_user_interrupted());
        assert!(!take_user_interrupted(), "a consumed interrupt must not leak");
    }
}
