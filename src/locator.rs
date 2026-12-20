// locator.rs — saved, relocatable desktop element identities.
//
// A locator is captured from the latest `state` observation and resolved
// later by UIA attributes, not by a volatile runtime id. It is deliberately
// conservative: ambiguous candidates are refused instead of clicked.
use anyhow::{anyhow, bail, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use uiautomation::UIElement;
use windows::Win32::Foundation::HWND;

use crate::uia;
use crate::{input, Target};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct WindowHint {
    pub hwnd: isize,
    pub pid: u32,
    pub process: String,
    pub title: String,
    pub class: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct SavedLocator {
    pub schema: String,
    pub name: String,
    pub id: String,
    pub saved_at: u64,
    pub window_selector: String,
    pub window: WindowHint,
    pub locator: uia::Locator,
}

pub(crate) struct Resolved {
    pub saved: SavedLocator,
    pub target: Target,
    pub element: UIElement,
    pub rect: [i32; 4],
    pub rid: Vec<i32>,
}

fn locators_dir() -> Result<PathBuf> {
    let dir = crate::util::ensure_data_dir().join("locators");
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

fn safe_id(name: &str) -> String {
    let mut base: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect();
    base = base.trim_matches('_').trim_matches('.').to_string();
    if base.is_empty() {
        base = "locator".into();
    }
    // Keep files predictable but avoid collisions after sanitising.
    let digest = Sha256::digest(name.as_bytes());
    let suffix = hex::encode(&digest[..4]);
    format!("{base}-{suffix}")
}

fn path_for(name: &str) -> Result<PathBuf> {
    Ok(locators_dir()?.join(format!("{}.json", safe_id(name))))
}

fn load(name: &str) -> Result<SavedLocator> {
    let exact = path_for(name)?;
    let path = if exact.is_file() {
        exact
    } else {
        let dir = locators_dir()?;
        let mut found = None;
        for entry in std::fs::read_dir(dir)? {
            let entry = entry?;
            if entry.path().extension().and_then(|s| s.to_str()) != Some("json") {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(entry.path()) else { continue };
            let Ok(v) = serde_json::from_str::<SavedLocator>(&text) else { continue };
            if v.name.eq_ignore_ascii_case(name) || v.id.eq_ignore_ascii_case(name) {
                found = Some(entry.path());
                break;
            }
        }
        found.ok_or_else(|| anyhow!("locator '{name}' not found; run 'cua locator list'"))?
    };
    let text = std::fs::read_to_string(&path)?;
    let saved: SavedLocator = serde_json::from_str(&text)
        .map_err(|e| anyhow!("invalid locator file {}: {e}", path.display()))?;
    if saved.schema != "cua-locator-v1" {
        bail!("unsupported locator schema '{}' in {}", saved.schema, path.display());
    }
    Ok(saved)
}

fn target_for(saved: &SavedLocator) -> Result<Target> {
    // Prefer the exact saved hwnd only while it still belongs to the same
    // process. Otherwise fall back to the selector, process, then title.
    if saved.window.hwnd != 0 {
        let h = HWND(saved.window.hwnd as *mut _);
        if let Some(info) = crate::win::snapshot_window(h) {
            if info.pid == saved.window.pid
                || (!saved.window.process.is_empty()
                    && info.process.eq_ignore_ascii_case(&saved.window.process))
            {
                return Ok(Target { info, hwnd: h });
            }
        }
    }
    let candidates = [
        saved.window_selector.clone(),
        format!("process:{}", saved.window.process),
        format!("title:{}", saved.window.title),
    ];
    for sel in candidates {
        if sel.is_empty() || sel == "process:" || sel == "title:" {
            continue;
        }
        if let Ok(t) = crate::resolve_target(&sel) {
            return Ok(t);
        }
    }
    bail!(
        "window for locator '{}' is gone or ambiguous (saved process '{}', title '{}')",
        saved.name,
        saved.window.process,
        saved.window.title
    )
}

fn resolve_on(saved: &SavedLocator, target: &Target) -> Result<(UIElement, [i32; 4], Vec<i32>)> {
    let el = uia::find_by_locator(target.hwnd, &saved.locator)?;
    let r = el
        .get_bounding_rectangle()
        .map_err(|e| anyhow!("locator element has no rect: {e}"))?;
    let rect = uia::rect_of(&r);
    if rect[2] <= 0 || rect[3] <= 0 {
        bail!("locator element has an empty rect; re-observe and save again");
    }
    let rid = el.get_runtime_id().unwrap_or_default();
    Ok((el, rect, rid))
}

pub(crate) fn resolve(name: &str) -> Result<Resolved> {
    let saved = load(name)?;
    let target = target_for(&saved)?;
    let (element, rect, rid) = resolve_on(&saved, &target)?;
    Ok(Resolved { saved, target, element, rect, rid })
}

fn window_json(target: &Target) -> Value {
    json!({
        "hwnd": target.info.hwnd,
        "title": target.info.title,
        "class": target.info.class,
        "pid": target.info.pid,
        "process": target.info.process,
        "rect": target.info.rect,
    })
}

fn saved_json(saved: &SavedLocator) -> Value {
    json!({
        "schema": "cua-locator-v1",
        "id": saved.id,
        "name": saved.name,
        "saved_at": saved.saved_at,
        "window_selector": saved.window_selector,
        "window": saved.window,
        "locator": saved.locator,
    })
}

pub(crate) fn save(window: &str, index: usize, name: &str) -> Result<i32> {
    if name.trim().is_empty() {
        bail!("--name must not be empty");
    }
    let t = crate::resolve_target(window)?;
    let locator = uia::locator_for_index(t.hwnd, index)?;
    let saved = SavedLocator {
        schema: "cua-locator-v1".into(),
        name: name.to_string(),
        id: safe_id(name),
        saved_at: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0),
        window_selector: window.to_string(),
        window: WindowHint {
            hwnd: t.info.hwnd,
            pid: t.info.pid,
            process: t.info.process.clone(),
            title: t.info.title.clone(),
            class: t.info.class.clone(),
        },
        locator,
    };
    let path = path_for(name)?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(&saved)?)?;
    std::fs::rename(&tmp, &path)?;
    crate::util::print_json(&json!({
        "schema": "cua-locator-v1",
        "ok": true,
        "locator": saved_json(&saved),
        "path": path,
    }));
    Ok(0)
}

pub(crate) fn list() -> Result<i32> {
    let dir = locators_dir()?;
    let mut rows = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        if entry.path().extension().and_then(|s| s.to_str()) != Some("json") {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(entry.path()) else { continue };
        let Ok(saved) = serde_json::from_str::<SavedLocator>(&text) else { continue };
        rows.push(saved_json(&saved));
    }
    rows.sort_by(|a, b| {
        a["name"].as_str().unwrap_or("").cmp(b["name"].as_str().unwrap_or(""))
    });
    crate::util::print_json(&json!({
        "schema": "cua-locator-list-v1",
        "count": rows.len(),
        "locators": rows,
    }));
    Ok(0)
}

pub(crate) fn show(name: &str) -> Result<i32> {
    let saved = load(name)?;
    let resolved = resolve(name)?;
    crate::util::print_json(&json!({
        "schema": "cua-locator-resolve-v1",
        "ok": true,
        "locator": saved_json(&saved),
        "window": window_json(&resolved.target),
        "rid": resolved.rid,
        "rect": resolved.rect,
        "center": [resolved.rect[0] + resolved.rect[2] / 2, resolved.rect[1] + resolved.rect[3] / 2],
    }));
    Ok(0)
}

pub(crate) fn delete(name: &str) -> Result<i32> {
    let path = path_for(name)?;
    if !path.is_file() {
        let saved = load(name)?;
        let actual = path_for(&saved.id)?;
        std::fs::remove_file(&actual)?;
        crate::util::print_json(&json!({
            "schema": "cua-locator-v1", "ok": true, "deleted": saved.name, "path": actual
        }));
        return Ok(0);
    }
    std::fs::remove_file(&path)?;
    crate::util::print_json(&json!({
        "schema": "cua-locator-v1", "ok": true, "deleted": name, "path": path
    }));
    Ok(0)
}

pub(crate) fn click(
    name: &str,
    double: bool,
    btn: input::ClickBtn,
    background: bool,
    record: &Option<String>,
) -> Result<i32> {
    let n = name.to_string();
    // A recorded step has to replay as the caller wrote it; the short argv is
    // only what an unrecorded receipt shows.
    let argv = if record.is_some() {
        crate::record_argv(record)
    } else {
        vec!["locator".into(), "click".into(), n.clone()]
    };
    crate::guarded_action(
        "locator-click",
        argv,
        record,
        || Ok(resolve(&n)?.target),
        |cfg, t| crate::safety_gate(cfg, t),
        |t| {
            let saved = load(&n)?;
            let (_, _, rid) = resolve_on(&saved, t)?;
            let d = if background {
                uia::click_element_background(t.hwnd, &rid, double, btn)?
            } else {
                uia::click_element(t.hwnd, &rid, double, btn)?
            };
            Ok((d, Some(crate::util::new_state_id())))
        },
    )
}

pub(crate) fn set_value(name: &str, value: &str, clear: bool, record: &Option<String>) -> Result<i32> {
    let n = name.to_string();
    let v = if clear { String::new() } else { value.to_string() };
    let argv = if record.is_some() {
        crate::record_argv(record)
    } else {
        vec!["locator".into(), "set-value".into(), n.clone()]
    };
    crate::guarded_action(
        "locator-set-value",
        argv,
        record,
        || Ok(resolve(&n)?.target),
        |cfg, t| crate::safety_gate(cfg, t),
        |t| {
            let saved = load(&n)?;
            let (_, _, rid) = resolve_on(&saved, t)?;
            let d = uia::set_value_element(t.hwnd, &rid, &v)?;
            Ok((d, Some(crate::util::new_state_id())))
        },
    )
}

pub(crate) fn get_value(name: &str) -> Result<i32> {
    let r = resolve(name)?;
    let v = uia::get_value_element(r.target.hwnd, &r.rid)?;
    crate::util::print_json(&json!({
        "schema": "cua-value-v1",
        "window": window_json(&r.target),
        "locator": r.saved.name,
        "value": v,
    }));
    Ok(0)
}

pub(crate) fn toggle(name: &str, desired: Option<bool>) -> Result<i32> {
    let n = name.to_string();
    crate::guarded_action(
        "locator-toggle",
        vec!["locator".into(), "toggle".into(), n.clone()],
        &None,
        || Ok(resolve(&n)?.target),
        |cfg, t| crate::safety_gate(cfg, t),
        |t| {
            let saved = load(&n)?;
            let (_, _, rid) = resolve_on(&saved, t)?;
            let (d, state, _) = match desired {
                Some(on) => uia::set_toggle_element(t.hwnd, &rid, on)?,
                None => {
                    let (d, state) = uia::toggle_element(t.hwnd, &rid)?;
                    (d, state, true)
                }
            };
            Ok((format!("{d} (now {state})"), Some(crate::util::new_state_id())))
        },
    )
}

pub(crate) fn select(name: &str) -> Result<i32> {
    let n = name.to_string();
    crate::guarded_action(
        "locator-select",
        vec!["locator".into(), "select".into(), n.clone()],
        &None,
        || Ok(resolve(&n)?.target),
        |cfg, t| crate::safety_gate(cfg, t),
        |t| {
            let saved = load(&n)?;
            let (_, _, rid) = resolve_on(&saved, t)?;
            let (d, selected) = uia::select_element(t.hwnd, &rid)?;
            Ok((format!("{d} (selected={selected})"), Some(crate::util::new_state_id())))
        },
    )
}

pub(crate) fn expand(name: &str, collapse: bool) -> Result<i32> {
    let n = name.to_string();
    crate::guarded_action(
        if collapse { "locator-collapse" } else { "locator-expand" },
        vec!["locator".into(), if collapse { "collapse" } else { "expand" }.into(), n.clone()],
        &None,
        || Ok(resolve(&n)?.target),
        |cfg, t| crate::safety_gate(cfg, t),
        |t| {
            let saved = load(&n)?;
            let (_, _, rid) = resolve_on(&saved, t)?;
            let (d, state) = if collapse {
                uia::collapse_element(t.hwnd, &rid)?
            } else {
                uia::expand_element(t.hwnd, &rid)?
            };
            Ok((format!("{d} (now {state})"), Some(crate::util::new_state_id())))
        },
    )
}
