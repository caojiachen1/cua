// composite.rs — one image for every top-level window of an app.
//
// A single-window `state` is the normal loop; this is the "where is this app
// right now" overview for multi-window apps (browser, IDE, chat). The composite
// is a convenience artifact, not a click coordinate space: each window keeps
// its own rect and screenshot.
use anyhow::{anyhow, Result};
use serde_json::{json, Value};
use std::path::PathBuf;

fn matches(info: &crate::win::WinInfo, sel: &str) -> bool {
    let s = sel.trim();
    if let Some(rest) = s.strip_prefix("pid:") {
        return rest.parse::<u32>().ok() == Some(info.pid);
    }
    for prefix in ["process:", "exe:", "app:"] {
        if let Some(rest) = s.strip_prefix(prefix) {
            let want = rest.to_ascii_lowercase();
            let want_exe = if want.ends_with(".exe") { want.clone() } else { format!("{want}.exe") };
            return info.process.eq_ignore_ascii_case(&want) || info.process.eq_ignore_ascii_case(&want_exe);
        }
    }
    if let Some(rest) = s.strip_prefix("path:") {
        let want = rest.replace('/', "\\").to_ascii_lowercase();
        return info.exe_path.to_ascii_lowercase() == want
            || info.exe_path.to_ascii_lowercase().ends_with(&format!("\\{want}"));
    }
    let want = s.to_ascii_lowercase();
    info.process.to_ascii_lowercase().contains(&want)
        || info.title.to_ascii_lowercase().contains(&want)
}

pub fn build(app: &str, max_windows: usize, include_minimized: bool, out: Option<&str>) -> Result<Value> {
    let max_windows = max_windows.clamp(1, 16);
    let mut windows: Vec<crate::win::WinInfo> = crate::win::list_windows(true)
        .into_iter()
        .filter(|w| !w.desktop_area && w.visible && matches(w, app))
        .collect();
    windows.sort_by_key(|w| (w.rect[1], w.rect[0]));
    windows.truncate(max_windows);
    if windows.is_empty() {
        return Err(anyhow!("no visible window matching '{app}'"));
    }

    let mut captured = Vec::new();
    let mut width = 0u32;
    let mut height = 0u32;
    for w in &windows {
        let shot = if w.minimized && !include_minimized {
            None
        } else {
            crate::capture::shot_window(windows::Win32::Foundation::HWND(w.hwnd as *mut _), false).ok()
        };
        if let Some(s) = &shot {
            width = width.max(s.width);
            height = height.saturating_add(s.height);
        }
        captured.push((w.clone(), shot));
    }
    if width == 0 || height == 0 {
        return Err(anyhow!("no capturable window for '{app}' (all minimized?)"));
    }

    let mut canvas = image::RgbaImage::new(width, height);
    let mut y = 0u32;
    let mut entries = Vec::new();
    for (w, shot) in captured {
        let mut entry = json!({
            "hwnd": w.hwnd,
            "title": w.title,
            "class": w.class,
            "pid": w.pid,
            "process": w.process,
            "rect": w.rect,
            "minimized": w.minimized,
            "screenshot": Value::Null,
            "composite_rect": Value::Null,
        });
        if let Some(s) = shot {
            let buf: &mut [u8] = canvas.as_mut();
            for row in 0..s.height {
                let src = (row * s.width * 4) as usize;
                let dst = ((y + row) * width * 4) as usize;
                let copy = (s.width * 4) as usize;
                buf[dst..dst + copy].copy_from_slice(&s.rgba[src..src + copy]);
            }
            entry["screenshot"] = json!({
                "width": s.width, "height": s.height, "source": s.source, "status": s.status,
            });
            entry["composite_rect"] = json!([0, y, s.width, s.height]);
            y += s.height;
        }
        entries.push(entry);
    }

    let view_id = format!("cv-{}", crate::util::new_state_id());
    let path: PathBuf = match out {
        Some(p) => PathBuf::from(p),
        None => crate::util::ensure_data_dir()
            .join("cache")
            .join(format!("{view_id}.png")),
    };
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    canvas.save(&path)?;
    Ok(json!({
        "schema": "cua-composite-view-v1",
        "ok": true,
        "view_id": view_id,
        "app": app,
        "width": width,
        "height": height,
        "composite": path.to_string_lossy(),
        "windows": entries,
    }))
}
