// activity.rs — desktop input clock shared by every cua process.
//
// The CLI is a set of short-lived processes: a one-shot command, an MCP tool
// child, or a request forwarded to the resident host. None of them can observe
// the user's keyboard for the next command, so the clock lives in a tiny
// per-user helper (`cua.exe __activity-serve`) that owns a Raw Input
// registration and answers one question over a named pipe:
//
//     how long has the desktop been quiet, split by keyboard and any device?
//
// Injected events arrive with `hDevice == NULL`, and cua's own SendInput calls
// carry AGENT_TAG, so the agent never looks like the user. When the helper is
// unavailable the caller falls back to GetLastInputInfo, which cannot separate
// keyboard from pointer input and does include injected events — the caller
// records `source` so a receipt never claims more than it measured.
use anyhow::{anyhow, Result};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, ERROR_PIPE_CONNECTED, HANDLE, HWND, LPARAM,
    LRESULT, WPARAM,
};
use windows::Win32::Storage::FileSystem::{
    FlushFileBuffers, ReadFile, WriteFile, FILE_FLAGS_AND_ATTRIBUTES, PIPE_ACCESS_DUPLEX,
};
use windows::Win32::System::Pipes::{
    CallNamedPipeW, ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe,
    PIPE_READMODE_MESSAGE, PIPE_TYPE_MESSAGE, PIPE_WAIT,
};
use windows::Win32::System::SystemInformation::GetTickCount64;
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::Input::{
    GetRawInputData, RegisterRawInputDevices, HRAWINPUT, RAWINPUT, RAWINPUTDEVICE, RAWINPUTHEADER,
    RIDEV_INPUTSINK, RID_INPUT,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, RegisterClassExW,
    TranslateMessage, MSG, WINDOW_EX_STYLE, WINDOW_STYLE, WM_INPUT, WNDCLASSEXW,
};

/// `dwExtraInfo` on every event cua injects. Low 32 bits are what Raw Input
/// reports back in RAWKEYBOARD.ExtraInformation / RAWMOUSE.ulExtraInformation,
/// which lets a future observer attribute an event without guessing.
pub const AGENT_TAG: usize = 0x4355_4131; // "CUA1"

/// How long cua believes the desktop has been quiet. `source` says whether a
/// real Raw Input observer measured it or the GetLastInputInfo fallback did.
#[derive(Clone, Copy, Debug)]
pub struct Stats {
    pub keyboard_idle_ms: u64,
    pub all_idle_ms: u64,
    /// Age of the observer when it answered. A young observer cannot vouch for
    /// a quiet window longer than its own age.
    pub observer_age_ms: u64,
    pub source: &'static str,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    Keyboard,
    All,
}

impl Scope {
    pub fn as_str(self) -> &'static str {
        match self {
            Scope::Keyboard => "keyboard",
            Scope::All => "all",
        }
    }
}

impl Stats {
    pub fn idle_ms(&self, scope: Scope) -> u64 {
        match scope {
            Scope::Keyboard => self.keyboard_idle_ms,
            Scope::All => self.all_idle_ms,
        }
    }
}

/// The quiet window the observer can actually vouch for: time since the last
/// input it saw, capped by its own age (a helper started 40 ms ago knows only
/// that the desktop has been quiet for 40 ms).
fn vouched(last_input: u64, started: u64, now: u64) -> u64 {
    let since_input = now.saturating_sub(last_input);
    let since_start = now.saturating_sub(started);
    since_input.min(since_start)
}

// ---------------------------------------------------------------- client side

static SPAWNED: AtomicBool = AtomicBool::new(false);

pub fn disabled() -> bool {
    matches!(
        std::env::var("CUA_ACTIVITY").as_deref(),
        Ok("0") | Ok("false") | Ok("off")
    )
}

fn pipe_name() -> Vec<u16> {
    let user = std::env::var("USERNAME").unwrap_or_default();
    let tag = crate::util::fnv1a(user.to_ascii_lowercase().as_bytes());
    let name = format!(
        "\\\\.\\pipe\\cua-activity-v1-{}-{:x}",
        crate::util::session(),
        tag
    );
    name.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Ask the observer. Returns None when the helper cannot be reached; callers
/// fall back to `fallback_stats()` rather than blocking on a broken pipe.
pub fn stats() -> Option<Stats> {
    if disabled() {
        return None;
    }
    if let Some(s) = query() {
        return Some(s);
    }
    // First call in a session pays the helper's start-up: a debug binary can
    // take over a second to load before it owns the pipe, so the retry budget
    // is generous. A helper that is already running answers on the first try.
    let _ = spawn_helper();
    for i in 0..40 {
        std::thread::sleep(Duration::from_millis(if i < 12 { 25 } else { 50 }));
        if let Some(s) = query() {
            return Some(s);
        }
    }
    fallback_stats()
}

/// GetLastInputInfo fallback: system-wide last input, keyboard and pointer
/// merged, and injected input included. Never claims keyboard separation.
pub fn fallback_stats() -> Option<Stats> {
    let mut li = LASTINPUTINFO {
        cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32,
        dwTime: 0,
    };
    let ok = unsafe { GetLastInputInfo(&mut li) };
    if !ok.as_bool() {
        return None;
    }
    let now = unsafe { GetTickCount64() };
    let now32 = now as u32;
    let idle = now32.wrapping_sub(li.dwTime) as u64;
    Some(Stats {
        keyboard_idle_ms: idle,
        all_idle_ms: idle,
        observer_age_ms: idle,
        source: "last-input",
    })
}

fn query() -> Option<Stats> {
    let name = pipe_name();
    let request = b"stats";
    let mut out = [0u8; 512];
    let mut read = 0u32;
    let ok = unsafe {
        CallNamedPipeW(
            PCWSTR::from_raw(name.as_ptr()),
            Some(request.as_ptr() as *const core::ffi::c_void),
            request.len() as u32,
            Some(out.as_mut_ptr() as *mut core::ffi::c_void),
            out.len() as u32,
            &mut read,
            700,
        )
    };
    if !ok.as_bool() || read == 0 {
        return None;
    }
    let text = std::str::from_utf8(&out[..read as usize]).ok()?;
    let v: serde_json::Value = serde_json::from_str(text.trim()).ok()?;
    if v.get("ok").and_then(|x| x.as_bool()) != Some(true) {
        return None;
    }
    Some(Stats {
        keyboard_idle_ms: v.get("keyboard_idle_ms").and_then(|x| x.as_u64())?,
        all_idle_ms: v.get("all_idle_ms").and_then(|x| x.as_u64())?,
        observer_age_ms: v.get("observer_age_ms").and_then(|x| x.as_u64())?,
        source: "raw-input",
    })
}

fn spawn_helper() -> bool {
    if SPAWNED.swap(true, Ordering::SeqCst) {
        return false;
    }
    let exe = match std::env::current_exe() {
        Ok(p) => p,
        Err(_) => return false,
    };
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const DETACHED_PROCESS: u32 = 0x0000_0008;
    // This helper outlives the command that started it. A spawn that let it
    // inherit the caller's stdout pipe would keep that pipe open for the rest
    // of the session, so every `cua do ... | ...` in the driver would hang.
    let mut cmd = std::process::Command::new(exe);
    cmd.arg("__activity-serve");
    crate::spawn::detached(&mut cmd, CREATE_NO_WINDOW | DETACHED_PROCESS).is_ok()
}

// ---------------------------------------------------------------- server side

static STARTED: AtomicU64 = AtomicU64::new(0);
static LAST_KEYBOARD: AtomicU64 = AtomicU64::new(0);
static LAST_ALL: AtomicU64 = AtomicU64::new(0);
static LAST_HIT: AtomicU64 = AtomicU64::new(0);

#[repr(align(8))]
struct Aligned([u8; 512]);

/// Entry point for `cua.exe __activity-serve`. Never returns.
pub fn serve() -> ! {
    std::process::exit(match serve_inner() {
        Ok(()) => 0,
        Err(e) => {
            let _ = e;
            1
        }
    });
}

fn serve_inner() -> Result<()> {
    let start = unsafe { GetTickCount64() };
    STARTED.store(start, Ordering::SeqCst);
    LAST_HIT.store(start, Ordering::SeqCst);

    // One observer per user/session. A second spawn loses the mutex and exits;
    // the client retries its query against the winner's pipe.
    let mutex_name: Vec<u16> = format!("Local\\cua-activity-v1-{}", crate::util::session())
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let mutex = unsafe { CreateMutexW(None, true, PCWSTR::from_raw(mutex_name.as_ptr())) };
    if mutex.is_err() {
        return Ok(());
    }
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        return Ok(());
    }
    let _keep_mutex = mutex.map_err(|e| anyhow!("activity mutex: {e}"))?;

    let hwnd = create_window()?;
    register_raw_input(hwnd)?;

    std::thread::Builder::new()
        .name("cua-activity-pipe".into())
        .spawn(pipe_loop)?;
    std::thread::Builder::new()
        .name("cua-activity-idle".into())
        .spawn(idle_watchdog)?;

    // Message pump for WM_INPUT. The window is never shown; DefWindowProcW
    // handles everything except the raw input notification.
    let mut msg = MSG::default();
    loop {
        let r = unsafe { GetMessageW(&mut msg, None, 0, 0) };
        if !r.as_bool() {
            break;
        }
        let _ = unsafe { TranslateMessage(&msg) };
        unsafe { DispatchMessageW(&msg) };
    }
    Ok(())
}

fn create_window() -> Result<HWND> {
    const CLASS: &str = "cua-activity-window-v1";
    let class: Vec<u16> = CLASS.encode_utf16().chain(std::iter::once(0)).collect();
    let wc = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        lpfnWndProc: Some(wndproc),
        lpszClassName: PCWSTR::from_raw(class.as_ptr()),
        ..Default::default()
    };
    unsafe {
        let _ = RegisterClassExW(&wc);
    }
    let hwnd = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR::from_raw(class.as_ptr()),
            PCWSTR::null(),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            windows::Win32::UI::WindowsAndMessaging::HWND_MESSAGE,
            None,
            None,
            None,
        )
    }
    .map_err(|e| anyhow!("activity window: {e}"))?;
    Ok(hwnd)
}

fn register_raw_input(hwnd: HWND) -> Result<()> {
    let devices = [
        RAWINPUTDEVICE {
            usUsagePage: 0x01,
            usUsage: 0x06, // keyboard
            dwFlags: RIDEV_INPUTSINK,
            hwndTarget: hwnd,
        },
        RAWINPUTDEVICE {
            usUsagePage: 0x01,
            usUsage: 0x02, // mouse
            dwFlags: RIDEV_INPUTSINK,
            hwndTarget: hwnd,
        },
    ];
    unsafe {
        RegisterRawInputDevices(&devices, std::mem::size_of::<RAWINPUTDEVICE>() as u32)
            .map_err(|e| anyhow!("RegisterRawInputDevices: {e}"))?;
    }
    Ok(())
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_INPUT {
        note_raw(lparam);
        return LRESULT(0);
    }
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

fn note_raw(lparam: LPARAM) {
    let hri = HRAWINPUT(lparam.0 as *mut core::ffi::c_void);
    let mut size = 0u32;
    let probe = unsafe {
        GetRawInputData(
            hri,
            RID_INPUT,
            None,
            &mut size,
            std::mem::size_of::<RAWINPUTHEADER>() as u32,
        )
    };
    if probe == u32::MAX || size == 0 || size as usize > 512 {
        return;
    }
    let mut buf = Aligned([0u8; 512]);
    let n = unsafe {
        GetRawInputData(
            hri,
            RID_INPUT,
            Some(buf.0.as_mut_ptr() as *mut core::ffi::c_void),
            &mut size,
            std::mem::size_of::<RAWINPUTHEADER>() as u32,
        )
    };
    if n == u32::MAX || n == 0 {
        return;
    }
    let raw = unsafe { &*(buf.0.as_ptr() as *const RAWINPUT) };
    // hDevice is NULL for SendInput-generated events. cua's own input must not
    // extend the user's activity window.
    if raw.header.hDevice.0.is_null() {
        return;
    }
    let now = unsafe { GetTickCount64() };
    match raw.header.dwType {
        1 => {
            LAST_KEYBOARD.store(now, Ordering::SeqCst);
            LAST_ALL.store(now, Ordering::SeqCst);
        }
        2 => {
            LAST_ALL.store(now, Ordering::SeqCst);
        }
        _ => {}
    }
}

fn stats_json() -> serde_json::Value {
    let now = unsafe { GetTickCount64() };
    let started = STARTED.load(Ordering::SeqCst);
    let kb = LAST_KEYBOARD.load(Ordering::SeqCst);
    let all = LAST_ALL.load(Ordering::SeqCst);
    serde_json::json!({
        "ok": true,
        "keyboard_idle_ms": if kb == 0 { now.saturating_sub(started) } else { vouched(kb, started, now) },
        "all_idle_ms": if all == 0 { now.saturating_sub(started) } else { vouched(all, started, now) },
        "observer_age_ms": now.saturating_sub(started),
    })
}

fn pipe_loop() -> Result<()> {
    let name = pipe_name();
    loop {
        let handle = unsafe {
            CreateNamedPipeW(
                PCWSTR::from_raw(name.as_ptr()),
                PIPE_ACCESS_DUPLEX,
                PIPE_TYPE_MESSAGE | PIPE_READMODE_MESSAGE | PIPE_WAIT,
                1,
                4096,
                4096,
                0,
                None,
            )
        };
        if handle.is_invalid() {
            return Err(anyhow!(
                "CreateNamedPipeW failed (0x{:08x})",
                unsafe { GetLastError() }.0
            ));
        }
        let connected = unsafe { ConnectNamedPipe(handle, None) };
        if connected.is_err() && unsafe { GetLastError() } != ERROR_PIPE_CONNECTED {
            unsafe {
                let _ = CloseHandle(handle);
            }
            continue;
        }
        let mut request = [0u8; 64];
        if let Ok(()) = unsafe { ReadFile(handle, Some(&mut request), None, None) } {
            let text = String::from_utf8_lossy(&request).to_string();
            if text.trim_start().starts_with("stats") {
                let body = serde_json::to_vec(&stats_json()).unwrap_or_default();
                LAST_HIT.store(unsafe { GetTickCount64() }, Ordering::SeqCst);
                let _ = unsafe { WriteFile(handle, Some(body.as_slice()), None, None) };
                let _ = unsafe { FlushFileBuffers(handle) };
            }
        }
        unsafe {
            let _ = DisconnectNamedPipe(handle);
            let _ = CloseHandle(handle);
        }
    }
}

/// The helper exists for the next command, not forever: an idle observer is an
/// idle process, and a fresh one re-seeds from GetLastInputInfo honestly.
fn idle_watchdog() {
    loop {
        std::thread::sleep(Duration::from_secs(30));
        let now = unsafe { GetTickCount64() };
        let last = LAST_HIT.load(Ordering::SeqCst);
        if now.saturating_sub(last) > 300_000 {
            std::process::exit(0);
        }
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vouched_is_capped_by_observer_age() {
        assert_eq!(vouched(1_000, 1_000, 3_000), 2_000);
        assert_eq!(vouched(2_900, 1_000, 3_000), 100);
        assert_eq!(vouched(0, 3_000, 3_000), 0);
    }
}
