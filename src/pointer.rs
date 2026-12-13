//! Global pointer preview: a click-through topmost overlay that shows a fake
//! cursor wherever an agent action is about to land, what it is doing while it
//! runs, and what it did afterwards — for the global desktop commands, for
//! actions inside a Child Session, and (separately, in-page) for the browser.
//! The dot is pinned to the exact target (bubble flips sides near screen
//! edges), colour-coded by phase (amber 即将 / blue 正在 / green 已 / red ✗,
//! same palette as the browser cursor), and fades out ~8 s after the last
//! action so nothing stays parked on screen.
//!
//! Architecture: `cua preview serve` is a detached resident process that owns
//! one layered window and listens on a loopback UDP port (persisted in
//! `preview/preview-<session>.json` together with its pid). Every mutating
//! command in `dispatch` emits two packets — `pre` ("即将 …", async) before
//! the action and `post` ("已 …" / "✗ …", synchronous — the CLI is about to
//! exit, so a detached send would be killed first) — fire-and-forget, the
//! same way the browser's CUA_CURSOR works. The overlay can never fail the
//! action it decorates: UDP delivery is best-effort and every send is
//! swallowed.
//!
//! Session scoping: the port file name carries `CUA_SESSION`, so a Child
//! Session's agent spawns its OWN host inside the child desktop (where the
//! read-only RDP viewer shows it), while the parent's host stays on the user's
//! desktop. Sandbox commands are skipped on purpose — the hidden desktop is
//! invisible, so a pointer preview there would be a lie.

use serde_json::{json, Value};
use std::io::Write as _;
use std::net::UdpSocket;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::Mutex;
use std::time::Duration;

const GLIDE_MS: u128 = 240;

pub fn enabled() -> bool {
    if std::env::var("CUA_POINTER_PREVIEW")
        .map(|v| v == "0" || v.eq_ignore_ascii_case("false"))
        .unwrap_or(false)
    {
        return false;
    }
    crate::util::load_config_json()
        .get("pointer_preview")
        .and_then(|v| v.as_bool())
        .unwrap_or(true)
}

fn state_file() -> PathBuf {
    let base = crate::util::data_dir().join("preview");
    let _ = std::fs::create_dir_all(&base);
    let sess = std::env::var("CUA_SESSION").unwrap_or_default();
    if sess.is_empty() {
        base.join("preview.json")
    } else {
        base.join(format!("preview-{sess}.json"))
    }
}

/// One preview packet. `x`/`y` are screen coords (physical, virtual-desktop
/// space); `None` keeps the cursor where it last was (key-only actions).
#[derive(Clone, Debug)]
pub struct Spec {
    pub phase: &'static str, // pre | post
    pub verb: &'static str,  // 点击 / 输入 / 按键 / 滚动 / 拖拽 / 悬停 / 切换 / 关闭 …
    pub detail: String,      // window title / selector / coords — one short line
    pub x: Option<i32>,
    pub y: Option<i32>,
    pub click: bool,
    pub ok: Option<bool>,
    /// a11y actions have no coordinates — the emitter resolves this selector to
    /// the target window's rect centre, so the preview still lands on target
    pub window_sel: Option<String>,
    /// the element index for an a11y action. When present the emitter resolves
    /// the element's own rect centre from the cached observation, so a UIA
    /// click previews where it actually lands (the pointer never moves there).
    pub index: Option<usize>,
    /// delivery type shown in the bubble: 键鼠 (real SendInput), UIA
    /// (accessibility patterns, the real pointer never moves), 消息 (posted
    /// window messages), 窗口 (window management), 系统 (ShellExecute/process
    /// launch), 剪贴板 (clipboard write)
    pub tag: &'static str,
    /// where the POST packet should anchor the dot, when the action ends
    /// somewhere other than it started (drag: the release point). Not
    /// serialized — consumed by `post_from` only.
    pub post_xy: Option<(i32, i32)>,
}

impl Spec {
    pub fn to_packet(&self) -> Value {
        json!({
            "phase": self.phase,
            "verb": self.verb,
            "tag": self.tag,
            "detail": self.detail,
            "x": self.x,
            "y": self.y,
            "click": self.click,
            "ok": self.ok,
            "window": self.window_sel,
        })
    }
}

fn read_port() -> Option<(u16, u32)> {
    let raw = std::fs::read_to_string(state_file()).ok()?;
    let v: Value = serde_json::from_str(&raw).ok()?;
    let port = v.get("port")?.as_u64()? as u16;
    let pid = v.get("pid")?.as_u64()? as u32;
    Some((port, pid))
}

fn pid_alive(pid: u32) -> bool {
    #[cfg(windows)]
    {
        use windows::Win32::Foundation::CloseHandle;
        use windows::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
        unsafe {
            match OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) {
                Ok(h) => {
                    let _ = CloseHandle(h);
                    true
                }
                Err(_) => false,
            }
        }
    }
    #[cfg(not(windows))]
    {
        let _ = pid;
        false
    }
}

fn spawn_host() -> bool {
    let exe = match std::env::current_exe() {
        Ok(e) => e,
        Err(_) => return false,
    };
    cua_browser_bridge::spawn_detached_process(&exe.display().to_string(), "preview serve")
}

/// Fire-and-forget: make sure the host is alive, then send the packet. The
/// only blocking part is the one-time host spawn wait (≤2 s per session);
/// every send is sub-millisecond and best-effort. Returns a handle the caller
/// can settle on — fast actions (clipboard, set-value) finish so quickly that
/// a detached pre thread would otherwise be killed by process exit before its
/// send ran.
pub fn emit(spec: Spec) -> PreEmit {
    // async is safe for the pre packet as long as the caller settles before
    // returning: dispatch keeps running through the action
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        deliver(spec);
        let _ = tx.send(());
    });
    PreEmit { done: rx }
}

/// Handle to the in-flight pre packet. `settle` waits briefly for it so a
/// fast action does not tear the thread down before the UDP send ran, and so
/// the pre is always on the wire before the post.
pub struct PreEmit {
    done: std::sync::mpsc::Receiver<()>,
}

impl PreEmit {
    pub fn settle(&self, timeout: std::time::Duration) {
        let _ = self.done.recv_timeout(timeout);
    }
}

/// Synchronous variant for the post packet. The CLI is about to exit by the
/// time the post packet is emitted — a detached thread would be killed by
/// `process::exit` before its `send_to` ran, so post frames ("已 …"/"✗ …")
/// never reached the host and the overlay froze on the amber "即将" frame.
pub fn emit_sync(spec: Spec) {
    deliver(spec);
}

fn deliver(spec: Spec) {
    if !enabled() {
        return;
    }
    // a11y actions carry no coordinates: resolve the *element's* rect centre
    // from the cached observation so the dot lands where UIA will actually
    // click, not on the window centre. Falls back to the window centre when
    // there is no index, no cache, or the element is off-screen/zero-sized.
    let spec = match (&spec.window_sel, spec.x, spec.y) {
        (Some(sel), None, None) => {
            let resolved = match crate::win::resolve_window(sel) {
                Ok(hwnd) => element_centre(hwnd.0 as isize, spec.index).or_else(|| {
                    crate::win::window_rect(hwnd)
                        .ok()
                        .map(|[rx, ry, rw, rh]| anchored_centre(rx, ry, rw, rh))
                }),
                Err(_) => None,
            };
            match resolved {
                Some((x, y)) => {
                    let mut s2 = spec.clone();
                    s2.x = Some(x);
                    s2.y = Some(y);
                    s2
                }
                None => spec.clone(),
            }
        }
        _ => spec.clone(),
    };
    // 子会话里的 AI 光标是
    // 持久预览——不随 8s 空闲淡出，而是常驻在最后一次动作的位置上
    // （RDP 画面/WGC 应用流/截图都能看到"AI 正在操作"的标记）。
    // keep 标记只对子会话里的宿主生效；主桌面预览仍遵循淡出语义。
    let in_child = std::env::var("CUA_CHILD_SESSION")
        .map(|v| v == "1")
        .unwrap_or(false);
    let mut packet = spec.to_packet();
    if in_child {
        packet["keep"] = serde_json::json!(true);
    }
    let payload = packet.to_string();
    // Mirror "pre" packets to the viewer that owns the RDP surface. The local
    // overlay below only covers the desktop it runs on: inside a child session
    // that desktop reaches the user through RDP, where the remote cursor is
    // drawn by mstscax only while the user's own mouse is over the client
    // area. The host-side arrow is the one that stays visible.
    if spec.phase == "pre" {
        mirror_to_viewer(&spec);
    }
    let Some(port) = ensure_host() else {
        return;
    };
    let Ok(sock) = UdpSocket::bind("127.0.0.1:0") else {
        return;
    };
    let dst = format!("127.0.0.1:{port}");
    let _ = sock.send_to(payload.as_bytes(), &dst);
    // the very first packet after a cold spawn races the host's bind —
    // resend once; UDP is stateless so a duplicate only re-anchors the dot
    if spec.phase == "pre" {
        std::thread::sleep(Duration::from_millis(250));
        let _ = sock.send_to(payload.as_bytes(), &dst);
    }
}

/// Make sure the resident overlay host is alive and return its UDP port.
/// Shared by the pointer packets and the main-session control overlay; the
/// long polling is only on the cold-spawn path (≤2 s once per session).
fn ensure_host() -> Option<u16> {
    if let Some((port, pid)) = read_port() {
        if pid_alive(pid) {
            return Some(port);
        }
    }
    // another emitter (the pre/post pair race ~a few ms apart) may
    // already be spawning the host — poll briefly before spawning a
    // second one; two hosts mean takeover kills the one holding the
    // half-drawn frame and the post packet lands on the wrong port
    for _ in 0..8 {
        std::thread::sleep(Duration::from_millis(150));
        if let Some((port, pid)) = read_port() {
            if pid_alive(pid) {
                return Some(port);
            }
        }
    }
    if !spawn_host() {
        return None;
    }
    for _ in 0..20 {
        std::thread::sleep(Duration::from_millis(100));
        if let Some((port, pid)) = read_port() {
            if pid_alive(pid) {
                return Some(port);
            }
        }
    }
    None
}

/// Send an arbitrary JSON packet to the resident overlay. Used by the main
/// control overlay, which must work even when the dot preview itself is off.
pub fn send_value(v: &Value) {
    let Some(port) = ensure_host() else {
        return;
    };
    send_to_port(port, v);
}

/// Best-effort send that never cold-spawns a host. Used to release/hide an
/// overlay: if the host already exited there is nothing to hide, and starting
/// a new one just to send an inactive frame would be waste.
pub fn send_if_alive(v: &Value) {
    if let Some((port, pid)) = read_port() {
        if pid_alive(pid) {
            send_to_port(port, v);
        }
    }
}

fn send_to_port(port: u16, v: &Value) {
    let Ok(sock) = UdpSocket::bind("127.0.0.1:0") else {
        return;
    };
    let _ = sock.send_to(v.to_string().as_bytes(), &format!("127.0.0.1:{port}"));
}

/// Best-effort: tell the session host where the agent is about to act, so it
/// can animate its own cursor over the RDP surface. Only runs inside a child
/// session (the pipe name carries the child session id); every failure is
/// ignored — a missing viewer must never turn a visual nicety into a failed
/// action.
fn mirror_to_viewer(spec: &Spec) {
    let in_child = std::env::var("CUA_CHILD_SESSION")
        .map(|v| v == "1")
        .unwrap_or(false);
    if !in_child {
        return;
    }
    let (Some(x), Some(y)) = (spec.x, spec.y) else {
        return;
    };
    let Ok(sid) = std::env::var("CUA_CHILD_ID") else {
        return;
    };
    if sid.trim().is_empty() {
        return;
    }
    let payload = json!({
        "x": x,
        "y": y,
        "click": spec.click,
        "verb": spec.verb,
    })
    .to_string();
    let name = format!("\\\\.\\pipe\\cua-cursor-{}", sid.trim());
    // the server closes and re-creates its single instance between events; a
    // write that lands in that window would be dropped, so retry briefly
    let mut pipe = None;
    for _ in 0..4 {
        if let Ok(p) = std::fs::OpenOptions::new().write(true).open(&name) {
            pipe = Some(p);
            break;
        }
        std::thread::sleep(Duration::from_millis(4));
    }
    if let Some(mut pipe) = pipe {
        use std::io::Write as _;
        let _ = pipe.write_all(payload.as_bytes());
        let _ = pipe.write_all(b"\n");
    }
}

/// Clamp a rect centre into the visible virtual screen: minimized and
/// off-screen windows report coords like -32000, and a preview anchored there
/// would be invisible. Off-screen centres snap to the virtual-screen centre.
fn virtual_screen() -> (i32, i32, i32, i32) {
    use windows::Win32::UI::WindowsAndMessaging::{
        GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN,
        SM_YVIRTUALSCREEN,
    };
    unsafe {
        (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        )
    }
}

fn anchored_centre(rx: i32, ry: i32, rw: i32, rh: i32) -> (i32, i32) {
    let (vx, vy, vw, vh) = virtual_screen();
    let (cx, cy) = (rx + rw / 2, ry + rh / 2);
    if cx < vx || cx > vx + vw || cy < vy || cy > vy + vh {
        return (vx + vw / 2, vy + vh / 2);
    }
    (cx, cy)
}

/// Centre of the element with `index` in the observation bound to this
/// invocation. The UIA action resolves against the same immutable observation
/// (and, when possible, its live runtime-id element), so the preview follows
/// the control even after the window moved. A stale legacy `elements-<hwnd>`
/// cache is deliberately not used here: it is only the final fallback for
/// index resolution, and it made every preview stick to the first observation.
fn element_centre(hwnd: isize, index: Option<usize>) -> Option<(i32, i32)> {
    let index = index?;
    let rect = crate::uia::rect_for_index(hwnd, index)?;
    centre_from_rect(rect)
}

fn centre_from_rect(rect: [i32; 4]) -> Option<(i32, i32)> {
    let [x, y, w, h] = rect;
    // a zero/negative extent means UIA could not measure the element
    if w <= 0 || h <= 0 {
        return None;
    }
    Some(anchored_centre(x, y, w, h))
}

/// Pure part of `element_centre`, retained for the regression tests.
#[cfg(test)]
fn centre_from_cache(cache: &Value, index: i64) -> Option<(i32, i32)> {
    let arr = cache.as_array()?;
    let node = arr
        .iter()
        .find(|n| n.get("i").and_then(|v| v.as_i64()) == Some(index))?;
    let r = node.get("rect")?.as_array()?;
    if r.len() < 4 {
        return None;
    }
    let rect = [
        r[0].as_i64()? as i32,
        r[1].as_i64()? as i32,
        r[2].as_i64()? as i32,
        r[3].as_i64()? as i32,
    ];
    centre_from_rect(rect)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn element_centre_uses_the_element_rect_not_the_window() {
        // A menu bar at the window's top-left corner: the preview must follow
        // the element (256,256), never the window centre (1188,729). This is
        // the regression that made every UIA preview sit in the screen centre.
        let cache = json!([
            {"i": 0, "rect": [228, 228, 1921, 1002]},
            {"i": 10, "rect": [239, 239, 34, 34]},
        ]);
        assert_eq!(centre_from_cache(&cache, 10), Some((256, 256)));
        assert_eq!(centre_from_cache(&cache, 0), Some((1188, 729)));
    }

    #[test]
    fn element_centre_rejects_missing_and_degenerate_rects() {
        let cache = json!([
            {"i": 1, "rect": [10, 10, 0, 0]},
            {"i": 2, "rect": [10, 10, 40]},
            {"i": 3},
        ]);
        assert_eq!(centre_from_cache(&cache, 1), None, "zero-size element");
        assert_eq!(centre_from_cache(&cache, 2), None, "short rect array");
        assert_eq!(centre_from_cache(&cache, 3), None, "no rect at all");
        assert_eq!(centre_from_cache(&cache, 99), None, "index not in cache");
    }
}

/// Percent coordinates are relative to the target window. Resolve them at
/// preview time so a coordinate-only click anchors on the point the real
/// pointer is about to hit, not on the window centre.
fn window_pct_xy(window: &Option<String>, xp: i32, yp: i32) -> Option<(Option<i32>, Option<i32>)> {
    let sel = window.as_deref()?;
    let hwnd = crate::win::resolve_window(sel).ok()?;
    let [rx, ry, rw, rh] = crate::win::window_rect(hwnd).ok()?;
    let x = rx + (xp as i64 * rw as i64 / 1000) as i32;
    let y = ry + (yp as i64 * rh as i64 / 1000) as i32;
    Some((Some(x), Some(y)))
}

/// Maps a dispatched command to its preview packet, or None for commands that
/// must not show one: read-only probes, the browser (its own in-page cursor
/// covers it), the sandbox (the hidden desktop is invisible), and the child
/// proxy (the child-side dispatch emits inside the session).
pub fn pre_spec(cmd: &crate::Cmd) -> Option<Spec> {
    use crate::Cmd;
    let d = |window: &Option<String>, x: Option<i32>, y: Option<i32>| {
        let mut t = window.clone().unwrap_or_default();
        if let (Some(x), Some(y)) = (x, y) {
            t.push_str(&format!(" ({x},{y})"));
        }
        t.chars().take(44).collect::<String>()
    };
    // real key input lands on the focused window, so its centre is the honest
    // anchor for window-less key/type actions — clamped into the visible
    // screen because a minimized foreground window reports coords like -32000.
    // With NO foreground window at all (e.g. an idle RDP child session) the
    // screen centre is the fallback: the action must still be previewed.
    let fg = || -> Option<(i32, i32)> {
        let hwnd = crate::win::foreground_hwnd();
        if !hwnd.is_invalid() {
            if let Ok([rx, ry, rw, rh]) = crate::win::window_rect(hwnd) {
                return Some(anchored_centre(rx, ry, rw, rh));
            }
        }
        let (vx, vy, vw, vh) = virtual_screen();
        Some((vx + vw / 2, vy + vh / 2))
    };
    match cmd {
        // every arm below that carries a `sandbox` flag must gate on it: a
        // sandbox action runs on the hidden desktop, so a preview dot on the
        // user's real desktop would be a lie. `tag` says how the action will
        // actually be delivered — 键鼠 moves the real pointer/keyboard, UIA
        // drives accessibility patterns without touching the pointer, 消息
        // posts window messages, 窗口/系统 manage windows and processes.
        Cmd::Click { window, index, x, y, x_pct, y_pct, sandbox, right, middle, x1, x2, double, background, delivery, .. } if !*sandbox => {
            let button = if *right {
                "右键"
            } else if *middle {
                "中键"
            } else if *x1 {
                "X1"
            } else if *x2 {
                "X2"
            } else {
                ""
            };
            let tag = if *background || delivery.as_deref() == Some("background") {
                "消息"
            } else if index.is_some() {
                "UIA"
            } else {
                "键鼠"
            };
            // Percent coordinates are window-relative; resolve them here so
            // the preview anchors on the real click point instead of falling
            // through to the window centre (which made every pct click look
            // like it happened in the middle of the window).
            let (px, py) = match (*x, *y) {
                (Some(px), Some(py)) => (Some(px), Some(py)),
                _ => match (*x_pct, *y_pct) {
                    (Some(xp), Some(yp)) => window_pct_xy(window, xp, yp).unwrap_or((None, None)),
                    _ => (None, None),
                },
            };
            Some(Spec {
                phase: "pre",
                verb: match (*double, button) {
                    (true, "") => "双击",
                    (true, "右键") => "右键双击",
                    (true, "中键") => "中键双击",
                    (true, "X1") => "X1双击",
                    (true, "X2") => "X2双击",
                    (false, "") => "点击",
                    (false, "右键") => "右键点击",
                    (false, "中键") => "中键点击",
                    (false, "X1") => "X1点击",
                    _ => "X2点击",
                },
                tag,
                detail: d(window, px, py),
                x: px,
                y: py,
                click: true,
                ok: None,
                window_sel: window.clone(),
                index: *index,
                post_xy: None,
            })
        }
        Cmd::Hover { window, x, y, background, .. } => Some(Spec {
            phase: "pre",
            verb: "悬停",
            tag: if *background { "消息" } else { "键鼠" },
            detail: d(window, *x, *y),
            x: *x,
            y: *y,
            click: false,
            ok: None,
            window_sel: window.clone(),
                index: None,
            post_xy: None,
        }),
        Cmd::Scroll { dx: _, dy: _, x, y, window, sandbox, background, .. } if !*sandbox => Some(Spec {
            phase: "pre",
            verb: "滚动",
            tag: if *background { "消息" } else { "键鼠" },
            detail: d(window, *x, *y),
            x: *x,
            y: *y,
            click: false,
            ok: None,
            window_sel: window.clone(),
                index: None,
            post_xy: None,
        }),
        Cmd::Drag { x1, y1, x2, y2, sandbox, background, .. } if !*sandbox => Some(Spec {
            // pre anchors at the press point; the post packet re-anchors at the
            // release point via post_xy (a drag that keeps showing its start
            // would misreport where the input ended)
            phase: "pre",
            verb: "拖拽",
            tag: if *background { "消息" } else { "键鼠" },
            detail: format!("({x1},{y1}) → ({x2},{y2})"),
            x: Some(*x1),
            y: Some(*y1),
            click: false,
            ok: None,
            window_sel: None,
                index: None,
            post_xy: Some((*x2, *y2)),
        }),
        Cmd::Key { keys, window, sandbox, background, .. } if !*sandbox => {
            let (x, y) = if window.is_none() { fg().map(|(a, b)| (Some(a), Some(b))).unwrap_or((None, None)) } else { (None, None) };
            Some(Spec {
                phase: "pre",
                verb: "按键",
                tag: if *background { "消息" } else { "键鼠" },
                detail: keys.chars().take(24).collect(),
                x,
                y,
                click: false,
                ok: None,
                window_sel: window.clone(),
                index: None,
                post_xy: None,
            })
        }
        Cmd::Type { text, window, index, sandbox, background, .. } if !*sandbox => {
            let (x, y) = if window.is_none() { fg().map(|(a, b)| (Some(a), Some(b))).unwrap_or((None, None)) } else { (None, None) };
            Some(Spec {
                phase: "pre",
                verb: "输入",
                tag: if *background { "消息" } else if index.is_some() { "UIA" } else { "键鼠" },
                detail: format!("{} ({})", window.clone().unwrap_or_default(), text.chars().count()).chars().take(44).collect(),
                x,
                y,
                click: false,
                ok: None,
                window_sel: window.clone(),
                index: *index,
                post_xy: None,
            })
        }
        Cmd::SetValue { window, index, locator, clear, sandbox, .. } if !*sandbox => {
            let window = window.clone().or_else(|| locator.as_ref().map(|n| format!("locator:{n}")));
            Some(Spec {
                phase: "pre",
                verb: if *clear { "清空" } else { "输入" },
                tag: "UIA",
                detail: d(&window, None, None),
                x: None,
                y: None,
                click: false,
                ok: None,
                window_sel: window.clone(),
                index: *index,
                post_xy: None,
            })
        }
        Cmd::Toggle { window, index, sandbox, .. } if !*sandbox => Some(Spec { phase: "pre", verb: "切换", tag: "UIA", detail: d(&Some(window.clone()), None, None), x: None, y: None, click: false, ok: None, window_sel: Some(window.clone()), index: Some(*index), post_xy: None }),
        Cmd::Select { window, index, sandbox, .. } if !*sandbox => Some(Spec { phase: "pre", verb: "选择", tag: "UIA", detail: d(&Some(window.clone()), None, None), x: None, y: None, click: false, ok: None, window_sel: Some(window.clone()), index: Some(*index), post_xy: None }),
        Cmd::SelectAdd { window, index, sandbox, .. } if !*sandbox => Some(Spec { phase: "pre", verb: "多选", tag: "UIA", detail: d(&Some(window.clone()), None, None), x: None, y: None, click: false, ok: None, window_sel: Some(window.clone()), index: Some(*index), post_xy: None }),
        Cmd::SelectRemove { window, index, sandbox, .. } if !*sandbox => Some(Spec { phase: "pre", verb: "取消选择", tag: "UIA", detail: d(&Some(window.clone()), None, None), x: None, y: None, click: false, ok: None, window_sel: Some(window.clone()), index: Some(*index), post_xy: None }),
        Cmd::Expand { window, index, sandbox, .. } if !*sandbox => Some(Spec { phase: "pre", verb: "展开", tag: "UIA", detail: d(&Some(window.clone()), None, None), x: None, y: None, click: false, ok: None, window_sel: Some(window.clone()), index: Some(*index), post_xy: None }),
        Cmd::Collapse { window, index, sandbox, .. } if !*sandbox => Some(Spec { phase: "pre", verb: "折叠", tag: "UIA", detail: d(&Some(window.clone()), None, None), x: None, y: None, click: false, ok: None, window_sel: Some(window.clone()), index: Some(*index), post_xy: None }),
        Cmd::SetRange { window, index, sandbox, .. } if !*sandbox => Some(Spec { phase: "pre", verb: "设值", tag: "UIA", detail: d(&Some(window.clone()), None, None), x: None, y: None, click: false, ok: None, window_sel: Some(window.clone()), index: Some(*index), post_xy: None }),
        Cmd::ScrollItem { window, index, sandbox, .. } if !*sandbox => Some(Spec { phase: "pre", verb: "滚动到", tag: "UIA", detail: d(&Some(window.clone()), None, None), x: None, y: None, click: false, ok: None, window_sel: Some(window.clone()), index: Some(*index), post_xy: None }),
        Cmd::Realize { window, index, .. } => Some(Spec { phase: "pre", verb: "展开", tag: "UIA", detail: d(&Some(window.clone()), None, None), x: None, y: None, click: false, ok: None, window_sel: Some(window.clone()), index: Some(*index), post_xy: None }),
        Cmd::Grid { window, index, row, col, invoke, .. } if *invoke && row.is_some() && col.is_some() => {
            // A grid cell is not addressable by index: resolve (row, col)
            // through the same UIA GridPattern the action uses so the preview
            // lands on the cell's live rect, not the grid/window centre.
            let (x, y) = crate::win::resolve_window(window)
                .ok()
                .and_then(|hwnd| crate::uia::grid_cell_rect(hwnd.0 as isize, *index, row.unwrap(), col.unwrap()))
                .and_then(centre_from_rect)
                .map(|(cx, cy)| (Some(cx), Some(cy)))
                .unwrap_or((None, None));
            Some(Spec { phase: "pre", verb: "选中", tag: "UIA", detail: d(&Some(window.clone()), None, None), x, y, click: false, ok: None, window_sel: Some(window.clone()), index: Some(*index), post_xy: None })
        }
        Cmd::Transform { window, index, move_to, size, zoom, .. } if move_to.is_some() || size.is_some() || zoom.is_some() => Some(Spec { phase: "pre", verb: "变换", tag: "UIA", detail: d(&Some(window.clone()), None, None), x: None, y: None, click: false, ok: None, window_sel: Some(window.clone()), index: Some(*index), post_xy: None }),
        // window management: real desktop changes, but never the pointer
        Cmd::Close { window, .. } => Some(Spec { phase: "pre", verb: "关闭", tag: "窗口", detail: d(&Some(window.clone()), None, None), x: None, y: None, click: false, ok: None, window_sel: Some(window.clone()), index: None, post_xy: None }),
        Cmd::Activate { window, .. } => Some(Spec { phase: "pre", verb: "激活", tag: "窗口", detail: d(&Some(window.clone()), None, None), x: None, y: None, click: false, ok: None, window_sel: Some(window.clone()), index: None, post_xy: None }),
        Cmd::Minimize { window, .. } => Some(Spec { phase: "pre", verb: "最小化", tag: "窗口", detail: d(&Some(window.clone()), None, None), x: None, y: None, click: false, ok: None, window_sel: Some(window.clone()), index: None, post_xy: None }),
        Cmd::Maximize { window, .. } => Some(Spec { phase: "pre", verb: "最大化", tag: "窗口", detail: d(&Some(window.clone()), None, None), x: None, y: None, click: false, ok: None, window_sel: Some(window.clone()), index: None, post_xy: None }),
        Cmd::Restore { window, .. } => Some(Spec { phase: "pre", verb: "还原", tag: "窗口", detail: d(&Some(window.clone()), None, None), x: None, y: None, click: false, ok: None, window_sel: Some(window.clone()), index: None, post_xy: None }),
        Cmd::Resize { window, width, height, x, y, .. } => Some(Spec {
            phase: "pre",
            verb: "调整大小",
            tag: "窗口",
            detail: format!("{} → {}x{} @({},{})", window,
                width.map_or(-1, |v| v), height.map_or(-1, |v| v),
                x.map_or(-1, |v| v), y.map_or(-1, |v| v))
                .chars().take(44).collect(),
            x: None,
            y: None,
            click: false,
            ok: None,
            window_sel: Some(window.clone()),
                index: None,
            post_xy: None,
        }),
        // process launches: no pointer involved
        Cmd::Open { name, .. } => Some(Spec { phase: "pre", verb: "打开", tag: "系统", detail: name.chars().take(24).collect(), x: None, y: None, click: false, ok: None, window_sel: None, index: None, post_xy: None }),
        Cmd::Launch { exe, aumid, sandbox, .. } if !*sandbox => {
            let label = exe.as_deref().or(aumid.as_deref()).unwrap_or("");
            Some(Spec { phase: "pre", verb: "启动", tag: "系统", detail: label.chars().take(24).collect(), x: None, y: None, click: false, ok: None, window_sel: None, index: None, post_xy: None })
        }
        Cmd::Clipboard { op: crate::ClipOp::Set { .. } } => {
            let (x, y) = fg().map(|(a, b)| (Some(a), Some(b))).unwrap_or((None, None));
            Some(Spec { phase: "pre", verb: "剪贴", tag: "剪贴板", detail: "写入剪贴板".into(), x, y, click: false, ok: None, window_sel: None, index: None, post_xy: None })
        }
        _ => None,
    }
}

/// The post packet mirrors the pre one with the outcome attached. When the
/// action ends somewhere else than it started (drag), the dot re-anchors at
/// `post_xy`.
pub fn post_from(pre: &Spec, ok: bool) -> Spec {
    let (x, y) = match pre.post_xy {
        Some((px, py)) => (Some(px), Some(py)),
        None => (pre.x, pre.y),
    };
    Spec {
        phase: "post",
        verb: pre.verb,
        tag: pre.tag,
        detail: pre.detail.clone(),
        x,
        y,
        click: pre.click,
        ok: Some(ok),
        window_sel: pre.window_sel.clone(),
        index: pre.index,
        post_xy: None,
    }
}

/// `cua preview stop` — tell the host to exit.
pub fn stop() -> i32 {
    let Some((port, _)) = read_port() else {
        eprintln!("preview host is not running");
        return 1;
    };
    match UdpSocket::bind("127.0.0.1:0") {
        Ok(sock) => {
            let _ = sock.send_to(b"{\"phase\":\"shutdown\"}", format!("127.0.0.1:{port}"));
            println!("preview host told to exit (port {port})");
            0
        }
        Err(_) => 1,
    }
}

/// `cua preview serve` — owns the overlay window + UDP listener; runs until
/// stopped or idle for 30 minutes.
pub fn serve() -> i32 {
    #[cfg(windows)]
    {
        return host::run();
    }
    #[cfg(not(windows))]
    {
        eprintln!("preview overlay is Windows-only");
        1
    }
}

// ------------------------------------------------------------------ host side

#[cfg(windows)]
pub(crate) use host::INTERRUPT_PENDING;
#[cfg(windows)]
pub(crate) use host::control_area;

#[cfg(windows)]
mod host {
    use super::*;
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, SIZE, WPARAM};
    use windows::Win32::Graphics::Gdi::{
        CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, GetMonitorInfoW,
        MonitorFromPoint, ReleaseDC, SelectObject, HDC, HBITMAP, HGDIOBJ, BITMAPINFO,
        BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, BLENDFUNCTION, GdiFlush, GetDeviceCaps,
        LOGPIXELSX, MONITORINFO, MONITOR_DEFAULTTOPRIMARY,
    };
    use windows::Win32::Graphics::GdiPlus::{
        GdipCreateBitmapFromScan0, GdipCreateFont, GdipCreateFontFamilyFromName,
        GdipCreateFromHDC, GdipCreatePen1, GdipCreateSolidFill, GdipDeleteBrush, GdipDeleteFont,
        GdipDeleteFontFamily, GdipDeleteGraphics, GdipDeletePen, GdipDrawEllipse,
        GdipDrawRectangle, GdipDrawString, GdipFillEllipse, GdipFillRectangle, GdipGetImageGraphicsContext,
        GdipFillPath, GdipDrawImageRect, GdipSetInterpolationMode, InterpolationModeHighQualityBicubic,
        GdipDisposeImage, GdipFlush, FlushIntentionFlush, GdipSetSmoothingMode, GdipGraphicsClear, GdiplusShutdown, GdiplusStartup, GdiplusStartupInput, GpBrush,
        GpSolidFill, Status, FontStyleRegular, GdiplusStartupOutput, GpImage, GpBitmap,
        GpFont, GpFontFamily, GpGraphics, GpPen, RectF, SmoothingModeAntiAlias, UnitPixel,
        GdipCreatePath, GdipAddPathArc, GdipClosePathFigure, GdipDrawPath, GdipDeletePath,
        GdipCreateStringFormat, GdipDeleteStringFormat, GdipSetStringFormatAlign,
        GdipSetStringFormatLineAlign, FillModeAlternate, GpPath, GpStringFormat,
        StringAlignment, StringAlignmentCenter, StringAlignmentNear,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::Foundation::HINSTANCE;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW,
        GetSystemMetrics, PeekMessageW, PostQuitMessage, RegisterClassExW, ShowWindow,
        TranslateMessage, WINDOW_EX_STYLE, WNDCLASSEXW, MSG,
        WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
        WS_EX_TRANSPARENT, WS_POPUP, PM_REMOVE, SW_HIDE, SW_SHOWNOACTIVATE, WM_QUIT,
        SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
        SM_CXSCREEN, SM_CYSCREEN,
        UpdateLayeredWindow, ULW_ALPHA,
        SetWindowsHookExW, UnhookWindowsHookEx, CallNextHookEx, HHOOK, WH_MOUSE_LL,
        MSLLHOOKSTRUCT, LLMHF_INJECTED, WM_LBUTTONDOWN, SetWindowPos,
        SWP_NOMOVE, SWP_NOSIZE, SWP_NOACTIVATE,
    };

    const WINDOW_W: i32 = 680;
    const WINDOW_H: i32 = 180;
    const FPS_MS: u64 = 33;
    const IDLE_EXIT_SECS: u64 = 30;
    // after the last packet the overlay holds still for a moment so the user
    // can read the outcome, then fades out — a parked fake cursor is residue
    const FADE_HOLD_MS: u64 = 1500;
    const FADE_MS: f64 = 600.0;
    // dot + bubble geometry (physical px): the dot is deliberately small —
    // it must mark a point, not cover it
    const DOT_R: f32 = 8.0;
    const BUBBLE_W: f32 = 300.0;
    const BUBBLE_H: f32 = 56.0;
    // the dot's home position inside the window bitmap
    const DOT_HOME: (i32, i32) = (70, 110);

    // main-session control overlay: a separate full-screen layered window.
    // It is intentionally thin — a marker, not a frame — and the glow layers
    // widen with the display scale instead of staying 2 px at 4K.
    const CONTROL_FPS_MS: u64 = 33;
    const CONTROL_LEASE_MS: u64 = 12_000;
    const CONTROL_TAIL_MS: u64 = 700;
    const CONTROL_INTERRUPT_HOLD_MS: u64 = 30_000;

    static RUNNING: AtomicBool = AtomicBool::new(false);
    /// set by the WH_MOUSE_LL callback; the pump turns it into a marker file
    pub(crate) static INTERRUPT_PENDING: AtomicBool = AtomicBool::new(false);

    /// `control_overlay::ControlOverlay` owns the click-through edge/tip
    /// windows. It draws only when the settings packet asks for it; the low-level
    /// mouse hook is installed only while click-interrupt is on and the overlay
    /// is live.
    struct ControlState {
        lease_until: std::time::Instant,
        border: bool,
        tip: bool,
        interrupt: bool,
        interrupted: bool,
        detail: String,
        task: String,
    }

    impl ControlState {
        fn new() -> Self {
            ControlState {
                lease_until: std::time::Instant::now() - Duration::from_secs(1),
                border: false,
                tip: false,
                interrupt: false,
                interrupted: false,
                detail: String::new(),
                task: "main".into(),
            }
        }
        fn active(&self) -> bool {
            std::time::Instant::now() < self.lease_until
        }
        fn visible(&self) -> bool {
            self.active() && (self.border || self.tip)
        }
    }

    fn control_screen() -> (i32, i32, i32, i32) {
        // primary display only: the centre tip must land on the screen the
        // user is looking at, not on the midpoint of a multi-monitor desktop
        unsafe {
            (0, 0, GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN))
        }
    }

    /// Primary monitor work area: the screen minus the taskbar / appbars.
    /// The control frame must stay inside this rectangle, otherwise its bottom
    /// edge is drawn under the taskbar even though every layer is topmost.
    pub(crate) fn control_area() -> (i32, i32, i32, i32) {
        unsafe {
            let pt = POINT { x: 0, y: 0 };
            let mon = MonitorFromPoint(pt, MONITOR_DEFAULTTOPRIMARY);
            let mut info = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if GetMonitorInfoW(mon, &mut info).as_bool() {
                let r = info.rcWork;
                let w = (r.right - r.left).max(1);
                let h = (r.bottom - r.top).max(1);
                return (r.left, r.top, w, h);
            }
            control_screen()
        }
    }

    fn control_dpi() -> f32 {
        unsafe {
            let dc = GetDC(HWND::default());
            let dpi = GetDeviceCaps(dc, LOGPIXELSX).max(96) as f32 / 96.0;
            ReleaseDC(HWND::default(), dc);
            dpi.clamp(1.0, 3.0)
        }
    }

    fn apply_control(state: &mut ControlState, v: &Value) {
        let was_active = state.active();
        if v.get("active").and_then(|a| a.as_bool()).unwrap_or(false) {
            state.border = v.get("border").and_then(|x| x.as_bool()).unwrap_or(false);
            state.tip = v.get("tip").and_then(|x| x.as_bool()).unwrap_or(false);
            state.interrupt = v.get("interrupt").and_then(|x| x.as_bool()).unwrap_or(false);
            state.detail = v
                .get("detail")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string();
            state.lease_until = std::time::Instant::now() + Duration::from_millis(CONTROL_LEASE_MS);
            if !was_active {
                state.interrupted = false;
            }
        } else {
            // Already idle: a read-only command still calls end(), and
            // restarting the tail here made every state/screenshot/wait
            // command light a stale frame for another 700 ms.
            if !was_active {
                return;
            }
            // release: a short tail prevents a strobe between back-to-back
            // actions, but a user interrupt keeps its status readable longer
            let tail = if state.interrupted {
                CONTROL_INTERRUPT_HOLD_MS
            } else {
                CONTROL_TAIL_MS
            };
            state.lease_until = std::time::Instant::now() + Duration::from_millis(tail);
        }
    }

    unsafe extern "system" fn low_level_mouse(
        code: i32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        if code >= 0 && wparam.0 == WM_LBUTTONDOWN as usize {
            let info = &*(lparam.0 as *const MSLLHOOKSTRUCT);
            // injected events are the agent's own clicks. Only a real user
            // press may break the control loop.
            if info.flags & LLMHF_INJECTED == 0 {
                INTERRUPT_PENDING.store(true, Ordering::SeqCst);
            }
        }
        CallNextHookEx(HHOOK::default(), code, wparam, lparam)
    }


    extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        if msg == 0x0010 {
            // WM_CLOSE
            unsafe {
                PostQuitMessage(0);
            }
            LRESULT(0)
        } else {
            unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
        }
    }


    struct HostState {
        phase: &'static str,
        verb: String,
        tag: String,
        detail: String,
        target: (i32, i32),
        current: (f64, f64),
        glide_from: (f64, f64),
        glide_start: std::time::Instant,
        click: bool,
        ok: Option<bool>,
        ripple_start: Option<std::time::Instant>,
        /// false until the first packet: the very first appearance must JUMP to
        /// its target, not glide in from the virtual-screen origin
        anchored: bool,
        /// 子会话里的持久 AI 光标——keep 包把它钉在
        /// 最后一次动作的位置上，空闲不淡出（用户接管经 cursor_hide 收起）
        persistent: bool,
    }

    impl HostState {
        fn ripple_t(&self) -> f32 {
            match self.ripple_start {
                Some(t0) => ((t0.elapsed().as_millis() as f32) / 600.0).clamp(0.0, 1.0),
                None => 0.0,
            }
        }
    }

    /// Truncate to a pixel budget: CJK/fullwidth glyphs count ~2× an ASCII
    /// char. Keeps one-line details inside the bubble instead of wrapping.
    fn fit_width(s: &str, max_px: f32) -> String {
        let mut w = 0.0;
        let mut end = s.len();
        for (i, c) in s.char_indices() {
            let cw = if (c as u32) > 0x2E7F { 12.5 } else { 6.5 };
            if w + cw > max_px {
                end = i;
                break;
            }
            w += cw;
        }
        s[..end].to_string()
    }

    fn apply(state: &mut HostState, v: &Value) {
        if std::env::var("CUA_PREVIEW_DEBUG")
            .map(|x| x != "0" && !x.eq_ignore_ascii_case("false"))
            .unwrap_or(false)
        {
            eprintln!(
                "[preview] {} {} @ {:?},{:?} ({})",
                v.get("phase").and_then(|p| p.as_str()).unwrap_or("?"),
                v.get("verb").and_then(|s| s.as_str()).unwrap_or("?"),
                v.get("x").and_then(|x| x.as_i64()),
                v.get("y").and_then(|y| y.as_i64()),
                v.get("detail").and_then(|s| s.as_str()).unwrap_or(""),
            );
        }
        let phase = v
            .get("phase")
            .and_then(|p| p.as_str())
            .unwrap_or("post")
            .to_string();
        state.verb = v
            .get("verb")
            .and_then(|s| s.as_str())
            .unwrap_or("动作")
            .to_string();
        state.tag = v
            .get("tag")
            .and_then(|s| s.as_str())
            .unwrap_or("")
            .to_string();
        state.detail = fit_width(
            v.get("detail").and_then(|s| s.as_str()).unwrap_or(""),
            BUBBLE_W - 28.0,
        );
        state.click = v.get("click").and_then(|c| c.as_bool()).unwrap_or(false);
        state.ok = v.get("ok").and_then(|o| o.as_bool());
        if let (Some(x), Some(y)) = (
            v.get("x").and_then(|n| n.as_i64()).map(|n| n as i32),
            v.get("y").and_then(|n| n.as_i64()).map(|n| n as i32),
        ) {
            state.glide_from = if state.anchored {
                state.current
            } else {
                (x as f64, y as f64) // first appearance: jump, don't glide
            };
            state.target = (x, y);
            state.anchored = true;
            state.glide_start = std::time::Instant::now();
        }
        state.phase = match phase.as_str() {
            "pre" => "pre",
            "act" => "act",
            _ => "post",
        };
        if state.phase == "post" && state.click && state.ok != Some(false) {
            state.ripple_start = Some(std::time::Instant::now());
        }
        // keep 包 = 持久 AI 光标；主桌面包保持淡出语义
        state.persistent = v
            .get("keep")
            .and_then(|k| k.as_bool())
            .unwrap_or(false);
    }

    struct Ui {
        hwnd: HWND,
        mem_dc: HDC,
        dib: HBITMAP,
        old_bmp: HGDIOBJ,
        bits: *mut u8,
        bmp: *mut GpBitmap,
        graphics: *mut GpGraphics,
        font_main: *mut GpFont,
        font_dim: *mut GpFont,
        family: *mut GpFontFamily,
        bubble_brush: *mut GpBrush,
        text_brush: *mut GpBrush,
        dim_brush: *mut GpBrush,
        /// New default: agent-style gradient arrow. `classic` is kept as the
        /// archived dot-and-bubble fallback (`CUA_CURSOR_STYLE=classic`).
        agent_cursor: bool,
        /// Exact blue-white triangle sheet decoded once at host startup. The Vec
        /// must outlive the GDI+ bitmap, which wraps this scan0 buffer.
        agent_bmp: *mut GpBitmap,
        agent_pixels: Vec<u8>,
        /// Faint copies of the same triangle for the short motion trail.
        trail_bmps: Vec<*mut GpBitmap>,
        trail_pixels: Vec<Vec<u8>>,
    }

    unsafe impl Send for Ui {}

    // ---------------------------------------------------------- control UI
    // Separate from the 680×180 pointer bitmap because the border must cover
    // the whole primary display. Everything here is best-effort: if GDI+ or a
    // hook fails, the action still runs and the user simply sees no overlay.

    struct ControlUi {
        hwnd: HWND,
        mem_dc: HDC,
        dib: HBITMAP,
        old_bmp: HGDIOBJ,
        bits: *mut u8,
        bmp: *mut GpBitmap,
        graphics: *mut GpGraphics,
        font_title: *mut GpFont,
        font_body: *mut GpFont,
        font_hint: *mut GpFont,
        family: *mut GpFontFamily,
        panel_brush: *mut GpBrush,
        title_brush: *mut GpBrush,
        body_brush: *mut GpBrush,
        hint_brush: *mut GpBrush,
        format: *mut GpStringFormat,
        screen: (i32, i32, i32, i32),
        scale: f32,
        hinstance: HINSTANCE,
        hook: HHOOK,
        hook_failed: bool,
        visible: bool,
    }

    unsafe impl Send for ControlUi {}

    unsafe fn rounded_path(x: f32, y: f32, w: f32, h: f32, r: f32) -> Option<*mut GpPath> {
        if w <= 0.0 || h <= 0.0 {
            return None;
        }
        let d = (r * 2.0).min(w).min(h).max(1.0);
        let mut path: *mut GpPath = std::ptr::null_mut();
        if GdipCreatePath(FillModeAlternate, &mut path) != Status(0) {
            return None;
        }
        let _ = GdipAddPathArc(path, x, y, d, d, 180.0, 90.0);
        let _ = GdipAddPathArc(path, x + w - d, y, d, d, 270.0, 90.0);
        let _ = GdipAddPathArc(path, x + w - d, y + h - d, d, d, 0.0, 90.0);
        let _ = GdipAddPathArc(path, x, y + h - d, d, d, 90.0, 90.0);
        let _ = GdipClosePathFigure(path);
        Some(path)
    }

    impl ControlUi {
        unsafe fn new(hinstance: HINSTANCE, below: HWND) -> Option<Self> {
            let (sx, sy, w, h) = control_screen();
            if w <= 0 || h <= 0 {
                return None;
            }
            let scale = control_dpi();
            let class_name: Vec<u16> = "cua-control-overlay\0".encode_utf16().collect();
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(wndproc),
                hInstance: hinstance.into(),
                lpszClassName: PCWSTR::from_raw(class_name.as_ptr()),
                ..Default::default()
            };
            RegisterClassExW(&wc);
            let ex = WS_EX_LAYERED
                | WS_EX_TRANSPARENT
                | WS_EX_TOPMOST
                | WS_EX_NOACTIVATE
                | WS_EX_TOOLWINDOW;
            let hwnd = CreateWindowExW(
                ex,
                PCWSTR::from_raw(class_name.as_ptr()),
                PCWSTR::null(),
                WS_POPUP,
                sx,
                sy,
                w,
                h,
                None,
                None,
                hinstance,
                None,
            )
            .ok()?;
            // keep the dot/bubble above the frame and the centre panel: both
            // are topmost, and the pointer window is older, so explicitly
            // place the control window directly below it.
            if !below.is_invalid() {
                let _ = SetWindowPos(
                    hwnd,
                    below,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                );
            }
            let mut bmi = BITMAPINFO::default();
            bmi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
            bmi.bmiHeader.biWidth = w;
            bmi.bmiHeader.biHeight = -h;
            bmi.bmiHeader.biPlanes = 1;
            bmi.bmiHeader.biBitCount = 32;
            bmi.bmiHeader.biCompression = BI_RGB.0;
            let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
            let screen_dc = GetDC(HWND::default());
            let dib = CreateDIBSection(screen_dc, &bmi, DIB_RGB_COLORS, &mut bits, None, 0).ok()?;
            let mem_dc = CreateCompatibleDC(screen_dc);
            ReleaseDC(HWND::default(), screen_dc);
            let old_bmp = SelectObject(mem_dc, HGDIOBJ(dib.0));
            const PIXEL_32BPP_ARGB: i32 = 0x0026200A;
            let mut bmp: *mut GpBitmap = std::ptr::null_mut();
            if GdipCreateBitmapFromScan0(
                w,
                h,
                w * 4,
                PIXEL_32BPP_ARGB,
                Some(bits as *const u8),
                &mut bmp,
            ) != Status(0)
            {
                return None;
            }
            let mut graphics: *mut GpGraphics = std::ptr::null_mut();
            if GdipGetImageGraphicsContext(bmp as *mut GpImage, &mut graphics) != Status(0) {
                return None;
            }
            GdipSetSmoothingMode(graphics, SmoothingModeAntiAlias);
            let name_w: Vec<u16> = "Microsoft YaHei UI\0".encode_utf16().collect();
            let mut family: *mut GpFontFamily = std::ptr::null_mut();
            if GdipCreateFontFamilyFromName(
                PCWSTR::from_raw(name_w.as_ptr()),
                std::ptr::null_mut(),
                &mut family,
            ) != Status(0)
            {
                let fb: Vec<u16> = "Segoe UI\0".encode_utf16().collect();
                if GdipCreateFontFamilyFromName(
                    PCWSTR::from_raw(fb.as_ptr()),
                    std::ptr::null_mut(),
                    &mut family,
                ) != Status(0)
                {
                    return None;
                }
            }
            let mut font_title: *mut GpFont = std::ptr::null_mut();
            let mut font_body: *mut GpFont = std::ptr::null_mut();
            let mut font_hint: *mut GpFont = std::ptr::null_mut();
            if GdipCreateFont(family, 16.0 * scale, FontStyleRegular.0, UnitPixel, &mut font_title)
                != Status(0)
            {
                return None;
            }
            if GdipCreateFont(family, 12.5 * scale, FontStyleRegular.0, UnitPixel, &mut font_body)
                != Status(0)
            {
                return None;
            }
            if GdipCreateFont(family, 11.5 * scale, FontStyleRegular.0, UnitPixel, &mut font_hint)
                != Status(0)
            {
                return None;
            }
            let mut panel: *mut GpSolidFill = std::ptr::null_mut();
            let mut title: *mut GpSolidFill = std::ptr::null_mut();
            let mut body: *mut GpSolidFill = std::ptr::null_mut();
            let mut hint: *mut GpSolidFill = std::ptr::null_mut();
            if GdipCreateSolidFill(argb(222, 10, 16, 24), &mut panel) != Status(0)
                || GdipCreateSolidFill(argb(255, 255, 255, 255), &mut title) != Status(0)
                || GdipCreateSolidFill(argb(205, 226, 238, 248), &mut body) != Status(0)
                || GdipCreateSolidFill(argb(220, 255, 196, 84), &mut hint) != Status(0)
            {
                return None;
            }
            let mut format: *mut GpStringFormat = std::ptr::null_mut();
            if GdipCreateStringFormat(0, 0, &mut format) != Status(0) {
                return None;
            }
            let _ = GdipSetStringFormatAlign(format, StringAlignmentCenter);
            let _ = GdipSetStringFormatLineAlign(format, StringAlignmentNear);
            let _ = ShowWindow(hwnd, SW_HIDE);
            Some(ControlUi {
                hwnd,
                mem_dc,
                dib,
                old_bmp,
                bits: bits as *mut u8,
                bmp,
                graphics,
                font_title,
                font_body,
                font_hint,
                family,
                panel_brush: panel as *mut GpBrush,
                title_brush: title as *mut GpBrush,
                body_brush: body as *mut GpBrush,
                hint_brush: hint as *mut GpBrush,
                format,
                screen: (sx, sy, w, h),
                scale,
                hinstance,
                hook: HHOOK::default(),
                hook_failed: false,
                visible: false,
            })
        }

        unsafe fn dispose(&mut self) {
            if !self.hook.0.is_null() {
                let _ = UnhookWindowsHookEx(self.hook);
                self.hook = HHOOK::default();
            }
            let _ = DestroyWindow(self.hwnd);
            GdipDeleteFont(self.font_title);
            GdipDeleteFont(self.font_body);
            GdipDeleteFont(self.font_hint);
            GdipDeleteFontFamily(self.family);
            GdipDeleteStringFormat(self.format);
            GdipDeleteBrush(self.panel_brush);
            GdipDeleteBrush(self.title_brush);
            GdipDeleteBrush(self.body_brush);
            GdipDeleteBrush(self.hint_brush);
            GdipDeleteGraphics(self.graphics);
            GdipDisposeImage(self.bmp as *mut GpImage);
            let _ = SelectObject(self.mem_dc, self.old_bmp);
            let _ = DeleteObject(self.dib);
            let _ = DeleteDC(self.mem_dc);
        }

        unsafe fn sync_hook(&mut self, on: bool) {
            if on && self.hook.0.is_null() && !self.hook_failed {
                match SetWindowsHookExW(WH_MOUSE_LL, Some(low_level_mouse), self.hinstance, 0) {
                    Ok(h) => self.hook = h,
                    Err(e) => {
                        self.hook_failed = true;
                        eprintln!("control: low-level mouse hook failed: {e}");
                    }
                }
            } else if !on && !self.hook.0.is_null() {
                let _ = UnhookWindowsHookEx(self.hook);
                self.hook = HHOOK::default();
                self.hook_failed = false;
            }
        }

        unsafe fn set_visible(&mut self, visible: bool) {
            if visible == self.visible {
                return;
            }
            self.visible = visible;
            if visible {
                let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
            } else {
                let _ = ShowWindow(self.hwnd, SW_HIDE);
            }
        }

        unsafe fn frame(&self, state: &ControlState) {
            let (_, _, w, h) = self.screen;
            let n = (w as usize) * (h as usize) * 4;
            std::ptr::write_bytes(self.bits, 0, n);
            if !state.active() {
                return;
            }
            let scale = self.scale;
            // continuous bright→dim→bright breathing; never a hard reset to
            // full brightness when the cycle wraps.
            let now_ms = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis() as f32)
                .unwrap_or(0.0);
            let breath = 0.5 + 0.5 * (now_ms / 1600.0 * std::f32::consts::PI * 2.0).sin();
            let glow = 0.38 + 0.62 * breath;
            let (cr, cg, cb) = if state.interrupted {
                (255, 176, 32)
            } else {
                (56, 189, 248)
            };

            if state.border {
                // anti-aliased rounded-rectangle strokes. Nine closely spaced
                // rings approximate a smooth Gaussian halo instead of three
                // visible bands; the core stays ~1.3 px at 100% DPI, so the
                // frame reads as a highlight, not a border chrome.
                let inset = 4.0 * scale;
                let radius = 11.0 * scale;
                let core_alpha = 0.86_f32;
                for k in 0..9 {
                    let (offset, width, alpha) = if k == 0 {
                        (0.0, 1.3 * scale, core_alpha)
                    } else {
                        let kf = k as f32;
                        let falloff = (-(kf / 2.6).powi(2)).exp();
                        (kf * 1.1 * scale, 1.1 * scale, 0.24 * falloff)
                    };
                    let inset_px = inset + offset;
                    let x = inset_px;
                    let y = inset_px;
                    let rw = w as f32 - inset_px * 2.0;
                    let rh = h as f32 - inset_px * 2.0;
                    let Some(path) = rounded_path(x, y, rw, rh, radius) else {
                        continue;
                    };
                    let a = ((alpha * glow * 255.0) as u8).max(5);
                    let mut pen: *mut GpPen = std::ptr::null_mut();
                    if GdipCreatePen1(argb(a, cr, cg, cb), width, UnitPixel, &mut pen)
                        == Status(0)
                    {
                        let _ = GdipDrawPath(self.graphics, pen, path);
                        GdipDeletePen(pen);
                    }
                    GdipDeletePath(path);
                }
            }

            if state.tip {
                let pw = 360.0 * scale;
                let ph = 118.0 * scale;
                let px = (w as f32 - pw) * 0.5;
                let py = (h as f32 - ph) * 0.5;
                if let Some(path) = rounded_path(px, py, pw, ph, 18.0 * scale) {
                    let _ = GdipFillPath(self.graphics, self.panel_brush, path);
                    GdipDeletePath(path);
                }
                let mut edge: *mut GpPen = std::ptr::null_mut();
                if GdipCreatePen1(
                    argb((150.0 * glow) as u8, cr, cg, cb),
                    (1.0 * scale).max(1.0),
                    UnitPixel,
                    &mut edge,
                ) == Status(0)
                {
                    if let Some(path) = rounded_path(px, py, pw, ph, 18.0 * scale) {
                        let _ = GdipDrawPath(self.graphics, edge, path);
                        GdipDeletePath(path);
                    }
                    GdipDeletePen(edge);
                }
                // a short top accent makes the panel read as a status surface,
                // not a dialog: it never blocks the app's content.
                let _ = GdipFillRectangle(
                    self.graphics,
                    self.hint_brush,
                    px + 22.0 * scale,
                    py + 1.0 * scale,
                    pw - 44.0 * scale,
                    2.0 * scale,
                );

                let title = if state.interrupted {
                    "已打断 · AI 正在停止"
                } else {
                    "CUA 正在控制这台电脑"
                };
                let detail = fit_width(&state.detail, pw - 36.0 * scale);
                let hint = if state.interrupted {
                    "已收到用户点击，后续操作将停止"
                } else if state.interrupt {
                    "点击屏幕任意位置可打断"
                } else {
                    ""
                };
                let tx = px + 18.0 * scale;
                let tw = pw - 36.0 * scale;
                let title_rect = RectF {
                    X: tx,
                    Y: py + 15.0 * scale,
                    Width: tw,
                    Height: 28.0 * scale,
                };
                let body_rect = RectF {
                    X: tx,
                    Y: py + 43.0 * scale,
                    Width: tw,
                    Height: 24.0 * scale,
                };
                let hint_rect = RectF {
                    X: tx,
                    Y: py + 82.0 * scale,
                    Width: tw,
                    Height: 22.0 * scale,
                };
                draw_control_text(
                    self.graphics,
                    self.font_title,
                    title,
                    &title_rect,
                    self.format,
                    self.title_brush,
                );
                draw_control_text(
                    self.graphics,
                    self.font_body,
                    &detail,
                    &body_rect,
                    self.format,
                    self.body_brush,
                );
                if !hint.is_empty() {
                    draw_control_text(
                        self.graphics,
                        self.font_hint,
                        hint,
                        &hint_rect,
                        self.format,
                        self.hint_brush,
                    );
                }
            }
            GdipFlush(self.graphics, FlushIntentionFlush);
        }

        unsafe fn paint(&self, state: &ControlState) {
            self.frame(state);
            let _ = GdiFlush();
            let dst = POINT {
                x: self.screen.0,
                y: self.screen.1,
            };
            let size = SIZE {
                cx: self.screen.2,
                cy: self.screen.3,
            };
            let src = POINT { x: 0, y: 0 };
            let blend = BLENDFUNCTION {
                BlendOp: 0,
                BlendFlags: 0,
                SourceConstantAlpha: 255,
                AlphaFormat: 1,
            };
            let screen_dc = GetDC(HWND::default());
            let _ = UpdateLayeredWindow(
                self.hwnd,
                screen_dc,
                Some(&dst),
                Some(&size),
                self.mem_dc,
                Some(&src),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            );
            ReleaseDC(HWND::default(), screen_dc);
        }
    }

    impl Drop for ControlUi {
        fn drop(&mut self) {
            unsafe { self.dispose() }
        }
    }

    // ------------------------------------------------------- live inspector
    // A third whole-screen layered window, independent of the pointer and the
    // control septum. It is transparent to hit testing and never activates, so
    // the user can inspect a foreground app without the inspector stealing
    // focus. One canvas is created lazily the first time the switch is on.
    struct InspectorUi {
        hwnd: HWND,
        mem_dc: HDC,
        dib: HBITMAP,
        old_bmp: HGDIOBJ,
        bits: *mut u8,
        bmp: *mut GpBitmap,
        graphics: *mut GpGraphics,
        font: *mut GpFont,
        family: *mut GpFontFamily,
        text_brush: *mut GpBrush,
        label_brush: *mut GpBrush,
        panel_brush: *mut GpBrush,
        pens: [*mut GpPen; 5],
        screen: (i32, i32, i32, i32),
        visible: bool,
    }

    unsafe impl Send for InspectorUi {}

    #[allow(non_snake_case)]
    extern "system" fn inspector_wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
    }

    impl InspectorUi {
        unsafe fn new(hinstance: HINSTANCE, below: HWND) -> Option<Self> {
            let (sx, sy, w, h) = control_screen();
            if w <= 0 || h <= 0 {
                return None;
            }
            let scale = control_dpi();
            let class_name: Vec<u16> = "cua-inspector-overlay\0".encode_utf16().collect();
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(inspector_wndproc),
                hInstance: hinstance.into(),
                lpszClassName: PCWSTR::from_raw(class_name.as_ptr()),
                ..Default::default()
            };
            RegisterClassExW(&wc);
            let ex = WS_EX_LAYERED
                | WS_EX_TRANSPARENT
                | WS_EX_TOPMOST
                | WS_EX_NOACTIVATE
                | WS_EX_TOOLWINDOW;
            let hwnd = CreateWindowExW(
                ex,
                PCWSTR::from_raw(class_name.as_ptr()),
                PCWSTR::null(),
                WS_POPUP,
                sx,
                sy,
                w,
                h,
                None,
                None,
                hinstance,
                None,
            )
            .ok()?;
            // Keep it below the interactive pointer canvas so the arrow is not
            // covered by a control label when both are on screen.
            if !below.is_invalid() {
                let _ = SetWindowPos(
                    hwnd,
                    below,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                );
            }
            let mut bmi = BITMAPINFO::default();
            bmi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
            bmi.bmiHeader.biWidth = w;
            bmi.bmiHeader.biHeight = -h;
            bmi.bmiHeader.biPlanes = 1;
            bmi.bmiHeader.biBitCount = 32;
            bmi.bmiHeader.biCompression = BI_RGB.0;
            let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
            let screen_dc = GetDC(HWND::default());
            let dib = CreateDIBSection(screen_dc, &bmi, DIB_RGB_COLORS, &mut bits, None, 0).ok()?;
            let mem_dc = CreateCompatibleDC(screen_dc);
            ReleaseDC(HWND::default(), screen_dc);
            let old_bmp = SelectObject(mem_dc, HGDIOBJ(dib.0));
            const PIXEL_32BPP_ARGB: i32 = 0x0026200A;
            let mut bmp: *mut GpBitmap = std::ptr::null_mut();
            if GdipCreateBitmapFromScan0(
                w,
                h,
                w * 4,
                PIXEL_32BPP_ARGB,
                Some(bits as *const u8),
                &mut bmp,
            ) != Status(0)
            {
                return None;
            }
            let mut graphics: *mut GpGraphics = std::ptr::null_mut();
            if GdipGetImageGraphicsContext(bmp as *mut GpImage, &mut graphics) != Status(0) {
                return None;
            }
            GdipSetSmoothingMode(graphics, SmoothingModeAntiAlias);
            let name_w: Vec<u16> = "Microsoft YaHei UI\0".encode_utf16().collect();
            let mut family: *mut GpFontFamily = std::ptr::null_mut();
            if GdipCreateFontFamilyFromName(
                PCWSTR::from_raw(name_w.as_ptr()),
                std::ptr::null_mut(),
                &mut family,
            ) != Status(0)
            {
                let fb: Vec<u16> = "Segoe UI\0".encode_utf16().collect();
                if GdipCreateFontFamilyFromName(
                    PCWSTR::from_raw(fb.as_ptr()),
                    std::ptr::null_mut(),
                    &mut family,
                ) != Status(0)
                {
                    return None;
                }
            }
            let mut font: *mut GpFont = std::ptr::null_mut();
            if GdipCreateFont(family, 11.0 * scale, FontStyleRegular.0, UnitPixel, &mut font)
                != Status(0)
            {
                return None;
            }
            let mut text_brush: *mut GpSolidFill = std::ptr::null_mut();
            let mut label_brush: *mut GpSolidFill = std::ptr::null_mut();
            let mut panel_brush: *mut GpSolidFill = std::ptr::null_mut();
            if GdipCreateSolidFill(argb(255, 255, 255, 255), &mut text_brush) != Status(0)
                || GdipCreateSolidFill(argb(205, 10, 12, 16), &mut label_brush) != Status(0)
                || GdipCreateSolidFill(argb(225, 10, 12, 16), &mut panel_brush) != Status(0)
            {
                return None;
            }
            let colors = [
                argb(230, 74, 222, 128),   // UIA
                argb(235, 251, 146, 60),    // OCR
                argb(235, 248, 113, 113),   // detector
                argb(235, 196, 181, 253),   // fused
                argb(220, 147, 197, 253),   // caption
            ];
            let mut pens: [*mut GpPen; 5] = [std::ptr::null_mut(); 5];
            for (i, color) in colors.iter().enumerate() {
                if GdipCreatePen1(*color, 1.6 * scale, UnitPixel, &mut pens[i]) != Status(0) {
                    return None;
                }
            }
            Some(InspectorUi {
                hwnd,
                mem_dc,
                dib,
                old_bmp,
                bits: bits as *mut u8,
                bmp,
                graphics,
                font,
                family,
                text_brush: text_brush as *mut GpBrush,
                label_brush: label_brush as *mut GpBrush,
                panel_brush: panel_brush as *mut GpBrush,
                pens,
                screen: (sx, sy, w, h),
                visible: false,
            })
        }

        unsafe fn paint(&mut self, snap: &crate::inspector::Snapshot) {
            let w = self.screen.2 as f32;
            let h = self.screen.3 as f32;
            GdipGraphicsClear(self.graphics, 0);
            // Bigger boxes first: a full-window pane must not hide the small
            // buttons drawn later.
            let mut rects: Vec<&crate::inspector::BoxItem> = snap.boxes.iter().collect();
            rects.sort_by_key(|b| {
                std::cmp::Reverse((b.rect[2] as i64).saturating_mul(b.rect[3] as i64))
            });
            for b in rects {
                let x = b.rect[0] as f32 - self.screen.0 as f32;
                let y = b.rect[1] as f32 - self.screen.1 as f32;
                let bw = b.rect[2] as f32;
                let bh = b.rect[3] as f32;
                if x + bw < 0.0 || y + bh < 0.0 || x > w || y > h {
                    continue;
                }
                let pen = self.pens[b.kind as usize];
                let _ = GdipDrawRectangle(self.graphics, pen, x, y, bw, bh);
                let label = fit_width(&b.label, 300.0);
                if label.is_empty() {
                    continue;
                }
                let mut tw: f32 = 4.0;
                for c in label.chars() {
                    tw += if (c as u32) > 0x2E7F { 11.0 } else { 6.0 };
                }
                let lw = tw.min(310.0);
                let ly = if y >= 20.0 { y - 19.0 } else { y + bh + 2.0 };
                let _ = GdipFillRectangle(self.graphics, self.label_brush, x, ly, lw, 18.0);
                let rect = RectF { X: x + 4.0, Y: ly + 1.5, Width: lw - 4.0, Height: 16.0 };
                let wide: Vec<u16> = label.encode_utf16().collect();
                let _ = GdipDrawString(
                    self.graphics,
                    PCWSTR::from_raw(wide.as_ptr()),
                    wide.len() as i32,
                    self.font,
                    &rect,
                    std::ptr::null(),
                    self.text_brush,
                );
            }
            // Legend bottom-left: always says which window is being inspected
            // and how many boxes came from each source.
            let legend = format!("实时控件 · UIA {} · OCR/视觉 {}", snap.uia, snap.vision);
            let title = fit_width(&snap.title, 470.0);
            // Keep the legend clear of the Windows taskbar (typically 48–72
            // physical px at 100–150% DPI); bottom-left above it.
            let panel = RectF { X: 16.0, Y: h - 120.0, Width: 500.0, Height: 46.0 };
            let _ = GdipFillRectangle(
                self.graphics,
                self.panel_brush,
                panel.X,
                panel.Y,
                panel.Width,
                panel.Height,
            );
            let text1 = RectF { X: 24.0, Y: h - 115.0, Width: 484.0, Height: 20.0 };
            let text2 = RectF { X: 24.0, Y: h - 95.0, Width: 484.0, Height: 18.0 };
            for (text, rect) in [(&legend, &text1), (&title, &text2)] {
                if text.is_empty() {
                    continue;
                }
                let wide: Vec<u16> = text.encode_utf16().collect();
                let _ = GdipDrawString(
                    self.graphics,
                    PCWSTR::from_raw(wide.as_ptr()),
                    wide.len() as i32,
                    self.font,
                    rect,
                    std::ptr::null(),
                    self.text_brush,
                );
            }
            GdipFlush(self.graphics, FlushIntentionFlush);
            let _ = GdiFlush();
            let dst = POINT { x: self.screen.0, y: self.screen.1 };
            let size = SIZE { cx: self.screen.2, cy: self.screen.3 };
            let src = POINT { x: 0, y: 0 };
            let blend = BLENDFUNCTION {
                BlendOp: 0,
                BlendFlags: 0,
                SourceConstantAlpha: 255,
                AlphaFormat: 1,
            };
            let screen_dc = GetDC(HWND::default());
            let _ = UpdateLayeredWindow(
                self.hwnd,
                screen_dc,
                Some(&dst),
                Some(&size),
                self.mem_dc,
                Some(&src),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            );
            ReleaseDC(HWND::default(), screen_dc);
            if !self.visible {
                self.visible = true;
                let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
            }
        }

        unsafe fn hide(&mut self) {
            if self.visible {
                self.visible = false;
                let _ = ShowWindow(self.hwnd, SW_HIDE);
            }
        }

        unsafe fn dispose(&mut self) {
            let _ = DestroyWindow(self.hwnd);
            GdipDeleteFont(self.font);
            GdipDeleteFontFamily(self.family);
            GdipDeleteBrush(self.text_brush);
            GdipDeleteBrush(self.label_brush);
            GdipDeleteBrush(self.panel_brush);
            for p in self.pens.iter() {
                GdipDeletePen(*p);
            }
            GdipDeleteGraphics(self.graphics);
            GdipDisposeImage(self.bmp as *mut GpImage);
            let _ = SelectObject(self.mem_dc, self.old_bmp);
            let _ = DeleteObject(self.dib);
            let _ = DeleteDC(self.mem_dc);
            let _ = self.bits;
        }
    }

    impl Drop for InspectorUi {
        fn drop(&mut self) {
            unsafe { self.dispose() }
        }
    }

    unsafe fn draw_control_text(
        graphics: *mut GpGraphics,
        font: *mut GpFont,
        text: &str,
        rect: &RectF,
        format: *mut GpStringFormat,
        brush: *mut GpBrush,
    ) {
        if text.is_empty() {
            return;
        }
        let w: Vec<u16> = text.encode_utf16().collect();
        let _ = GdipDrawString(
            graphics,
            PCWSTR::from_raw(w.as_ptr()),
            w.len() as i32,
            font,
            rect,
            format,
            brush,
        );
    }

    fn use_agent_cursor() -> bool {
        if let Ok(v) = std::env::var("CUA_CURSOR_STYLE") {
            return !v.eq_ignore_ascii_case("classic");
        }
        let cfg = crate::util::load_config_json();
        !cfg.get("pointer_cursor_style")
            .and_then(|v| v.as_str())
            .map(|v| v.eq_ignore_ascii_case("classic"))
            .unwrap_or(false)
    }

    unsafe fn create_ui(hinstance: HINSTANCE, gdi_token: &mut usize) -> Option<Ui> {
        // GDI+ must be initialised before any Gdip* call — missing this is
        // why the first build failed with "window/GDI+ init failed"
        let si = GdiplusStartupInput {
            GdiplusVersion: 1,
            DebugEventCallback: 0,
            SuppressBackgroundThread: windows::Win32::Foundation::BOOL(0),
            SuppressExternalCodecs: windows::Win32::Foundation::BOOL(0),
        };
        let output: *mut GdiplusStartupOutput = std::ptr::null_mut();
        if GdiplusStartup(gdi_token, &si, output) != Status(0) {
            eprintln!("preview: GdiplusStartup failed");
            return None;
        }
        let class_name: Vec<u16> = "cua-pointer-preview\0".encode_utf16().collect();
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wndproc),
            hInstance: hinstance.into(),
            lpszClassName: PCWSTR::from_raw(class_name.as_ptr()),
            ..Default::default()
        };
        RegisterClassExW(&wc);
        let ex = WS_EX_LAYERED
            | WS_EX_TRANSPARENT
            | WS_EX_TOPMOST
            | WS_EX_NOACTIVATE
            | WS_EX_TOOLWINDOW;
        let hwnd = CreateWindowExW(
            ex,
            PCWSTR::from_raw(class_name.as_ptr()),
            PCWSTR::null(),
            WS_POPUP,
            0,
            0,
            WINDOW_W,
            WINDOW_H,
            None,
            None,
            hinstance,
            None,
        )
        .ok()?;
        // 32bpp top-down ARGB DIB — GDI+ draws premultiplied pixels into it,
        // UpdateLayeredWindow composites it onto the screen
        let mut bmi = BITMAPINFO::default();
        bmi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
        bmi.bmiHeader.biWidth = WINDOW_W;
        bmi.bmiHeader.biHeight = -WINDOW_H; // top-down
        bmi.bmiHeader.biPlanes = 1;
        bmi.bmiHeader.biBitCount = 32;
        bmi.bmiHeader.biCompression = BI_RGB.0;
        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        let screen_dc = GetDC(windows::Win32::Foundation::HWND::default());
        let dib = CreateDIBSection(screen_dc, &bmi, DIB_RGB_COLORS, &mut bits, None, 0).ok()?;
        let mem_dc = CreateCompatibleDC(screen_dc);
        ReleaseDC(windows::Win32::Foundation::HWND::default(), screen_dc);
        let old_bmp = SelectObject(mem_dc, HGDIOBJ(dib.0));
        // GDI+ via the HDC writes RGB but leaves the alpha channel at 0 — ULW's
        // AC_SRC_ALPHA blend then treats every pixel as fully transparent and
        // the overlay is invisible on screen even though ULW succeeds. Building
        // the Graphics from a bitmap wrapping the same scan0 writes premultiplied
        // ARGB straight into the DIB, which is what ULW needs.
        const PIXEL_32BPP_ARGB: i32 = 0x0026200A; // PixelFormat32bppARGB
        let mut bmp: *mut GpBitmap = std::ptr::null_mut();
        if GdipCreateBitmapFromScan0(WINDOW_W, WINDOW_H, WINDOW_W * 4,
                                     PIXEL_32BPP_ARGB, Some(bits as *const u8), &mut bmp) != Status(0) {
            return None;
        }
        let mut graphics: *mut GpGraphics = std::ptr::null_mut();
        if GdipGetImageGraphicsContext(bmp as *mut GpImage, &mut graphics) != Status(0) {
            return None;
        }
        GdipSetSmoothingMode(graphics, SmoothingModeAntiAlias);
        let name_w: Vec<u16> = "Microsoft YaHei UI\0".encode_utf16().collect();
        let mut family: *mut GpFontFamily = std::ptr::null_mut();
        if GdipCreateFontFamilyFromName(PCWSTR::from_raw(name_w.as_ptr()), std::ptr::null_mut(), &mut family) != Status(0) {
            let fb: Vec<u16> = "Segoe UI\0".encode_utf16().collect();
            if GdipCreateFontFamilyFromName(PCWSTR::from_raw(fb.as_ptr()), std::ptr::null_mut(), &mut family) != Status(0) {
                return None;
            }
        }
        let mut font_main: *mut GpFont = std::ptr::null_mut();
        let mut font_dim: *mut GpFont = std::ptr::null_mut();
        if GdipCreateFont(family, 15.0, FontStyleRegular.0, UnitPixel, &mut font_main) != Status(0) {
            return None;
        }
        if GdipCreateFont(family, 12.0, FontStyleRegular.0, UnitPixel, &mut font_dim) != Status(0) {
            return None;
        }
        let mut bubble_sf: *mut GpSolidFill = std::ptr::null_mut();
        let mut text_sf: *mut GpSolidFill = std::ptr::null_mut();
        let mut dim_sf: *mut GpSolidFill = std::ptr::null_mut();
        if GdipCreateSolidFill(0xE6101824_u32, &mut bubble_sf) != Status(0) {
            return None;
        }
        if GdipCreateSolidFill(0xFFFFFFFF_u32, &mut text_sf) != Status(0) {
            return None;
        }
        if GdipCreateSolidFill(0xB3FFFFFF_u32, &mut dim_sf) != Status(0) {
            return None;
        }
        let bubble_brush = bubble_sf as *mut GpBrush;
        let text_brush = text_sf as *mut GpBrush;
        let dim_brush = dim_sf as *mut GpBrush;
        // The viewer and the main desktop must use the same silhouette. Load
        // the exact blue-white triangle sheet embedded in the binary once.
        let mut agent_bmp: *mut GpBitmap = std::ptr::null_mut();
        let mut agent_pixels: Vec<u8> = Vec::new();
        let mut trail_bmps: Vec<*mut GpBitmap> = Vec::new();
        let mut trail_pixels: Vec<Vec<u8>> = Vec::new();
        if let Ok(decoded) = image::load_from_memory(include_bytes!("../assets/cursor-blue-white.png")) {
            let rgba = decoded.to_rgba8();
            let (w, h) = rgba.dimensions();
            let mut bgra = vec![0u8; (w * h * 4) as usize];
            for (i, px) in rgba.pixels().enumerate() {
                let o = i * 4;
                bgra[o] = px[2];
                bgra[o + 1] = px[1];
                bgra[o + 2] = px[0];
                bgra[o + 3] = px[3];
            }
            if GdipCreateBitmapFromScan0(
                w as i32,
                h as i32,
                (w * 4) as i32,
                PIXEL_32BPP_ARGB,
                Some(bgra.as_ptr()),
                &mut agent_bmp,
            ) == Status(0)
            {
                // Faint alpha-scaled siblings, kept alive with their scan0
                // buffers for the motion trail.
                for level in [104u8, 68, 40, 18] {
                    let mut faded = bgra.clone();
                    for px in faded.chunks_exact_mut(4) {
                        px[3] = (px[3] as u16 * level as u16 / 255) as u8;
                    }
                    let mut bmp: *mut GpBitmap = std::ptr::null_mut();
                    if GdipCreateBitmapFromScan0(
                        w as i32,
                        h as i32,
                        (w * 4) as i32,
                        PIXEL_32BPP_ARGB,
                        Some(faded.as_ptr()),
                        &mut bmp,
                    ) == Status(0)
                    {
                        trail_pixels.push(faded);
                        trail_bmps.push(bmp);
                    }
                }
                agent_pixels = bgra;
            }
        }
        Some(Ui {
            hwnd,
            mem_dc,
            dib,
            old_bmp,
            bits: bits as *mut u8,
            bmp,
            graphics,
            font_main,
            font_dim,
            family,
            bubble_brush,
            text_brush,
            dim_brush,
            agent_cursor: use_agent_cursor(),
            agent_bmp,
            agent_pixels,
            trail_bmps,
            trail_pixels,
        })
    }

    fn argb(a: u8, r: u8, g: u8, b: u8) -> u32 {
        ((a as u32) << 24) | ((r as u32) << 16) | ((g as u32) << 8) | (b as u32)
    }

    unsafe fn draw_frame(ui: &Ui, state: &mut HostState, dot: (i32, i32)) {
        // clear to fully transparent
        let n = (WINDOW_W * WINDOW_H * 4) as usize;
        std::ptr::write_bytes(ui.bits, 0, n);
        // one colour per phase, same palette as the browser's in-page cursor:
        // amber 即将 → blue 正在 → green 已, red is reserved for ✗
        let dot_c = match (state.phase, state.ok) {
            ("pre", _) => argb(255, 245, 158, 11),
            ("act", _) => argb(255, 59, 130, 246),
            ("post", Some(false)) => argb(255, 239, 68, 68),
            _ => argb(255, 34, 197, 94),
        };
        // Behind the bubble and the live tip: the faint moving tail.
        draw_arrow_trail(ui, state, dot);
        // bubble: right of the dot when it fits, otherwise flipped to the left;
        // above the dot unless that would leave the window
        let bx = {
            let right = dot.0 as f32 + if ui.agent_cursor { 26.0 } else { 16.0 };
            let left = dot.0 as f32 - if ui.agent_cursor { 26.0 } else { 16.0 } - BUBBLE_W;
            if right + BUBBLE_W <= (WINDOW_W - 4) as f32 {
                right
            } else {
                left.clamp(4.0, (WINDOW_W - 4) as f32 - BUBBLE_W)
            }
        };
        let mut by = dot.1 as f32 - 8.0 - BUBBLE_H;
        if by < 4.0 {
            by = dot.1 as f32 + 16.0;
        }
        let by = by.clamp(4.0, (WINDOW_H - 4) as f32 - BUBBLE_H);
        let _ = GdipFillRectangle(ui.graphics, ui.bubble_brush, bx, by, BUBBLE_W, BUBBLE_H);
        let mut pen: *mut GpPen = std::ptr::null_mut();
        if GdipCreatePen1(0x66000000, 1.0, UnitPixel, &mut pen) == Status(0) {
            let _ = GdipDrawRectangle(ui.graphics, pen, bx, by, BUBBLE_W, BUBBLE_H);
            GdipDeletePen(pen);
        }
        // text: line1 = phase + verb, line2 = detail
        let phase_word = match state.phase {
            "pre" => "即将",
            "act" => "正在",
            _ => {
                if state.ok == Some(false) {
                    "✗"
                } else {
                    "已"
                }
            }
        };
        let line1 = if state.tag.is_empty() {
            format!("{phase_word} {}\0", state.verb)
        } else {
            format!("{phase_word} [{}] {}\0", state.tag, state.verb)
        };
        let w1: Vec<u16> = line1.encode_utf16().collect();
        let w2: Vec<u16> = format!("{}\0", state.detail).encode_utf16().collect();
        let r1 = RectF { X: bx + 14.0, Y: by + 6.0, Width: BUBBLE_W - 24.0, Height: 24.0 };
        let _ = GdipDrawString(ui.graphics, PCWSTR::from_raw(w1.as_ptr()), (w1.len() - 1) as i32, ui.font_main, &r1, std::ptr::null(), ui.text_brush);
        let r2 = RectF { X: bx + 14.0, Y: by + 31.0, Width: BUBBLE_W - 24.0, Height: 20.0 };
        let _ = GdipDrawString(ui.graphics, PCWSTR::from_raw(w2.as_ptr()), (w2.len() - 1) as i32, ui.font_dim, &r2, std::ptr::null(), ui.dim_brush);
        // The new cursor is an agent-style blue-to-white arrow. The old dot is
        // retained verbatim as the archived fallback; it is used when the
        // classic style is selected or when a GDI+ path allocation fails.
        if ui.agent_cursor && draw_agent_arrow(ui, dot) {
            // arrow drawn; bubble + ripple below are shared by both styles
        } else {
            draw_classic_dot(ui, dot, dot_c);
        }
        // success ripple
        if state.phase == "post" && state.ok != Some(false) && state.click {
            let t = state.ripple_t();
            let r = DOT_R + 28.0 * t;
            let a = (220.0 * (1.0 - t)) as u8;
            let mut rpen: *mut GpPen = std::ptr::null_mut();
            if GdipCreatePen1(argb(a, 34, 197, 94), 2.5, UnitPixel, &mut rpen) == Status(0) {
                let _ = GdipDrawEllipse(ui.graphics, rpen, (dot.0 as f32) - r, (dot.1 as f32) - r, r * 2.0, r * 2.0);
                GdipDeletePen(rpen);
            }
        }
        // GDI+ renders lazily — without the flush, ULW reads the freshly-cleared
        // (all-zero) pixels and the overlay stays invisible forever
        GdipFlush(ui.graphics, FlushIntentionFlush);
    }

    /// Archived cursor: the original colored dot. Keep this path intact so the
    /// new visual can fall back without losing the preview feature.
    unsafe fn draw_classic_dot(ui: &Ui, dot: (i32, i32), dot_c: u32) {
        let mut fill: *mut GpSolidFill = std::ptr::null_mut();
        if GdipCreateSolidFill(dot_c, &mut fill) == Status(0) {
            let _ = GdipFillEllipse(ui.graphics, fill as *mut GpBrush, (dot.0 as f32) - DOT_R, (dot.1 as f32) - DOT_R, DOT_R * 2.0, DOT_R * 2.0);
            GdipDeleteBrush(fill as *mut GpBrush);
        }
        let mut bpen: *mut GpPen = std::ptr::null_mut();
        if GdipCreatePen1(argb(255, 255, 255, 255), 2.0, UnitPixel, &mut bpen) == Status(0) {
            let _ = GdipDrawEllipse(ui.graphics, bpen, (dot.0 as f32) - DOT_R, (dot.1 as f32) - DOT_R, DOT_R * 2.0, DOT_R * 2.0);
            GdipDeletePen(bpen);
        }
    }

    /// Exact blue-white triangle cursor. The PNG already carries the rounded
    /// silhouette and blue-to-white gradient; draw it with its tip pinned to
    /// `dot`. Keeping the asset square preserves the original proportions.
    unsafe fn draw_arrow_bitmap(ui: &Ui, bmp: *mut GpBitmap, dot: (i32, i32)) -> bool {
        if bmp.is_null() {
            return false;
        }
        let s = 1.1f32;
        let side = 24.0 * s;
        let tip_x = side * 63.0 / 256.0;
        let tip_y = side * 61.0 / 256.0;
        let _ = GdipSetInterpolationMode(ui.graphics, InterpolationModeHighQualityBicubic);
        GdipDrawImageRect(
            ui.graphics,
            bmp as *mut GpImage,
            dot.0 as f32 - tip_x,
            dot.1 as f32 - tip_y,
            side,
            side,
        ) == Status(0)
    }

    unsafe fn draw_agent_arrow(ui: &Ui, dot: (i32, i32)) -> bool {
        draw_arrow_bitmap(ui, ui.agent_bmp, dot)
    }

    /// Short ghost tail behind the live tip, drawn along the current glide
    /// direction. Four tiny offsets keep the trail readable in the 680px host
    /// window without needing a second full-screen surface.
    unsafe fn draw_arrow_trail(ui: &Ui, state: &HostState, dot: (i32, i32)) {
        if !ui.agent_cursor || ui.trail_bmps.is_empty() {
            return;
        }
        let t = state.glide_start.elapsed().as_millis() as f64 / super::GLIDE_MS as f64;
        if t >= 1.0 || t < 0.04 {
            return;
        }
        let dx = state.target.0 as f32 - state.glide_from.0 as f32;
        let dy = state.target.1 as f32 - state.glide_from.1 as f32;
        let len = (dx * dx + dy * dy).sqrt();
        if len < 8.0 {
            return;
        }
        let ux = dx / len;
        let uy = dy / len;
        for (i, bmp) in ui.trail_bmps.iter().enumerate() {
            let off = 10.0 + i as f32 * 12.0;
            let ghost = (
                dot.0 - (ux * off).round() as i32,
                dot.1 - (uy * off).round() as i32,
            );
            let _ = draw_arrow_bitmap(ui, *bmp, ghost);
        }
    }

    unsafe fn paint(hwnd: HWND, ui: &Ui, state: &mut HostState, alpha: u8) {
        // glide: ease-out cubic over GLIDE_MS
        let t = ((state.glide_start.elapsed().as_millis() as f64) / (super::GLIDE_MS as f64)).clamp(0.0, 1.0);
        let e = 1.0 - (1.0 - t).powi(3);
        state.current.0 = state.glide_from.0 + (state.target.0 as f64 - state.glide_from.0) * e;
        state.current.1 = state.glide_from.1 + (state.target.1 as f64 - state.glide_from.1) * e;
        // The dot must sit EXACTLY on the point the input will land on. Placing
        // the window at target-DOT_HOME and clamping that into the virtual
        // screen would drag the dot hundreds of px away from edge targets, so
        // instead the window is clamped first and the dot is drawn wherever the
        // target then falls inside the bitmap — the dot is pinned, the window
        // follows.
        let vs_x = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let vs_y = GetSystemMetrics(SM_YVIRTUALSCREEN);
        let vs_w = GetSystemMetrics(SM_CXVIRTUALSCREEN);
        let vs_h = GetSystemMetrics(SM_CYVIRTUALSCREEN);
        let dst_x = (state.current.0 as i32 - DOT_HOME.0).clamp(vs_x, vs_x + vs_w - WINDOW_W);
        let dst_y = (state.current.1 as i32 - DOT_HOME.1).clamp(vs_y, vs_y + vs_h - WINDOW_H);
        let dot = (
            state.current.0 as i32 - dst_x,
            state.current.1 as i32 - dst_y,
        );
        draw_frame(ui, state, dot);
        let _ = GdiFlush();
        let dst = POINT { x: dst_x, y: dst_y };
        let size = SIZE { cx: WINDOW_W, cy: WINDOW_H };
        let src = POINT { x: 0, y: 0 };
        let blend = BLENDFUNCTION {
            BlendOp: 0,     // AC_SRC_OVER
            BlendFlags: 0,
            // whole-window alpha: the idle fade-out ramps this to 0
            SourceConstantAlpha: alpha,
            AlphaFormat: 1, // AC_SRC_ALPHA
        };
        let screen_dc = GetDC(windows::Win32::Foundation::HWND::default());
        let ulw_r = UpdateLayeredWindow(
            hwnd,
            screen_dc,
            Some(&dst),
            Some(&size),
            ui.mem_dc,
            Some(&src),
            COLORREF(0),
            Some(&blend),
            ULW_ALPHA,
        );
        ReleaseDC(windows::Win32::Foundation::HWND::default(), screen_dc);
    }

    pub fn run() -> i32 {
        if RUNNING.swap(true, Ordering::SeqCst) {
            eprintln!("preview host already running in this session");
            return 1;
        }
        let pid = std::process::id();
        // take over from an orphaned host: a second `preview serve` would
        // otherwise leave the old one topmost on screen with a frozen frame it
        // can never repaint (nothing sends to its port any more)
        if let Some((old_port, old_pid)) = read_port() {
            if old_pid != pid && pid_alive(old_pid) {
                if let Ok(s) = UdpSocket::bind("127.0.0.1:0") {
                    let _ = s.send_to(b"{\"phase\":\"shutdown\"}", format!("127.0.0.1:{old_port}"));
                    for _ in 0..6 {
                        std::thread::sleep(Duration::from_millis(100));
                        if !pid_alive(old_pid) {
                            break;
                        }
                    }
                }
            }
        }
        let sock = (8767..=8790)
            .find_map(|p| UdpSocket::bind(("127.0.0.1", p)).ok())
            .or_else(|| UdpSocket::bind(("127.0.0.1", 0)).ok());
        let Some(sock) = sock else {
            eprintln!("preview: no UDP port available");
            return 1;
        };
        let _ = sock.set_read_timeout(Some(Duration::from_millis(400)));
        let port = sock.local_addr().map(|a| a.port()).unwrap_or(0);
        let sf = super::state_file();
        let _ = std::fs::write(&sf, json!({ "port": port, "pid": pid }).to_string());
        eprintln!("[cua-preview] listening on 127.0.0.1:{port} (pid {pid})");
        let (tx, rx) = mpsc::channel::<Value>();
        std::thread::spawn(move || {
            let mut buf = [0u8; 4096];
            loop {
                match sock.recv_from(&mut buf) {
                    Ok((n, _)) => {
                        let Ok(v) = serde_json::from_slice::<Value>(&buf[..n]) else {
                            continue;
                        };
                        if v.get("phase").and_then(|p| p.as_str()) == Some("shutdown") {
                            // forward and let the pump quit: exiting here would
                            // race (and lose) the pump's window/GDI+ teardown
                            // and state-file cleanup
                            let _ = tx.send(v);
                            return;
                        }
                        if tx.send(v).is_err() {
                            return;
                        }
                    }
                    Err(_) => { /* read timeout — keeps the loop cadence */ }
                }
            }
        });
        let code = pump(&rx, &sf);
        let _ = std::fs::remove_file(&sf);
        code
    }

    fn pump(rx: &Receiver<Value>, sf: &std::path::Path) -> i32 {
        unsafe {
            let hmodule = GetModuleHandleW(PCWSTR::null()).unwrap_or_default();
            let hinstance = HINSTANCE(hmodule.0);
            let class_name: Vec<u16> = "cua-pointer-preview\0".encode_utf16().collect();
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(wndproc),
                hInstance: hinstance.into(),
                lpszClassName: PCWSTR::from_raw(class_name.as_ptr()),
                ..Default::default()
            };
            RegisterClassExW(&wc);
            let mut gdi_token = 0usize;
            let Some(ui) = create_ui(hinstance, &mut gdi_token) else {
                eprintln!("preview: window/GDI+ init failed");
                return 1;
            };
            // ULW composites the content but does NOT show a hidden window —
            // without this the overlay is never visible on screen at all
            let _ = ShowWindow(ui.hwnd, SW_SHOWNOACTIVATE);

            let mut state = HostState {
                phase: "post",
                verb: String::new(),
                tag: String::new(),
                detail: String::new(),
                target: (0, 0),
                current: (0.0, 0.0),
                glide_from: (0.0, 0.0),
                glide_start: std::time::Instant::now() - Duration::from_secs(3600),
                click: false,
                ok: Some(true),
                ripple_start: None,
                anchored: false,
                persistent: false,
            };
            // nothing is painted until the first packet arrives: a layered
            // window that has never seen ULW is not composited at all, so a
            // freshly-started host leaves the screen clean instead of showing
            // a stray "已" frame at the virtual-screen origin
            let mut has_packet = false;
            let mut last_packet = std::time::Instant::now();
            let mut last_alpha = 255u8;
            let mut idle = std::time::Instant::now();
            let mut control_state = ControlState::new();
            let mut control_ui: Option<crate::control_overlay::ControlOverlay> = None;
            let mut control_failed = false;
            let mut last_control_paint = std::time::Instant::now() - Duration::from_secs(1);
            let mut last_tip_paint = std::time::Instant::now() - Duration::from_secs(1);
            let mut cursor_hide_at: Option<std::time::Instant> = None;
            // Live inspector is separate from the control lease: it follows
            // whichever window is foreground, not the agent's current action.
            let (inspector_tx, inspector_rx) = mpsc::channel();
            crate::inspector::start(inspector_tx);
            let mut inspector_ui: Option<InspectorUi> = None;
            let mut inspector_active = false;
            let mut quit = false;
            loop {
                let mut got = false;
                let mut control_got = false;
                while let Ok(snap) = inspector_rx.try_recv() {
                    inspector_active = snap.active;
                    if snap.active {
                        idle = std::time::Instant::now();
                        if inspector_ui.is_none() {
                            inspector_ui = InspectorUi::new(hinstance, ui.hwnd);
                        }
                        if let Some(canvas) = inspector_ui.as_mut() {
                            canvas.paint(&snap);
                        }
                    } else if let Some(canvas) = inspector_ui.as_mut() {
                        canvas.hide();
                    }
                }
                while let Ok(v) = rx.try_recv() {
                    idle = std::time::Instant::now();
                    if v.get("phase").and_then(|p| p.as_str()) == Some("shutdown") {
                        quit = true;
                        break;
                    }
                    if v.get("phase").and_then(|p| p.as_str()) == Some("control") {
                        apply_control(&mut control_state, &v);
                        control_got = true;
                        if v.get("active").and_then(|a| a.as_bool()) == Some(false) {
                            // End of a control action: the border keeps its short
                            // tail, but the fake cursor must not stay parked.
                            cursor_hide_at = Some(
                                std::time::Instant::now() + Duration::from_millis(CONTROL_TAIL_MS + 100),
                            );
                        }
                    } else if v.get("phase").and_then(|p| p.as_str()) == Some("cursor_hide") {
                        // 用户接管（宿主转发）：收起持久 AI 光标——立即走淡出
                        state.persistent = false;
                        last_packet = std::time::Instant::now()
                            - Duration::from_millis(FADE_HOLD_MS + FADE_MS as u64 + 100);
                        got = true;
                    } else {
                        apply(&mut state, &v);
                        got = true;
                    }
                }
                if quit {
                    break;
                }
                if got {
                    last_packet = std::time::Instant::now();
                    has_packet = true;
                }
                if control_state.active() {
                    // A new control action re-anchors the cursor; cancel hide.
                    cursor_hide_at = None;
                }
                if let Some(at) = cursor_hide_at {
                    if std::time::Instant::now() >= at && !control_state.active() {
                        cursor_hide_at = None;
                        // Child-session previews keep the cursor as an "AI is
                        // operating" marker; only the main preview fades it.
                        if !state.persistent {
                            last_packet = std::time::Instant::now()
                                - Duration::from_millis(FADE_HOLD_MS + FADE_MS as u64 + 100);
                            got = true;
                        }
                    }
                }
                // a real user click breaks the current control action: the
                // hook can only run in this process, so it leaves a marker the
                // next CLI command consumes before doing anything.
                let clicked = INTERRUPT_PENDING.swap(false, Ordering::SeqCst);
                if clicked && control_state.active() && control_state.interrupt {
                    control_state.interrupted = true;
                    control_state.lease_until =
                        std::time::Instant::now() + Duration::from_millis(CONTROL_INTERRUPT_HOLD_MS);
                    let hard_stop = crate::control_tip::take_stop();
                    crate::control::write_interrupt(
                        &control_state.task,
                        &control_state.detail,
                        hard_stop,
                    );
                    control_got = true;
                } else {
                    crate::control_tip::take_stop();
                }

                // The pill's "continue" button clears the latch. A paused
                // `cua wait` notices this within one poll and continues; the
                // next dispatch also stops refusing new commands.
                if crate::control_tip::take_resume() {
                    crate::control::clear_interrupt();
                    if control_state.interrupted {
                        control_state.interrupted = false;
                        control_state.lease_until = std::time::Instant::now()
                            + Duration::from_millis(CONTROL_LEASE_MS);
                    }
                    control_got = true;
                }

                // (re)build the full-screen surface lazily and after a display
                // mode / resolution change; the DIB dimensions are physical px.
                let wanted_control = control_area();
                let wanted_screen = control_screen();
                if let Some(c) = control_ui.as_ref() {
                    if c.screen() != wanted_control {
                        control_ui = None;
                        control_failed = false;
                    }
                }
                if let Some(c) = inspector_ui.as_ref() {
                    if c.screen != wanted_screen {
                        inspector_ui = None;
                    }
                }
                if control_state.active()
                    && (control_state.border || control_state.tip || control_state.interrupt)
                    && control_ui.is_none()
                    && !control_failed
                {
                    control_ui = crate::control_overlay::ControlOverlay::new(
                        hinstance,
                        ui.hwnd,
                    );
                    if control_ui.is_none() {
                        control_failed = true;
                        eprintln!("control: control overlay init failed");
                    }
                }
                if let Some(c) = control_ui.as_mut() {
                    // Keep the lightweight hook alive while paused so the
                    // resume button still works even if the tiny layered hit
                    // window is not hit-testable on this compositor.
                    c.sync_hook(control_state.active() && control_state.interrupt);
                    let visible = control_state.visible();
                    let snapshot = crate::control_overlay::Snapshot {
                        active: control_state.active(),
                        border: control_state.border,
                        tip: control_state.tip,
                        interrupt: control_state.interrupt,
                        interrupted: control_state.interrupted,
                    };
                    if visible
                        && (control_got
                            || last_control_paint.elapsed()
                                >= Duration::from_millis(CONTROL_FPS_MS))
                    {
                        let tip_dirty_now = control_got
                            || last_tip_paint.elapsed() >= Duration::from_millis(100);
                        c.paint(&snapshot, tip_dirty_now);
                        last_control_paint = std::time::Instant::now();
                        if tip_dirty_now {
                            last_tip_paint = std::time::Instant::now();
                        }
                    } else if !visible {
                        c.paint(&snapshot, false);
                    }
                }
                // repaint only while something actually moves: a packet just
                // landed, the dot is gliding, a ripple is expanding, or the
                // idle fade is running. A settled overlay costs no GDI+ work.
                // Packets without coordinates (bare key/type) never paint
                // before the dot has a real anchor — a corner (0,0) frame
                // would be a lie about where the input goes.
                if has_packet && state.anchored {
                    let glide_active = state.glide_start.elapsed().as_millis() < GLIDE_MS;
                    let ripple_active = state
                        .ripple_start
                        .map_or(false, |t| t.elapsed().as_millis() < 600);
                    let since = last_packet.elapsed().as_millis();
                    // 子会话里的持久 AI 光标不淡出，
                    // 常驻标记"AI 正在操作"；主桌面预览保持原有淡出语义
                    let fade_t = if state.persistent {
                        0.0
                    } else if since > FADE_HOLD_MS as u128 + FADE_MS as u128 {
                        1.0
                    } else if since > FADE_HOLD_MS as u128 {
                        (since - FADE_HOLD_MS as u128) as f64 / FADE_MS
                    } else {
                        0.0
                    };
                    let alpha = (255.0 * (1.0 - fade_t)) as u8;
                    if got
                        || glide_active
                        || ripple_active
                        || (fade_t > 0.0 && alpha != last_alpha)
                    {
                        paint(ui.hwnd, &ui, &mut state, alpha);
                        last_alpha = alpha;
                    }
                }
                // non-blocking message pump
                let mut msg = MSG::default();
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    if msg.message == WM_QUIT {
                        quit = true;
                    }
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
                if quit {
                    break;
                }
                if idle.elapsed() > Duration::from_secs(IDLE_EXIT_SECS) && !inspector_active {
                    break;
                }
                std::thread::sleep(Duration::from_millis(FPS_MS));
            }
            drop(inspector_ui);
            drop(control_ui);
            let _ = DestroyWindow(ui.hwnd);
            GdipDeleteFont(ui.font_main);
            GdipDeleteFont(ui.font_dim);
            GdipDeleteFontFamily(ui.family);
            GdipDeleteBrush(ui.bubble_brush);
            GdipDeleteBrush(ui.text_brush);
            GdipDeleteBrush(ui.dim_brush);
            GdipDeleteGraphics(ui.graphics);
            if !ui.agent_bmp.is_null() {
                GdipDisposeImage(ui.agent_bmp as *mut GpImage);
            }
            for bmp in &ui.trail_bmps {
                if !bmp.is_null() {
                    GdipDisposeImage(*bmp as *mut GpImage);
                }
            }
            GdipDisposeImage(ui.bmp as *mut GpImage);
            GdiplusShutdown(gdi_token);
            let _ = SelectObject(ui.mem_dc, ui.old_bmp);
            let _ = DeleteObject(ui.dib);
            let _ = DeleteDC(ui.mem_dc);
            0
        }
    }

}
