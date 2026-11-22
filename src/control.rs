//! Main-session control overlay settings + command-side interrupt marker.
//!
//! The drawing host lives in `pointer.rs` (the resident `cua preview serve`
//! process); this module only owns the three opt-in switches and the tiny
//! cross-process "user clicked, stop" marker. Keeping the policy here makes
//! the settings app and the CLI use exactly the same config keys.

use serde_json::{json, Value};
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// How long a user-click interrupt is honoured. A marker older than this is
/// stale residue from a previous run and must not stop a fresh task.
const INTERRUPT_TTL: Duration = Duration::from_secs(30);

#[derive(Clone, Copy, Default)]
pub struct Flags {
    pub border: bool,
    pub center_tip: bool,
    pub click_interrupt: bool,
}

impl Flags {
    pub fn any(self) -> bool {
        self.border || self.center_tip || self.click_interrupt
    }
}

pub fn flags() -> Flags {
    let v = crate::util::load_config_json();
    Flags {
        border: v
            .get("control_border")
            .and_then(|x| x.as_bool())
            .unwrap_or(false),
        center_tip: v
            .get("control_center_tip")
            .and_then(|x| x.as_bool())
            .unwrap_or(false),
        click_interrupt: v
            .get("control_click_interrupt")
            .and_then(|x| x.as_bool())
            .unwrap_or(false),
    }
}

fn marker_path() -> PathBuf {
    crate::util::data_dir().join("control").join("interrupt.json")
}

fn marker_age_ms() -> Option<u64> {
    let raw = std::fs::read_to_string(marker_path()).ok()?;
    let v: Value = serde_json::from_str(&raw).ok()?;
    let ts = v.get("ts").and_then(|x| x.as_u64())?;
    let now = SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_millis() as u64;
    Some(now.saturating_sub(ts))
}

/// Read the marker without consuming it. Long-running commands poll this so a
/// click can break a `wait` loop; the next dispatch will consume the marker.
pub fn interrupted() -> bool {
    matches!(marker_age_ms(), Some(age) if age <= INTERRUPT_TTL.as_millis() as u64)
}

/// Check the marker at the top of a command. A fresh click is a **latch**:
/// it is deliberately not removed here, so every following command in the
/// same control burst is refused until the TTL expires or the user clears the
/// marker. Only stale/malformed markers are removed.
pub fn take_interrupt() -> bool {
    let fresh = interrupted();
    if !fresh {
        let _ = std::fs::remove_file(marker_path());
    }
    fresh
}

/// True while the marker file exists, even if it has passed its TTL. The
/// overlay uses this to distinguish "user clicked continue" (file removed)
/// from "the click simply aged out" (file still there, must stop).
pub(crate) fn interrupt_marker_present() -> bool {
    marker_path().is_file()
}

/// A true "hard stop" click (the pill's stop button) may end a paused wait
/// immediately. A generic click anywhere only pauses it, so the pill can
/// offer "continue".
pub(crate) fn stopped() -> bool {
    if !interrupted() {
        return false;
    }
    let Ok(raw) = std::fs::read_to_string(marker_path()) else {
        return false;
    };
    let Ok(v) = serde_json::from_str::<Value>(&raw) else {
        return false;
    };
    v.get("stop").and_then(|x| x.as_bool()).unwrap_or(false)
}

/// Clear the latch when the user presses the pill's "continue" button. The
/// next CLI command (or a `wait` loop polling `interrupted`) then proceeds.
pub(crate) fn clear_interrupt() {
    let _ = std::fs::remove_file(marker_path());
    let _ = std::fs::remove_file(
        crate::util::data_dir()
            .join("control")
            .join("interrupt.tmp"),
    );
}

/// Tell the resident overlay that a main-session control action is starting.
/// This is intentionally synchronous: the border should be on screen before
/// the action lands, not 200 ms later. Every failure is swallowed.
pub fn begin(verb: &str, detail: &str) {
    let f = flags();
    if !f.any() {
        return;
    }
    let detail = if detail.is_empty() {
        verb.to_string()
    } else {
        format!("{verb} · {detail}")
    };
    let packet = json!({
        "phase": "control",
        "active": true,
        "border": f.border,
        "tip": f.center_tip,
        "interrupt": f.click_interrupt,
        "detail": detail,
    });
    crate::pointer::send_value(&packet);
}

/// Release the overlay after the action. The host keeps a short tail so a
/// sequence of fast actions does not strobe the border on and off.
pub fn end() {
    if !flags().any() {
        return;
    }
    let packet = json!({
        "phase": "control",
        "active": false,
    });
    crate::pointer::send_if_alive(&packet);
}

pub(crate) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Called only by the overlay host when its low-level mouse hook sees a real
/// (non-injected) left click. Writes an atomic-enough marker file; the CLI is
/// a different process and cannot share memory with the hook.
pub(crate) fn write_interrupt(task: &str, detail: &str, hard_stop: bool) {
    let dir = crate::util::data_dir().join("control");
    let _ = std::fs::create_dir_all(&dir);
    let payload = json!({
        "ts": now_ms(),
        "task": task,
        "detail": detail,
        "stop": hard_stop,
    });
    // temp + rename: the CLI may poll exactly while the hook writes; a
    // half-written JSON file must never be mistaken for a clean marker.
    let tmp = dir.join("interrupt.tmp");
    if std::fs::write(&tmp, payload.to_string()).is_ok() {
        let _ = std::fs::remove_file(marker_path());
        let _ = std::fs::rename(&tmp, marker_path());
    }
}
