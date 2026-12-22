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
use std::time::Instant;

pub struct Probe {
    hwnd: HWND,
    before: Frame,
    observation_us: u128,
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
    let start = Instant::now();
    let shot = capture::shot_window(hwnd, true)
        .map_err(|e| format!("effect probe: baseline capture failed: {e:#}"))?;
    if !shot.rendered || shot.width == 0 || shot.height == 0 {
        return Err("effect probe: baseline capture produced no pixels (minimized/DRM window)".into());
    }
    Ok(Probe {
        hwnd,
        observation_us: start.elapsed().as_micros(),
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
    pub fn finish(self, dispatch_us: u128) -> Value {
        let settle_ms = crate::util::effect_settle_ms();
        let wait = Instant::now();
        std::thread::sleep(std::time::Duration::from_millis(settle_ms));
        let settle_us = wait.elapsed().as_micros();
        let feedback = Instant::now();
        let after = capture::shot_window(self.hwnd, true);
        let feedback_us = feedback.elapsed().as_micros();
        let mut evidence = match after {
            Ok(shot) => self.compare(&shot),
            Err(e) => unverifiable(&format!("post capture failed: {e:#}")),
        };
        evidence["settle_ms"] = json!(settle_ms);
        // The chosen sleep is not an observed application response time.
        evidence["timing_us"] = json!({
            "observation": self.observation_us,
            "dispatch": dispatch_us,
            "settle_wait": settle_us,
            "feedback": feedback_us,
        });
        evidence
    }

    fn compare(&self, after: &capture::Shot) -> Value {
        if !after.rendered {
            return unverifiable("no_pixels");
        }
        if after.width != self.before.width || after.height != self.before.height {
            return unverifiable("capture_size_changed");
        }
        if after.source != self.before.source {
            return unverifiable("capture_source_changed");
        }
        let pixels = u64::from(after.width) * u64::from(after.height);
        if pixels == 0 || pixels.checked_mul(4) != Some(after.rgba.len() as u64)
            || self.before.rgba.len() != after.rgba.len() {
            return unverifiable("invalid_pixel_buffer");
        }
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
            "basis": "pixel_change",
        })
    }
}

fn unverifiable(reason: &str) -> Value {
    json!({ "effect": "unverifiable", "verdict": "unverifiable", "reason": reason })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pixel_evidence_requires_comparable_frames() {
        let before = Frame { width: 10, height: 10, rgba: vec![0; 400], source: "fake" };
        let probe = Probe { hwnd: HWND::default(), before, observation_us: 0 };
        let mut after = capture::Shot {
            width: 10, height: 10, rgba: vec![0; 400], rendered: true, status: "captured", source: "fake",
        };
        after.rgba[..63 * 4].fill(255);
        assert_eq!(probe.compare(&after)["verdict"], "suspected_noop");
        after.rgba[63 * 4] = 1;
        let v = probe.compare(&after);
        assert_eq!(v["verdict"], "verified");
        assert_eq!(v["region"], json!([0, 0, 10, 7]));
        after.source = "other";
        assert_eq!(probe.compare(&after)["reason"], "capture_source_changed");
        after.source = "fake";
        after.rgba.clear();
        assert_eq!(probe.compare(&after)["reason"], "invalid_pixel_buffer");
        after.rendered = false;
        assert_eq!(probe.compare(&after)["reason"], "no_pixels");
    }
}
