// handle.rs — persistent app/window handles for the long-lived control host.
//
// The CLI is one process per call, so a handle cannot live in a stack variable.
// The host keeps the registry in memory and binds every handle to a process
// creation time (not just a PID), which makes the handle survive CLI calls
// while making a recycled PID/window unambiguous.
//
// This is deliberately a *selection* layer: minting a handle does not activate
// the window, read its UIA tree, or take an input lease.
use anyhow::{anyhow, bail, Result};
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::time::{SystemTime, UNIX_EPOCH};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::IsWindow;

use crate::win::{self, WinInfo};

const MAX_HANDLES: usize = 128;

#[derive(Default)]
pub struct Registry {
    entries: HashMap<String, Entry>,
    order: VecDeque<String>,
    seq: u64,
}

#[derive(Clone)]
enum Entry {
    App(AppRef),
    Window(WindowRef),
}

#[derive(Clone)]
struct AppRef {
    pid: u32,
    start: u64,
    process: String,
    exe_path: String,
    created: String,
}

#[derive(Clone)]
struct WindowRef {
    hwnd: isize,
    pid: u32,
    start: u64,
    created: String,
}

impl Registry {
    /// Mint (or reuse) an app handle selected by a window/process selector.
    /// The selector is the same grammar as `--window`; an empty selector means
    /// the current foreground window.
    pub fn mint_app(&mut self, selector: &str) -> Result<Value> {
        let info = self.window_for_selector(selector)?;
        let app = AppRef::from_window(&info)?;
        let app_handle = self.ensure_app(&app);
        let main = self.main_window_for(&app)?;
        let window_handle = self.ensure_window(&main)?;
        Ok(json!({
            "schema": "cua-object-v1",
            "ok": true,
            "app_handle": app_handle,
            "app": app_json(&app, &app_handle),
            "main_window": window_json(&main, &window_handle),
            "note": "selection only: no activation, no UIA read, no input lease",
        }))
    }

    /// Mint (or reuse) a window handle for one selector.
    pub fn mint_window(&mut self, selector: &str) -> Result<Value> {
        let info = self.window_for_selector(selector)?;
        let app = AppRef::from_window(&info)?;
        let app_handle = self.ensure_app(&app);
        let window_handle = self.ensure_window(&info)?;
        Ok(json!({
            "schema": "cua-object-v1",
            "ok": true,
            "app_handle": app_handle,
            "window_handle": window_handle,
            "window": window_json(&info, &window_handle),
            "note": "selection only: no activation, no UIA read, no input lease",
        }))
    }

    /// List windows for an app handle and mint stable handles for each.
    pub fn windows(&mut self, app_handle: &str) -> Result<Value> {
        let app = self.app_by_handle(app_handle)?;
        let windows = self.all_windows_for(&app)?;
        let mut out = Vec::new();
        for w in windows {
            let h = self.ensure_window(&w)?;
            out.push(window_json(&w, &h));
        }
        Ok(json!({
            "schema": "cua-object-windows-v1",
            "ok": true,
            "app_handle": app_handle,
            "app": app_json(&app, app_handle),
            "windows": out,
        }))
    }

    /// Resolve a handle to its current target without activating it.
    pub fn resolve(&mut self, token: &str) -> Result<Value> {
        let token = token.trim();
        let entry = self
            .entries
            .get(token)
            .cloned()
            .ok_or_else(|| anyhow!("HANDLE_UNKNOWN: '{token}' is not in this host's registry; re-mint with `cua app get` or `cua app window`"))?;
        match entry {
            Entry::App(app) => {
                validate_app(&app)?;
                let main = self.main_window_for(&app)?;
                let window_handle = self.ensure_window(&main)?;
                Ok(json!({
                    "schema": "cua-resolved-handle-v1",
                    "ok": true,
                    "handle": token,
                    "kind": "app",
                    "app_handle": token,
                    "window_handle": window_handle,
                    "window": window_json(&main, &window_handle),
                }))
            }
            Entry::Window(w) => {
                let info = validate_window(&w)?;
                let app_handle = self.find_app_for_pid(w.pid, w.start);
                Ok(json!({
                    "schema": "cua-resolved-handle-v1",
                    "ok": true,
                    "handle": token,
                    "kind": "window",
                    "app_handle": app_handle,
                    "window_handle": token,
                    "window": window_json(&info, token),
                }))
            }
        }
    }

    pub fn list(&self) -> Value {
        let mut out = Vec::new();
        for handle in &self.order {
            if let Some(entry) = self.entries.get(handle) {
                let (kind, label, pid, start) = match entry {
                    Entry::App(a) => ("app", a.process.clone(), a.pid, a.start),
                    Entry::Window(w) => (
                        "window",
                        win::snapshot_window(HWND(w.hwnd as *mut _))
                            .map(|i| i.title)
                            .unwrap_or_else(|| format!("hwnd:{:#x}", w.hwnd)),
                        w.pid,
                        w.start,
                    ),
                };
                let alive = match entry {
                    Entry::App(a) => win::process_start_time(a.pid) == Some(a.start),
                    Entry::Window(w) => validate_window(w).is_ok(),
                };
                out.push(json!({
                    "handle": handle,
                    "kind": kind,
                    "label": label,
                    "pid": pid,
                    "alive": alive,
                }));
            }
        }
        json!({
            "schema": "cua-object-handles-v1",
            "ok": true,
            "count": out.len(),
            "handles": out,
        })
    }

    pub fn release(&mut self, token: &str) -> bool {
        let removed = self.entries.remove(token).is_some();
        if removed {
            self.order.retain(|h| h != token);
        }
        removed
    }

    pub fn clear(&mut self) -> usize {
        let n = self.entries.len();
        self.entries.clear();
        self.order.clear();
        n
    }

    fn window_for_selector(&mut self, selector: &str) -> Result<WinInfo> {
        let sel = selector.trim();
        let hwnd = if let Some(token) = sel.strip_prefix("handle:") {
            let resolved = self.resolve(token)?;
            let h = resolved
                .get("window")
                .and_then(|w| w.get("hwnd"))
                .and_then(Value::as_i64)
                .ok_or_else(|| anyhow!("HANDLE_STALE: '{token}' has no live window"))?;
            HWND(h as isize as *mut _)
        } else if sel.is_empty() {
            win::foreground_hwnd()
        } else {
            win::resolve_window(sel)?
        };
        let info = win::snapshot_window(hwnd)
            .ok_or_else(|| anyhow!("HANDLE_STALE: the selected window is no longer alive"))?;
        if info.desktop_area {
            bail!("desktop/shell windows cannot be app or window objects");
        }
        Ok(info)
    }

    fn ensure_app(&mut self, app: &AppRef) -> String {
        if let Some(existing) = self.find_app_for_pid(app.pid, app.start) {
            return existing;
        }
        let handle = self.next_handle("app");
        self.entries.insert(handle.clone(), Entry::App(app.clone()));
        self.order.push_back(handle.clone());
        self.evict();
        handle
    }

    fn ensure_window(&mut self, info: &WinInfo) -> Result<String> {
        let start = win::process_start_time(info.pid)
            .ok_or_else(|| anyhow!("cannot read process start time for pid {}", info.pid))?;
        let w = WindowRef {
            hwnd: info.hwnd,
            pid: info.pid,
            start,
            created: crate::util::now_iso(),
        };
        // Reuse a live handle for this exact window; a dead entry with the same
        // HWND is removed so a recycled handle cannot point at a new window.
        if let Some(handle) = self.find_window_for(info.hwnd, info.pid, start) {
            return Ok(handle);
        }
        let stale: Vec<String> = self
            .order
            .iter()
            .filter(|h| {
                matches!(self.entries.get(*h), Some(Entry::Window(old)) if old.hwnd == info.hwnd)
            })
            .cloned()
            .collect();
        for h in stale {
            self.entries.remove(&h);
        }
        let handle = self.next_handle("win");
        self.entries.insert(handle.clone(), Entry::Window(w));
        self.order.push_back(handle.clone());
        self.evict();
        Ok(handle)
    }

    fn find_app_for_pid(&self, pid: u32, start: u64) -> Option<String> {
        self.order.iter().find_map(|h| match self.entries.get(h) {
            Some(Entry::App(a)) if a.pid == pid && a.start == start => Some(h.clone()),
            _ => None,
        })
    }

    fn find_window_for(&self, hwnd: isize, pid: u32, start: u64) -> Option<String> {
        self.order.iter().find_map(|h| match self.entries.get(h) {
            Some(Entry::Window(w)) if w.hwnd == hwnd && w.pid == pid && w.start == start => {
                Some(h.clone())
            }
            _ => None,
        })
    }

    fn app_by_handle(&self, token: &str) -> Result<AppRef> {
        match self.entries.get(token.trim()) {
            Some(Entry::App(app)) => {
                validate_app(app)?;
                Ok(app.clone())
            }
            Some(Entry::Window(_)) => bail!("HANDLE_KIND: '{token}' is a window handle, not an app handle"),
            None => bail!("HANDLE_UNKNOWN: '{token}' is not in this host's registry; re-mint with `cua app get`"),
        }
    }

    fn main_window_for(&self, app: &AppRef) -> Result<WinInfo> {
        let mut cands: Vec<WinInfo> = win::list_windows(true)
            .into_iter()
            .filter(|w| w.pid == app.pid && !w.desktop_area)
            .collect();
        cands.sort_by_key(|w| {
            (
                w.cloaked,
                w.minimized,
                !w.visible,
                !w.foreground,
                std::cmp::Reverse(w.rect[2].max(0) as i64 * w.rect[3].max(0) as i64),
                std::cmp::Reverse(w.title.chars().count()),
            )
        });
        cands.into_iter().next().ok_or_else(|| {
            anyhow!("HANDLE_STALE: app '{}' (pid {}) has no live top-level window", app.process, app.pid)
        })
    }

    fn all_windows_for(&self, app: &AppRef) -> Result<Vec<WinInfo>> {
        validate_app(app)?;
        let mut out: Vec<WinInfo> = win::list_windows(true)
            .into_iter()
            .filter(|w| w.pid == app.pid && !w.desktop_area)
            .collect();
        out.sort_by_key(|w| w.z_order);
        Ok(out)
    }

    fn next_handle(&mut self, prefix: &str) -> String {
        self.seq = self.seq.saturating_add(1);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0);
        format!("{prefix}-{nanos:x}{:x}", self.seq)
    }

    fn evict(&mut self) {
        while self.entries.len() > MAX_HANDLES {
            if let Some(old) = self.order.pop_front() {
                self.entries.remove(&old);
            } else {
                break;
            }
        }
    }
}

impl AppRef {
    fn from_window(info: &WinInfo) -> Result<Self> {
        let start = win::process_start_time(info.pid)
            .ok_or_else(|| anyhow!("cannot read process start time for pid {}; no app handle", info.pid))?;
        Ok(Self {
            pid: info.pid,
            start,
            process: info.process.clone(),
            exe_path: info.exe_path.clone(),
            created: crate::util::now_iso(),
        })
    }
}

fn validate_app(app: &AppRef) -> Result<()> {
    match win::process_start_time(app.pid) {
        Some(start) if start == app.start => Ok(()),
        _ => bail!(
            "HANDLE_STALE: app handle for '{}' (pid {}) points at a process that exited or was reused; re-mint with `cua app get`",
            app.process,
            app.pid
        ),
    }
}

fn validate_window(window: &WindowRef) -> Result<WinInfo> {
    let hwnd = HWND(window.hwnd as *mut _);
    if !unsafe { IsWindow(hwnd).as_bool() } {
        bail!("HANDLE_STALE: window {:#x} is gone; re-mint with `cua app window`", window.hwnd);
    }
    let info = win::snapshot_window(hwnd)
        .ok_or_else(|| anyhow!("HANDLE_STALE: window {:#x} is not readable", window.hwnd))?;
    if info.pid != window.pid || win::process_start_time(info.pid) != Some(window.start) {
        bail!(
            "HANDLE_STALE: window {:#x} now belongs to pid {} (handle was pid {}); re-mint with `cua app window`",
            window.hwnd,
            info.pid,
            window.pid
        );
    }
    Ok(info)
}

fn app_json(app: &AppRef, handle: &str) -> Value {
    json!({
        "app_handle": handle,
        "pid": app.pid,
        "process": app.process,
        "exe_path": app.exe_path,
        "start_time": app.start,
        "created": app.created,
    })
}

fn window_json(info: &WinInfo, handle: &str) -> Value {
    json!({
        "window_handle": handle,
        "hwnd": info.hwnd,
        "title": info.title,
        "class": info.class,
        "pid": info.pid,
        "process": info.process,
        "visible": info.visible,
        "minimized": info.minimized,
        "maximized": info.maximized,
        "foreground": info.foreground,
        "rect": info.rect,
        "z_order": info.z_order,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handles_are_opaque_and_unique() {
        let mut r = Registry::default();
        let a = r.next_handle("app");
        let b = r.next_handle("app");
        let w = r.next_handle("win");
        assert!(a.starts_with("app-"));
        assert!(b.starts_with("app-"));
        assert!(w.starts_with("win-"));
        assert_ne!(a, b);
    }

    #[test]
    fn release_and_clear_are_bookkeeping_only() {
        let mut r = Registry::default();
        r.entries.insert(
            "win-1".into(),
            Entry::Window(WindowRef {
                hwnd: 0,
                pid: 1,
                start: 1,
                created: "now".into(),
            }),
        );
        r.order.push_back("win-1".into());
        assert!(r.release("win-1"));
        assert!(!r.release("win-1"));
        assert_eq!(r.clear(), 0);
    }
}
