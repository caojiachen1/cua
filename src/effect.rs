// effect.rs — did the input actually change anything?
//
// A receipt can say `status: ok` and still be a no-op: a key delivered into a
// window whose app ignores it is indistinguishable from a key the app accepted,
// unless something is read back. UIA readback is unavailable exactly where this
// matters (Chromium/Electron content exposes no editable node), so the only
// cheap evidence left is the pixels the action was aimed at.
//
// The probe captures the client area before and after the action and reports
// how many pixels moved. It is deliberately dumb: no element matching, no OCR.
// `verified` means "something changed", `suspected_noop` means "nothing did".
// A false `verified` is possible on a window that animates by itself; that is
// why the changed-pixel count travels with the verdict instead of being hidden
// behind a boolean.
use anyhow::Result;
use serde_json::{json, Value};
use windows::Win32::Foundation::HWND;

use crate::capture;

pub struct Probe {
    hwnd: HWND,
    before: Frame,
}

struct Frame {
    width: u32,
    height: u32,
    rgba: Vec<u8>,
    source: &'static str,
}

/// Take the baseline. Returns the error string on failure so the action can put
/// it into the receipt instead of silently downgrading to `unverifiable`.
pub fn begin(hwnd: HWND) -> Result<Probe, String> {
    let shot = capture::shot_window(hwnd, true)
        .map_err(|e| format!("effect probe: baseline capture failed: {e:#}"))?;
    if !shot.rendered || shot.width == 0 || shot.height == 0 {
        return Err("effect probe: baseline capture produced no pixels (minimized/DRM window)".into());
    }
    Ok(Probe {
        hwnd,
        before: Frame {
            width: shot.width,
            height: shot.height,
            rgba: shot.rgba,
            source: shot.source,
        },
    })
}

/// A pixel that moved at all counts. Antialiasing differences are real
/// differences; there is no tolerance knob because a tolerant compare would let
/// a genuinely small change disappear.
fn changed(a: &[u8], b: &[u8]) -> bool {
    a != b
}

/// Minimum number of changed pixels that means "the screen reacted". A blinking
/// caret is roughly 36 px, so the floor sits above it; the proportional term
/// keeps a very large window from being judged on a handful of stray pixels.
fn threshold(area: u64) -> u64 {
    (area / 50_000).max(64)
}

impl Probe {
    /// Read the window back and classify the change. Never fails: a capture that
    /// breaks after the action is reported as `unverifiable` with the reason.
    pub fn finish(self) -> Value {
        std::thread::sleep(std::time::Duration::from_millis(
            crate::util::effect_settle_ms(),
        ));
        let after = match capture::shot_window(self.hwnd, true) {
            Ok(s) if s.rendered && s.width == self.before.width && s.height == self.before.height => {
                s
            }
            Ok(_) => {
                return json!({
                    "effect": "unverifiable",
                    "reason": "capture_size_changed",
                    "verdict": "unverifiable",
                })
            }
            Err(e) => {
                return json!({
                    "effect": "unverifiable",
                    "reason": format!("post capture failed: {e:#}"),
                    "verdict": "unverifiable",
                })
            }
        };
        let w = self.before.width as usize;
        let h = self.before.height as usize;
        let area = (w as u64) * (h as u64);
        let mut changed_px: u64 = 0;
        let (mut min_x, mut min_y, mut max_x, mut max_y) = (u32::MAX, u32::MAX, 0u32, 0u32);
        for y in 0..h {
            let row = y * w * 4;
            for x in 0..w {
                let i = row + x * 4;
                if changed(&self.before.rgba[i..i + 4], &after.rgba[i..i + 4]) {
                    changed_px += 1;
                    let (px, py) = (x as u32, y as u32);
                    min_x = min_x.min(px);
                    min_y = min_y.min(py);
                    max_x = max_x.max(px);
                    max_y = max_y.max(py);
                }
            }
        }
        let verdict = if changed_px >= threshold(area) {
            "verified"
        } else {
            "suspected_noop"
        };
        let region = if changed_px == 0 {
            Value::Null
        } else {
            json!([min_x, min_y, max_x - min_x + 1, max_y - min_y + 1])
        };
        json!({
            "effect": verdict,
            "verdict": verdict,
            "changed_px": changed_px,
            "changed_ratio": (changed_px as f64) / (area.max(1) as f64),
            "region": region,
            "source": self.before.source,
            "settle_ms": crate::util::effect_settle_ms(),
        })
    }
}
