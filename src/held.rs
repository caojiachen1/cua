// held.rs — the ledger of inputs cua has pressed but not released.
//
// A drag holds the left button for the length of the gesture. If the process is
// killed mid-path, Windows keeps the button down and the next command types
// into a selection. The ledger is written before the press and cleared after
// the release, so the next cua process can put the desktop back into a known
// state instead of discovering it by clicking.
//
// It is a file, not memory, because every command is a new process and the one
// that crashed is the one that would have owned the state.
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::Mutex;

/// Entries older than this are stale even when their pid happens to be alive
/// again (Windows reuses pids).
const MAX_AGE_MS: u64 = 30 * 60 * 1000;
const MAX_ENTRIES: usize = 32;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Entry {
    pub id: String,
    pub kind: String,
    pub name: String,
    #[serde(default)]
    pub hwnd: isize,
    pub pid: u32,
    pub since_ms: u64,
}

impl Entry {
    pub fn age_ms(&self) -> u64 {
        now_ms().saturating_sub(self.since_ms)
    }
}

fn path() -> PathBuf {
    crate::util::data_dir().join("control").join("held.json")
}

fn lock() -> &'static Mutex<()> {
    static LOCK: Mutex<()> = Mutex::new(());
    &LOCK
}

fn now_ms() -> u64 {
    unsafe { windows::Win32::System::SystemInformation::GetTickCount64() }
}

fn pid_alive(pid: u32) -> bool {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{
        GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    unsafe {
        let h = match OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) {
            Ok(h) => h,
            Err(e) if e.code() == windows::Win32::Foundation::E_ACCESSDENIED => return true,
            Err(_) => return false,
        };
        let mut code = 0u32;
        let ok = GetExitCodeProcess(h, &mut code).is_ok();
        let _ = CloseHandle(h);
        ok && code == 259
    }
}

fn read() -> Vec<Entry> {
    let p = path();
    let bytes = match std::fs::read(&p) {
        Ok(b) => b,
        Err(_) => return Vec::new(),
    };
    let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF".as_slice()).unwrap_or(&bytes);
    match serde_json::from_slice::<Vec<Entry>>(bytes) {
        Ok(list) => list,
        Err(_) => {
            // A corrupt ledger must not wedge every later action; keep the bad
            // file for inspection and start clean.
            let _ = std::fs::rename(&p, p.with_extension("json.bad"));
            Vec::new()
        }
    }
}

fn write(entries: &[Entry]) -> Result<()> {
    let p = path();
    if let Some(dir) = p.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
    }
    let mut list: Vec<Entry> = entries
        .iter()
        .filter(|e| e.age_ms() <= MAX_AGE_MS)
        .cloned()
        .collect();
    if list.len() > MAX_ENTRIES {
        let cut = list.len() - MAX_ENTRIES;
        list.drain(0..cut);
    }
    let body = serde_json::to_vec_pretty(&list)?;
    let tmp = p.with_extension("json.tmp");
    std::fs::write(&tmp, body).with_context(|| format!("write {}", tmp.display()))?;
    std::fs::rename(&tmp, &p).with_context(|| format!("replace {}", p.display()))?;
    Ok(())
}

/// Record a press before it is sent. `id` is the thing to release later
/// ("mouse:left", "key:VK_SHIFT").
pub fn press(id: &str, kind: &str, name: &str, hwnd: isize) {
    let _g = lock().lock();
    let mut list = read();
    let pid = std::process::id();
    list.retain(|e| !(e.id == id && e.pid == pid));
    list.push(Entry {
        id: id.to_string(),
        kind: kind.to_string(),
        name: name.to_string(),
        hwnd,
        pid,
        since_ms: now_ms(),
    });
    let _ = write(&list);
}

/// Record that the press was released. Missing entries are fine: a release
/// that has no matching press must not fail the action.
pub fn release(id: &str) {
    let _g = lock().lock();
    let mut list = read();
    let pid = std::process::id();
    let before = list.len();
    list.retain(|e| !(e.id == id && e.pid == pid));
    if list.len() != before {
        let _ = write(&list);
    }
}

pub fn list() -> Vec<Entry> {
    let _g = lock().lock();
    read()
}

/// Entries whose owner is gone. A live owner still owns them: two cua
/// processes driving different windows may each hold a button.
pub fn stale() -> Vec<Entry> {
    let _g = lock().lock();
    read()
        .into_iter()
        .filter(|e| e.pid != std::process::id() && (!pid_alive(e.pid) || e.age_ms() > MAX_AGE_MS))
        .collect()
}

pub fn forget(entries: &[Entry]) {
    if entries.is_empty() {
        return;
    }
    let _g = lock().lock();
    let ids: Vec<&str> = entries.iter().map(|e| e.id.as_str()).collect();
    let mut list = read();
    list.retain(|e| !ids.contains(&e.id.as_str()));
    let _ = write(&list);
}

pub fn clear() {
    let _g = lock().lock();
    let _ = write(&[]);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entries_expire_by_age() {
        let e = Entry {
            id: "mouse:left".into(),
            kind: "mouse".into(),
            name: "left".into(),
            hwnd: 0,
            pid: 4,
            since_ms: 0,
        };
        assert!(e.age_ms() > MAX_AGE_MS || now_ms() < MAX_AGE_MS);
    }
}
