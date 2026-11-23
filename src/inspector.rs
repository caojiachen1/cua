//! Live control inspector: a read-only snapshot of the foreground window's
//! UIA controls plus the vision boxes from the last perception observation.
//!
//! The preview host owns the actual overlay window (see `pointer.rs`); this
//! module only polls the window and sends immutable snapshots over a channel
//! so a slow UIA walk can never stall the cursor / control overlay.
//!
//! Why a foreground poll instead of a hotkey: `cua settings` starts the preview
//! host when the switch is enabled, and the poller follows whichever window the
//! user brings forward. The overlay is click-through, so it never becomes the
//! foreground window itself.

use std::sync::mpsc::Sender;
use std::time::Duration;

use windows::Win32::Foundation::HWND;

/// Visual provenance of one rectangle. UIA boxes are green; OCR / detector /
/// fused / caption boxes use a separate palette so the two sources are never
/// confused when both are visible.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Uia,
    Ocr,
    Detector,
    Fused,
    Caption,
}

#[derive(Clone, Debug)]
pub struct BoxItem {
    /// Screen coordinates, physical pixels: [x, y, width, height].
    pub rect: [i32; 4],
    pub label: String,
    pub kind: Kind,
}

#[derive(Clone, Debug)]
pub struct Snapshot {
    pub active: bool,
    pub title: String,
    pub boxes: Vec<BoxItem>,
    pub uia: usize,
    pub vision: usize,
}

impl Snapshot {
    fn inactive() -> Self {
        Self { active: false, title: String::new(), boxes: Vec::new(), uia: 0, vision: 0 }
    }
}

/// The switch lives in config.json so `cua settings` and the resident host
/// agree without another IPC channel. Default off: the poller is harmless but
/// the overlay must never appear on a stock install.
pub fn enabled() -> bool {
    crate::util::load_config_json()
        .get("live_inspector")
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
}

/// Start the one-shot polling thread. The receiver is drained by the preview
/// host's pump; dropping it stops the thread on the next send.
pub fn start(tx: Sender<Snapshot>) {
    let _ = std::thread::Builder::new()
        .name("cua-inspector".into())
        .spawn(move || {
            let mut last_on: Option<bool> = None;
            loop {
                let on = enabled();
                if !on {
                    if last_on != Some(false) {
                        let _ = tx.send(Snapshot::inactive());
                        last_on = Some(false);
                    }
                    std::thread::sleep(Duration::from_millis(500));
                    continue;
                }
                last_on = Some(true);
                if tx.send(collect()).is_err() {
                    return;
                }
                // A UIA walk can take a while; one second keeps the view
                // responsive without turning the foreground app into a constant
                // cross-process COM target.
                std::thread::sleep(Duration::from_millis(800));
            }
        });
}

fn collect() -> Snapshot {
    let hwnd = crate::win::foreground_hwnd();
    if hwnd.is_invalid() {
        return Snapshot {
            active: true,
            title: "无前台窗口".into(),
            boxes: Vec::new(),
            uia: 0,
            vision: 0,
        };
    }
    let title = crate::win::window_text(hwnd);
    let class = crate::win::window_class(hwnd);
    // Never inspect our own overlay or the desktop shell. The inspector window
    // is click-through and normally not foreground, but a focus glitch must
    // not turn it into a recursive tree.
    if class.contains("cua-inspector") || class == "Progman" || class == "WorkerW" {
        return Snapshot {
            active: true,
            title,
            boxes: Vec::new(),
            uia: 0,
            vision: 0,
        };
    }

    let mut boxes = Vec::new();
    let opts = crate::uia::WalkOptions {
        max_depth: 10,
        max_nodes: 600,
        redact: false,
        with_patterns: false,
        view: crate::uia::WalkView::Control,
    };
    if let Ok(tree) = crate::uia::walk_window_opts(hwnd, opts) {
        for n in tree.nodes.iter() {
            if n.i == 0 || n.offscreen {
                continue;
            }
            let [x, y, w, h] = n.rect;
            if w < 3 || h < 3 {
                continue;
            }
            // The root control already covers the whole window; drawing it
            // hides every child box behind one giant rectangle.
            if w >= 2400 && h >= 1300 {
                continue;
            }
            let name = n.name.trim();
            if !is_actionable(&n.ctype) {
                continue;
            }
            let label = if name.is_empty() {
                n.ctype.clone()
            } else {
                format!("{} · {}", n.ctype, truncate(name, 34))
            };
            boxes.push(BoxItem { rect: [x, y, w, h], label, kind: Kind::Uia });
            if boxes.len() >= 120 {
                break;
            }
        }
    }

    if crate::util::load_config_json()
        .get("perception_layout")
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
    {
        boxes.extend(vision_boxes(hwnd));
    }
    boxes.truncate(240);
    let uia = boxes.iter().filter(|b| b.kind == Kind::Uia).count();
    let vision = boxes.len().saturating_sub(uia);
    Snapshot { active: true, title, boxes, uia, vision }
}

fn is_actionable(ctype: &str) -> bool {
    matches!(
        ctype,
        "Button"
            | "Edit"
            | "Hyperlink"
            | "CheckBox"
            | "RadioButton"
            | "ComboBox"
            | "ListItem"
            | "TabItem"
            | "MenuItem"
            | "Slider"
            | "Spinner"
            | "ToolBar"
    )
}

fn truncate(s: &str, max: usize) -> String {
    let mut out = String::new();
    for (i, ch) in s.chars().enumerate() {
        if i >= max {
            out.push('…');
            break;
        }
        out.push(ch);
    }
    out
}

/// OCR/YOLO rectangles are only available when a perception observation has
/// been produced (`cua state --perception`, or 视觉布局检测 on). They are read
/// from the immutable observation cache; no model is loaded from this thread.
fn vision_boxes(hwnd: HWND) -> Vec<BoxItem> {
    let Some(obs) = crate::util::load_observation(hwnd.0 as isize) else {
        return Vec::new();
    };
    let Some(frame) = obs.get("frame") else {
        return Vec::new();
    };
    let origin = frame.get("screen_origin").and_then(|v| v.as_array());
    let ox = origin.and_then(|a| a.first()).and_then(|v| v.as_i64()).unwrap_or(0) as i32;
    let oy = origin.and_then(|a| a.get(1)).and_then(|v| v.as_i64()).unwrap_or(0) as i32;
    let scale = frame
        .get("pixel_scale")
        .and_then(|v| v.as_f64())
        .unwrap_or(1.0)
        .clamp(0.1, 8.0) as f32;
    let Some(elements) = obs.get("elements").and_then(|v| v.as_array()) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for e in elements {
        let Some(provenance) = e.get("provenance").and_then(|v| v.as_str()) else {
            continue;
        };
        let kind = match provenance {
            "uia" => continue,
            "ocr" => Kind::Ocr,
            "detector" => Kind::Detector,
            "fused" => Kind::Fused,
            "caption" => Kind::Caption,
            _ => continue,
        };
        let Some(rect) = e.get("rect_px").and_then(|v| v.as_array()) else {
            continue;
        };
        let vals: Vec<f32> = rect.iter().filter_map(|v| v.as_f64()).map(|v| v as f32).collect();
        if vals.len() < 4 {
            continue;
        }
        let x = ox + (vals[0] * scale).round() as i32;
        let y = oy + (vals[1] * scale).round() as i32;
        let w = (vals[2] * scale).round() as i32;
        let h = (vals[3] * scale).round() as i32;
        if w < 3 || h < 3 {
            continue;
        }
        let text = e
            .get("text")
            .and_then(|v| v.as_str())
            .or_else(|| e.get("caption").and_then(|v| v.as_str()))
            .unwrap_or("");
        let label = if text.is_empty() {
            format!("{} · {}", provenance, e.get("type").and_then(|v| v.as_str()).unwrap_or("element"))
        } else {
            format!("{} · {}", provenance, truncate(text, 34))
        };
        out.push(BoxItem { rect: [x, y, w, h], label, kind });
        if out.len() >= 80 {
            break;
        }
    }
    out
}
