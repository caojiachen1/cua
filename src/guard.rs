// guard.rs — act-time target guard.
//
// An index is a promise about the element the caller saw. Between observation
// and delivery the tree can change: a row is inserted, a dialog replaces a
// panel, a list scrolls. The guard re-reads the target once, immediately before
// input, and compares identity/geometry with the cached node.
//
// Four modes, matching the shadow-first rollout:
//   off    — no check
//   shadow — check and count `would_refuse`, but deliver
//   guard  — refuse with `target_changed`
//   on     — guard + a two-frame pixel check of the target crop
//
// The pixel check is intentionally limited to `on`: it costs two captures, and
// structural drift already catches the common renumbering/re-layout cases.
use serde_json::{json, Value};
use std::path::PathBuf;

use crate::action::ActionRefusal;
use crate::uia;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    Off,
    Shadow,
    Guard,
    On,
}

impl Mode {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "off" | "0" | "false" => Some(Mode::Off),
            "shadow" => Some(Mode::Shadow),
            "guard" => Some(Mode::Guard),
            "on" | "1" | "true" => Some(Mode::On),
            _ => None,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Mode::Off => "off",
            Mode::Shadow => "shadow",
            Mode::Guard => "guard",
            Mode::On => "on",
        }
    }
}

static MODE: std::sync::Mutex<Option<Mode>> = std::sync::Mutex::new(None);

pub fn set_mode(mode: Mode) {
    if let Ok(mut g) = MODE.lock() {
        *g = Some(mode);
    }
}

pub fn clear_mode() {
    if let Ok(mut g) = MODE.lock() {
        *g = None;
    }
}

pub fn current() -> Mode {
    if let Some(m) = MODE.lock().ok().and_then(|g| *g) {
        return m;
    }
    std::env::var("CUA_GUARD")
        .ok()
        .and_then(|v| Mode::parse(&v))
        .unwrap_or(Mode::Off)
}

fn metrics_path() -> PathBuf {
    crate::util::ensure_data_dir().join("guard").join("metrics.json")
}

fn record(checked: bool, refused: bool, detail: &Value) {
    let path = metrics_path();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let mut v = std::fs::read(&path)
        .ok()
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        .unwrap_or_else(|| json!({"schema": "cua-guard-metrics-v1", "checked": 0, "would_refuse": 0, "refused": 0}));
    if checked {
        v["checked"] = json!(v["checked"].as_u64().unwrap_or(0) + 1);
    }
    if refused {
        v["would_refuse"] = json!(v["would_refuse"].as_u64().unwrap_or(0) + 1);
        v["last_refusal"] = detail.clone();
        v["last_refusal_at"] = json!(crate::util::now_iso());
    }
    let _ = std::fs::write(&path, serde_json::to_vec_pretty(&v).unwrap_or_default());
}

/// Compare the cached node (the one the index was resolved from) with a fresh
/// walk. Returns an evidence object for shadow, or a refusal in guard/on mode.
pub fn check(hwnd: isize, idx: usize, cached: &Value) -> Result<Option<Value>, ActionRefusal> {
    let mode = current();
    if mode == Mode::Off {
        return Ok(None);
    }
    let name = cached["name"].as_str().unwrap_or("");
    let ctype = cached["type"].as_str().unwrap_or("");
    let aid = cached["aid"].as_str().unwrap_or("");
    let rid: Vec<i32> = cached["rid"]
        .as_array()
        .map(|a| a.iter().filter_map(|v| v.as_i64().map(|x| x as i32)).collect())
        .unwrap_or_default();
    let rect: Vec<i32> = cached["rect"]
        .as_array()
        .map(|a| a.iter().filter_map(|v| v.as_i64().map(|x| x as i32)).collect())
        .unwrap_or_default();
    let tree = match uia::walk_window_opts(
        windows::Win32::Foundation::HWND(hwnd as *mut _),
        uia::WalkOptions {
            max_depth: 16,
            max_nodes: 2500,
            redact: false,
            with_patterns: false,
            view: uia::WalkView::Control,
        },
    ) {
        Ok(t) => t,
        Err(e) => {
            let detail = json!({"mode": mode.as_str(), "index": idx, "status": "unreadable", "error": format!("{e:#}")});
            record(true, false, &detail);
            return Ok(Some(detail));
        }
    };
    let fresh = tree.nodes.iter().find(|n| {
        if !rid.is_empty() {
            return n.rid == rid;
        }
        if !aid.is_empty() {
            return n.aid.eq_ignore_ascii_case(aid);
        }
        n.name.eq_ignore_ascii_case(name) && n.ctype.eq_ignore_ascii_case(ctype)
    });
    let mut reasons = Vec::new();
    let mut fresh_json = Value::Null;
    match fresh {
        None => reasons.push("element_gone"),
        Some(n) => {
            fresh_json = json!({"type": n.ctype, "name": n.name, "rect": n.rect, "index": n.i});
            if !name.is_empty() && !n.name.eq_ignore_ascii_case(name) {
                reasons.push("name_changed");
            }
            if !ctype.is_empty() && !n.ctype.eq_ignore_ascii_case(ctype) {
                reasons.push("type_changed");
            }
            if rect.len() == 4 {
                // UIA rectangles are doubles saturated into i32; a hostile
                // provider can hand us i32::MIN/MAX corners. i64 keeps the
                // subtraction from wrapping (release) or panicking (debug) into
                // a false "rect unchanged".
                let (dx, dy, dw, dh) = (
                    (n.rect[0] as i64 - rect[0] as i64).abs(),
                    (n.rect[1] as i64 - rect[1] as i64).abs(),
                    (n.rect[2] as i64 - rect[2] as i64).abs(),
                    (n.rect[3] as i64 - rect[3] as i64).abs(),
                );
                if dx > 8 || dy > 8 || dw > 8 || dh > 8 {
                    reasons.push("rect_changed");
                }
            }
            if n.offscreen {
                reasons.push("offscreen");
            }
        }
    }
    let mut pixel = Value::Null;
    if mode == Mode::On {
        if let Some(p) = pixel_check(hwnd, &rect) {
            if p["changed"].as_bool() == Some(true) {
                reasons.push("pixels_changed");
            }
            pixel = p;
        }
    }
    let detail = json!({
        "mode": mode.as_str(),
        "index": idx,
        "status": if reasons.is_empty() { "ok" } else { "changed" },
        "reasons": reasons,
        "expected": {"type": ctype, "name": name, "rect": rect},
        "current": fresh_json,
        "pixel": pixel,
        "revision": tree.sig,
    });
    if reasons.is_empty() {
        record(true, false, &detail);
        return Ok(Some(detail));
    }
    if mode == Mode::Shadow {
        record(true, true, &detail);
        return Ok(Some(detail));
    }
    record(true, true, &detail);
    Err(ActionRefusal::new(
        "target_changed",
        format!(
            "element {idx} changed before delivery: {}",
            reasons.join(", ")
        ),
    )
    .with_extra("guard", detail)
    .with_suggestion("re-read cua state and retry with the new index (or CUA_GUARD=shadow to measure first)"))
}

/// Mean luma difference of the element crop between the cached observation and
/// the current window. A first mismatch is confirmed 50 ms later so an
/// in-flight animation is not mistaken for a changed target.
fn pixel_check(hwnd: isize, rect: &[i32]) -> Option<Value> {
    if rect.len() != 4 {
        return None;
    }
    let obs = crate::util::load_observation(hwnd)?;
    let shot_path = obs["screenshot"]["path"].as_str()?;
    let last = crate::util::load_last_state()?;
    if last["hwnd"].as_i64() != Some(hwnd as i64) {
        return None;
    }
    let origin = last["rect"].as_array()?;
    if origin.len() != 4 {
        return None;
    }
    let (ox, oy) = (origin[0].as_i64()? as i32, origin[1].as_i64()? as i32);
    let cached = image::open(shot_path).ok()?.to_luma8();
    let (cw, ch) = cached.dimensions();
    let rel = [rect[0] - ox, rect[1] - oy, rect[2], rect[3]];
    let first = frame_diff(hwnd, &cached, rel, cw, ch)?;
    let confirm = if first > 10.0 {
        std::thread::sleep(std::time::Duration::from_millis(50));
        frame_diff(hwnd, &cached, rel, cw, ch)
    } else {
        None
    };
    let confirmed = confirm.map(|d| d > 10.0).unwrap_or(false);
    Some(json!({
        "diff": first,
        "confirm_diff": confirm,
        "threshold": 10.0,
        "changed": confirmed,
    }))
}

fn frame_diff(
    hwnd: isize,
    cached: &image::GrayImage,
    rel: [i32; 4],
    cw: u32,
    ch: u32,
) -> Option<f64> {    let shot = crate::capture::shot_window(windows::Win32::Foundation::HWND(hwnd as *mut _), false).ok()?;
    let current = image::RgbaImage::from_raw(shot.width, shot.height, shot.rgba)?;
    let current = image::DynamicImage::ImageRgba8(current).to_luma8();
    let x = rel[0].max(0) as u32;
    let y = rel[1].max(0) as u32;
    let w = (rel[2].max(1) as u32).min(cw.saturating_sub(x)).min(current.width().saturating_sub(x));
    let h = (rel[3].max(1) as u32).min(ch.saturating_sub(y)).min(current.height().saturating_sub(y));
    if w < 4 || h < 4 {
        return None;
    }
    let mut sum = 0f64;
    let mut n = 0u64;
    for yy in y..y + h {
        for xx in x..x + w {
            let a = cached.get_pixel(xx, yy)[0] as f64;
            let b = current.get_pixel(xx, yy)[0] as f64;
            sum += (a - b).abs();
            n += 1;
        }
    }
    (n > 0).then(|| sum / n as f64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mode_parser_accepts_documented_names() {
        assert_eq!(Mode::parse("off"), Some(Mode::Off));
        assert_eq!(Mode::parse("shadow"), Some(Mode::Shadow));
        assert_eq!(Mode::parse("GUARD"), Some(Mode::Guard));
        assert_eq!(Mode::parse("on"), Some(Mode::On));
        assert_eq!(Mode::parse("maybe"), None);
    }

    #[test]
    fn override_wins_over_environment() {
        set_mode(Mode::Shadow);
        assert_eq!(current(), Mode::Shadow);
        clear_mode();
    }
}
