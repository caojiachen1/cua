// watch.rs — "did someone else touch this window since your last action".
//
// An observation is invalidated by other input, not by the clock. Windows will
// not say which window received a keystroke, but it will say that the desktop
// received one, and the observation is the only thing cua kept. Recording the
// tick of the last action per window lets the next receipt state the fact it
// can actually support: the desktop has seen input since cua last touched this
// window, so the tree it is about to act on may have moved.
//
// The claim is deliberately worded as desktop-wide. Pretending to know the
// keystroke went to this window would be a lie the model would act on.
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

const MAX_ENTRIES: usize = 16;
const TTL_MS: u64 = 30_000;

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Watch {
    hwnd: isize,
    pid: u32,
    #[serde(default)]
    title: String,
    at_ms: u64,
}

fn path() -> PathBuf {
    crate::util::data_dir().join("control").join("watch.json")
}

fn now_ms() -> u64 {
    unsafe { windows::Win32::System::SystemInformation::GetTickCount64() }
}

fn read() -> Vec<Watch> {
    std::fs::read(path())
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

fn write(list: &[Watch]) {
    let p = path();
    if let Some(dir) = p.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let mut list: Vec<Watch> = list
        .iter()
        .filter(|w| now_ms().saturating_sub(w.at_ms) <= TTL_MS)
        .cloned()
        .collect();
    if list.len() > MAX_ENTRIES {
        let cut = list.len() - MAX_ENTRIES;
        list.drain(0..cut);
    }
    let tmp = p.with_extension("json.tmp");
    if std::fs::write(&tmp, serde_json::to_vec_pretty(&list).unwrap_or_default()).is_ok() {
        let _ = std::fs::rename(&tmp, &p);
    }
}

/// Compare the previous action on this window with the desktop's input clock,
/// then record this action. Returns evidence only when input arrived after the
/// previous action; a window nobody touched produces no field at all.
pub fn probe(hwnd: isize, pid: u32, title: &str) -> Option<serde_json::Value> {
    if hwnd == 0 {
        return None;
    }
    let now = now_ms();
    let mut list = read();
    let previous = list.iter().find(|w| w.hwnd == hwnd).cloned();
    let mut evidence = None;
    if let Some(prev) = previous {
        let age = now.saturating_sub(prev.at_ms);
        if (200..=TTL_MS).contains(&age) {
            if let Some(stats) = crate::activity::stats() {
                // Only the Raw Input observer can tell the user's input from
                // cua's own; the fallback would report cua's last click.
                if stats.source == "raw-input" && stats.all_idle_ms + 50 < age {
                    evidence = Some(serde_json::json!({
                        "desktop_input_since_last_action": true,
                        "elapsed_ms": age,
                        "idle_ms": stats.all_idle_ms,
                        "source": stats.source,
                    }));
                }
            }
        }
    }
    list.retain(|w| w.hwnd != hwnd);
    list.push(Watch {
        hwnd,
        pid,
        title: title.to_string(),
        at_ms: now,
    });
    write(&list);
    evidence
}

pub fn clear() {
    let _ = std::fs::remove_file(path());
}

#[cfg(test)]
mod tests {
    #[test]
    fn ttl_is_short_enough_to_mean_something() {
        // 30 s is the window in which a "someone typed" claim is still useful;
        // anything older is a fresh observation anyway.
        assert!(super::TTL_MS <= 60_000);
    }
}
