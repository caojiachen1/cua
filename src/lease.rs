// lease.rs — one desktop, one controller.
//
// Cross-process input lease: every action that can change the machine (input,
// window state, UIA mutation) holds a small JSON file under the data root while
// it runs. A second cua process gets `code:"BUSY"` with the holder instead of
// interleaving its clicks with someone else's. Observation, screenshots and
// reads never take the lease; the child session and the hidden-desktop sandbox
// have their own input desktops and are exempt.
//
// The file is a lock, not a scheduler: a crashed holder is detected by pid
// liveness, and `expires_ms` guarantees that a wedged process cannot block the
// desktop forever.
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::System::Threading::{
    GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
};

/// A short action (one CLI gesture) is allowed this long before the lease is
/// considered abandoned. The guard normally releases it in milliseconds.
pub const ACTION_TTL: Duration = Duration::from_secs(120);
/// A Python cell holds the desktop from its first mutation until the cell's
/// connection closes (the cell timeout ceiling plus slack).
pub const CELL_TTL: Duration = Duration::from_secs(700);

const STILL_ACTIVE: u32 = 259;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Holder {
    pub session: String,
    pub pid: u32,
    pub cmd: String,
    pub since: String,
    pub expires_ms: u64,
    #[serde(default)]
    pub nonce: String,
    /// "desktop" or "hwnd:<id>"; older lease files default to the desktop.
    #[serde(default)]
    pub scope: String,
}

impl Holder {
    /// Public shape for receipts and host errors (no nonce).
    pub fn describe(&self) -> serde_json::Value {
        serde_json::json!({
            "pid": self.pid,
            "session": self.session,
            "cmd": self.cmd,
            "since": self.since,
            "scope": self.scope,
        })
    }
}

#[derive(Debug)]
pub enum LeaseError {
    /// Another live process holds the desktop.
    Busy(Holder),
    /// The lease file itself could not be read or written.
    Io(std::io::Error),
}

impl fmt::Display for LeaseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LeaseError::Busy(h) => write!(
                f,
                "desktop input is busy: '{}' (pid {}, session {}, since {})",
                h.cmd, h.pid, h.session, h.since
            ),
            LeaseError::Io(e) => write!(f, "input lease file: {e}"),
        }
    }
}

/// A held lease. Dropping it releases the file only when this guard still owns
/// the nonce inside it (a TTL steal must not delete the new owner's lease).
pub struct Lease {
    path: PathBuf,
    nonce: String,
    owned: bool,
}

impl Lease {
    /// Extend the expiry. Called on every control op of a long Python cell.
    pub fn touch(&mut self, ttl: Duration) {
        if !self.owned {
            return;
        }
        let Some(mut holder) = read_holder(&self.path) else {
            return;
        };
        if holder.nonce != self.nonce {
            self.owned = false;
            return;
        }
        holder.expires_ms = now_ms().saturating_add(ttl.as_millis() as u64);
        let _ = write_holder(&self.path, &holder);
    }

    fn release(&mut self) {
        if !self.owned {
            return;
        }
        self.owned = false;
        if let Some(holder) = read_holder(&self.path) {
            if holder.nonce == self.nonce {
                let _ = std::fs::remove_file(&self.path);
            }
        }
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        self.release();
    }
}

/// The lease only governs the main interactive desktop.
pub fn applies() -> bool {
    if crate::util::env_truthy("CUA_NO_INPUT_LEASE") {
        return false;
    }
    std::env::var("CUA_CHILD_SESSION").as_deref() != Ok("1")
}

pub fn path() -> PathBuf {
    // Test/debug override: keeps a probe from touching the real desktop lock.
    if let Ok(raw) = std::env::var("CUA_LEASE_FILE") {
        if !raw.trim().is_empty() {
            return PathBuf::from(raw);
        }
    }
    crate::util::data_dir().join("control").join("input-lease.json")
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn nonce() -> String {
    format!("{:x}-{:x}", std::process::id(), now_ms())
}

fn read_holder(path: &PathBuf) -> Option<Holder> {
    let raw = std::fs::read(path).ok()?;
    serde_json::from_slice(&raw).ok()
}

fn write_holder(path: &PathBuf, holder: &Holder) -> std::io::Result<()> {
    let bytes = serde_json::to_vec(holder).unwrap_or_default();
    if let Ok(mut f) = std::fs::OpenOptions::new().write(true).truncate(true).open(path) {
        f.write_all(&bytes)?;
        f.flush()?;
    }
    Ok(())
}

fn pid_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    unsafe {
        let Ok(handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            // Access denied usually means a live process we cannot query.
            return true;
        };
        let mut code = 0u32;
        let alive = GetExitCodeProcess(handle, &mut code).is_ok() && code == STILL_ACTIVE;
        let _ = CloseHandle(handle);
        alive
    }
}

fn stale(holder: &Holder) -> bool {
    now_ms() >= holder.expires_ms || !pid_alive(holder.pid)
}

/// Try to become the desktop controller.
pub fn acquire(cmd: &str, ttl: Duration) -> Result<Lease, LeaseError> {
    let holder = new_holder(cmd, ttl, "desktop");
    // A window-scoped holder still owns input for that window, so a desktop
    // action (screen click, foreground key, launch) must wait for it.
    if let Some(h) = live_scoped(None) {
        return Err(LeaseError::Busy(h));
    }
    acquire_at(&path(), holder, None)
}

/// Window-scoped lease: two sessions may drive two different windows, but not
/// the same window and never while a desktop-wide action holds the desktop.
pub fn acquire_for(cmd: &str, ttl: Duration, hwnd: isize) -> Result<Lease, LeaseError> {
    if let Some(h) = live_holder(&path()) {
        return Err(LeaseError::Busy(h));
    }
    let holder = new_holder(cmd, ttl, &format!("hwnd:{hwnd}"));
    acquire_at(&scoped_path(hwnd), holder, Some(hwnd))
}

fn new_holder(cmd: &str, ttl: Duration, scope: &str) -> Holder {
    Holder {
        session: crate::util::session(),
        pid: std::process::id(),
        cmd: cmd.to_string(),
        since: crate::util::now_iso(),
        expires_ms: now_ms().saturating_add(ttl.as_millis() as u64),
        nonce: nonce(),
        scope: scope.to_string(),
    }
}

fn leases_dir() -> PathBuf {
    path().parent().unwrap_or_else(|| Path::new(".")).join("leases")
}

fn scoped_path(hwnd: isize) -> PathBuf {
    leases_dir().join(format!("window-{hwnd}.json"))
}

fn live_holder(path: &PathBuf) -> Option<Holder> {
    read_holder(path).filter(|h| !stale(h))
}

/// Any live window lease other than `except`.
fn live_scoped(except: Option<isize>) -> Option<Holder> {
    let dir = leases_dir();
    let entries = std::fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if except
            .map(|h| path == scoped_path(h))
            .unwrap_or(false)
        {
            continue;
        }
        if let Some(h) = live_holder(&path) {
            return Some(h);
        }
    }
    None
}

/// Age of the lease file. A holder that just won `create_new` has not written
/// its JSON yet; only a file that stays unreadable is a dead holder's.
fn lease_age(path: &Path) -> Duration {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| SystemTime::now().duration_since(t).ok())
        .unwrap_or(Duration::from_secs(0))
}

fn acquire_at(path: &PathBuf, holder: Holder, _hwnd: Option<isize>) -> Result<Lease, LeaseError> {
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    // create_new is the atomic test-and-set. If the file exists, either take
    // over a stale/dead holder or report it as busy. A remove/create race just
    // retries; after three rounds the current holder wins.
    for _ in 0..3 {
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(mut f) => {
                let bytes = serde_json::to_vec(&holder).unwrap_or_default();
                let write = f.write_all(&bytes).and_then(|_| f.flush());
                if let Err(e) = write {
                    let _ = std::fs::remove_file(&path);
                    return Err(LeaseError::Io(e));
                }
                return Ok(Lease { path: path.clone(), nonce: holder.nonce, owned: true });
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                match read_holder(&path) {
                    Some(current) if !stale(&current) => {
                        return Err(LeaseError::Busy(current));
                    }
                    None => {
                        // A holder creates the file before writing it, so an
                        // unreadable lease is either that sub-millisecond window
                        // or a crashed writer. Aging the former out would let
                        // both processes believe they own the desktop; only a
                        // file that stays unreadable is stale.
                        if lease_age(&path) < Duration::from_secs(2) {
                            std::thread::sleep(Duration::from_millis(5));
                            continue;
                        }
                        // Unreadable/half-written lease: age it out.
                        let _ = std::fs::remove_file(&path);
                    }
                    Some(_) => {
                        let _ = std::fs::remove_file(&path);
                    }
                }
            }
            Err(e) => return Err(LeaseError::Io(e)),
        }
    }
    match read_holder(&path) {
        Some(current) => Err(LeaseError::Busy(current)),
        None => Err(LeaseError::Io(std::io::Error::new(
            std::io::ErrorKind::Other,
            "lease file changed while acquiring",
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Mutex, MutexGuard};

    // CUA_LEASE_FILE is process-global; tests that redirect it must not run
    // concurrently with each other.
    static ENV_LOCK: Mutex<()> = Mutex::new(());

    fn env_lock() -> MutexGuard<'static, ()> {
        ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner())
    }

    struct TempLease(PathBuf);
    impl TempLease {
        fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "cua-lease-{}-{tag}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            std::env::set_var("CUA_LEASE_FILE", dir.join("input-lease.json"));
            TempLease(dir)
        }
    }
    impl Drop for TempLease {
        fn drop(&mut self) {
            std::env::remove_var("CUA_LEASE_FILE");
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn live_holder_reports_busy_and_drop_releases() {
        let _env = env_lock();
        let _tmp = TempLease::new("busy");
        let first = acquire("click", Duration::from_secs(30)).unwrap();
        match acquire("type", Duration::from_secs(30)) {
            Err(LeaseError::Busy(h)) => {
                assert_eq!(h.cmd, "click");
                assert_eq!(h.pid, std::process::id());
            }
            _ => panic!("a live holder must be reported as busy"),
        }
        drop(first);
        assert!(acquire("type", Duration::from_secs(30)).is_ok());
    }

    #[test]
    fn expired_lease_is_taken_over() {
        let _env = env_lock();
        let _tmp = TempLease::new("stale");
        let _first = acquire("click", Duration::from_millis(1)).unwrap();
        std::thread::sleep(Duration::from_millis(10));
        assert!(
            acquire("type", Duration::from_secs(5)).is_ok(),
            "an expired lease must not deadlock the desktop"
        );
    }

    #[test]
    fn window_leases_allow_distinct_windows() {
        let _env = env_lock();
        let _tmp = TempLease::new("scoped");
        let a = acquire_for("click", Duration::from_secs(30), 101).unwrap();
        let b = acquire_for("type", Duration::from_secs(30), 202).unwrap();
        match acquire_for("click", Duration::from_secs(30), 101) {
            Err(LeaseError::Busy(h)) => assert_eq!(h.scope, "hwnd:101"),
            _ => panic!("the same window must not be driven twice"),
        }
        assert!(
            matches!(acquire("key", Duration::from_secs(30)), Err(LeaseError::Busy(_))),
            "a desktop action must wait for window leases"
        );
        drop(a);
        drop(b);
        assert!(acquire("key", Duration::from_secs(30)).is_ok());
    }

    #[test]
    fn release_never_deletes_someone_elses_lease() {
        let _env = env_lock();
        let _tmp = TempLease::new("nonce");
        let old = acquire("click", Duration::from_millis(1)).unwrap();
        std::thread::sleep(Duration::from_millis(10));
        let new = acquire("type", Duration::from_secs(30)).unwrap();
        drop(old); // stale guard must not remove the new holder's file
        assert!(path().is_file());
        drop(new);
        assert!(!path().is_file());
    }
}
