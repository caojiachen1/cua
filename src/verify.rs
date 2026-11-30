// verify.rs — typed, bounded state verification.
//
// Instead of an agent hand-rolling `wait` + `state` + compare, one call carries
// a predicate document and polls it until it holds or the timeout expires. The
// result says what happened and why: verified / failed / unknown + reason.
//
// Supported predicate forms (recursive):
//   {"all":[...]} / {"any":[...]} / {"not":{...}}
//   {"window":{"exists":true,"title_contains":"...","foreground":true}}
//   {"element":{"index":6}|{"name":"Save","type":"Button"}|{"aid":"..."},
//    "property":"value","equals":"Ready"}
//
// Properties: exists, count, name, value, type, enabled, disabled, onscreen,
// toggle, selected, expanded, range.
use anyhow::{bail, Result};
use serde_json::{json, Value};
use std::time::{Duration, Instant};

use crate::uia;

pub struct Options {
    pub window: String,
    pub predicate: Value,
    pub timeout_ms: u64,
    pub interval_ms: u64,
}

pub fn run(opts: &Options) -> Result<Value> {
    let started = Instant::now();
    let timeout = Duration::from_millis(opts.timeout_ms.max(1));
    let interval = Duration::from_millis(opts.interval_ms.max(10));
    let mut last = Value::Null;
    let mut last_reason: Option<String> = None;
    let mut last_revision: Option<String> = None;
    loop {
        let ev = evaluate_once(&opts.window, &opts.predicate);
        last_revision = ev.revision.clone().or(last_revision);
        last = ev.detail.clone();
        match ev.satisfied {
            Some(true) => {
                return Ok(json!({
                    "schema": "cua-verify-v1",
                    "status": "verified",
                    "reason": "predicate_true",
                    "elapsed_ms": started.elapsed().as_millis() as u64,
                    "revision": last_revision,
                    "window": opts.window,
                    "checks": last,
                }));
            }
            Some(false) => {
                last_reason = ev.reason.clone();
            }
            None => {
                last_reason = ev.reason.clone();
            }
        }
        if started.elapsed() >= timeout {
            let unknown = last_reason
                .as_deref()
                .map(|r| {
                    matches!(
                        r,
                        "no_provider"
                            | "walker_error"
                            | "permission_denied"
                            | "capture_failed"
                            | "invalid_predicate"
                    )
                })
                .unwrap_or(false);
            return Ok(json!({
                "schema": "cua-verify-v1",
                "status": if unknown { "unknown" } else { "failed" },
                "reason": last_reason.unwrap_or_else(|| "timeout".into()),
                "elapsed_ms": started.elapsed().as_millis() as u64,
                "revision": last_revision,
                "window": opts.window,
                "checks": last,
            }));
        }
        std::thread::sleep(interval);
    }
}

struct Eval {
    /// Some(true) = predicate holds, Some(false) = does not, None = unreadable.
    satisfied: Option<bool>,
    reason: Option<String>,
    revision: Option<String>,
    detail: Value,
}

fn evaluate_once(selector: &str, predicate: &Value) -> Eval {
    let window_pred = predicate.get("window").cloned();
    let wants_exists = window_pred
        .as_ref()
        .and_then(|w| w.get("exists"))
        .and_then(|v| v.as_bool());
    let target = crate::win::resolve_window(selector);
    let target = match target {
        Ok(hwnd) => hwnd,
        Err(e) => {
            let missing_ok = wants_exists == Some(false);
            return Eval {
                satisfied: Some(missing_ok),
                reason: Some(if missing_ok {
                    "predicate_true".into()
                } else {
                    "window_not_found".into()
                }),
                revision: None,
                detail: json!({"window": {"exists": false, "error": e.to_string()}}),
            };
        }
    };
    if wants_exists == Some(false) {
        return Eval {
            satisfied: Some(false),
            reason: Some("window_still_exists".into()),
            revision: None,
            detail: json!({"window": {"exists": true}}),
        };
    }
    let info = crate::win::snapshot_window(target);
    let Some(info) = info else {
        return Eval {
            satisfied: None,
            reason: Some("no_provider".into()),
            revision: None,
            detail: json!({"window": {"exists": true}, "error": "cannot snapshot window"}),
        };
    };
    let mut window_ok = true;
    let mut window_detail = json!({"exists": true, "title": info.title, "class": info.class, "pid": info.pid});
    if let Some(w) = &window_pred {
        if let Some(v) = w.get("title_contains").and_then(|v| v.as_str()) {
            let ok = info.title.to_lowercase().contains(&v.to_lowercase());
            window_ok &= ok;
            window_detail["title_contains"] = json!({"expected": v, "ok": ok});
        }
        if let Some(v) = w.get("title_equals").and_then(|v| v.as_str()) {
            let ok = info.title == v;
            window_ok &= ok;
            window_detail["title_equals"] = json!({"expected": v, "ok": ok});
        }
        if let Some(v) = w.get("class").and_then(|v| v.as_str()) {
            let ok = info.class.eq_ignore_ascii_case(v);
            window_ok &= ok;
            window_detail["class"] = json!({"expected": v, "ok": ok});
        }
        if let Some(v) = w.get("process").and_then(|v| v.as_str()) {
            let ok = info.process.eq_ignore_ascii_case(v);
            window_ok &= ok;
            window_detail["process"] = json!({"expected": v, "ok": ok});
        }
        if let Some(v) = w.get("pid").and_then(|v| v.as_u64()) {
            let ok = info.pid as u64 == v;
            window_ok &= ok;
            window_detail["pid"] = json!({"expected": v, "ok": ok});
        }
        if w.get("foreground").and_then(|v| v.as_bool()) == Some(true) {
            let ok = crate::win::foreground_hwnd().0 == target.0;
            window_ok &= ok;
            window_detail["foreground"] = json!({"ok": ok});
        }
    }
    let needs_tree = predicate_needs_tree(predicate);
    let (tree, tree_error) = if needs_tree {
        match uia::walk_window_opts(
            target,
            uia::WalkOptions {
                max_depth: 24,
                max_nodes: 4000,
                redact: false,
                with_patterns: false,
                view: uia::WalkView::Control,
            },
        ) {
            Ok(t) => (Some(t), None),
            Err(e) => (None, Some(e.to_string())),
        }
    } else {
        (None, None)
    };
    let revision = tree.as_ref().map(|t| t.sig.clone());
    let mut detail = json!({"window": window_detail});
    let (ok, reason) = if !window_ok {
        (Some(false), Some("window_predicate_false".to_string()))
    } else {
        match eval_node(predicate, tree.as_ref(), &mut detail) {
            (Some(v), r) => (Some(v), r),
            (None, r) => (None, r.or(tree_error.map(|e| {
                if e.to_lowercase().contains("denied") {
                    "permission_denied".to_string()
                } else {
                    "walker_error".to_string()
                }
            }))),
        }
    };
    Eval {
        satisfied: ok,
        reason,
        revision,
        detail,
    }
}

fn predicate_needs_tree(v: &Value) -> bool {
    if v.get("element").is_some() {
        return true;
    }
    for key in ["all", "any"] {
        if let Some(arr) = v.get(key).and_then(|x| x.as_array()) {
            if arr.iter().any(predicate_needs_tree) {
                return true;
            }
        }
    }
    if let Some(inner) = v.get("not") {
        return predicate_needs_tree(inner);
    }
    false
}

/// Evaluate one predicate node. Returns (truth, reason) and appends evidence to
/// `detail.checks`. `None` means the tree could not be read for this check.
fn eval_node(
    pred: &Value,
    tree: Option<&uia::Tree>,
    detail: &mut Value,
) -> (Option<bool>, Option<String>) {
    let mut checks = Vec::new();
    let result = eval_inner(pred, tree, &mut checks);
    detail["checks"] = Value::Array(checks);
    result
}

fn eval_inner(
    pred: &Value,
    tree: Option<&uia::Tree>,
    checks: &mut Vec<Value>,
) -> (Option<bool>, Option<String>) {
    if let Some(arr) = pred.get("all").and_then(|v| v.as_array()) {
        let mut unknown: Option<String> = None;
        for p in arr {
            match eval_inner(p, tree, checks) {
                (Some(false), r) => {
                    checks.push(json!({"op": "all", "ok": false, "reason": r}));
                    return (Some(false), r);
                }
                (None, r) => unknown = unknown.or(r),
                _ => {}
            }
        }
        if let Some(r) = unknown {
            checks.push(json!({"op": "all", "ok": null, "reason": r}));
            return (None, Some(r));
        }
        checks.push(json!({"op": "all", "ok": true}));
        return (Some(true), None);
    }
    if let Some(arr) = pred.get("any").and_then(|v| v.as_array()) {
        let mut unknown: Option<String> = None;
        for p in arr {
            match eval_inner(p, tree, checks) {
                (Some(true), _) => {
                    checks.push(json!({"op": "any", "ok": true}));
                    return (Some(true), None);
                }
                (None, r) => unknown = unknown.or(r),
                _ => {}
            }
        }
        if let Some(r) = unknown {
            checks.push(json!({"op": "any", "ok": null, "reason": r}));
            return (None, Some(r));
        }
        checks.push(json!({"op": "any", "ok": false}));
        return (Some(false), Some("any_false".into()));
    }
    if let Some(inner) = pred.get("not") {
        let (v, r) = eval_inner(inner, tree, checks);
        return match v {
            Some(b) => (Some(!b), r),
            None => (None, r),
        };
    }
    let (Some(tree), Some(element)) = (tree, pred.get("element")) else {
        if pred.get("element").is_some() {
            return (None, Some("no_tree".into()));
        }
        return (Some(true), None);
    };
    let matches = select_nodes(tree, element);
    let property = pred
        .get("property")
        .and_then(|v| v.as_str())
        .unwrap_or("exists");
    if property == "count" {
        let n = matches.len() as f64;
        let ok = compare_number(n, pred);
        checks.push(json!({"element": element, "property": "count", "actual": n, "ok": ok}));
        return (
            Some(ok),
            if ok { None } else { Some("count_mismatch".into()) },
        );
    }
    let Some(node) = matches.first() else {
        let want = property == "exists"
            && pred.get("equals").and_then(|v| v.as_bool()) == Some(false);
        checks.push(json!({"element": element, "property": property, "found": false, "ok": want}));
        return (
            Some(want),
            if want { None } else { Some("element_not_found".into()) },
        );
    };
    let (actual, ok) = match property {
        "exists" => (
            json!(true),
            pred.get("equals").and_then(|v| v.as_bool()).unwrap_or(true),
        ),
        "name" => {
            let s = &node.name;
            (json!(s), compare_string(s, pred))
        }
        "value" => {
            let s = node.value.clone().unwrap_or_default();
            (json!(s), compare_string(&s, pred))
        }
        "type" => {
            let s = &node.ctype;
            (json!(s), compare_string(s, pred))
        }
        "enabled" => (
            json!(!node.disabled),
            pred.get("equals").and_then(|v| v.as_bool()).unwrap_or(true) == !node.disabled,
        ),
        "disabled" => (
            json!(node.disabled),
            pred.get("equals").and_then(|v| v.as_bool()) == Some(node.disabled),
        ),
        "onscreen" => (
            json!(!node.offscreen),
            pred.get("equals").and_then(|v| v.as_bool()).unwrap_or(true) == !node.offscreen,
        ),
        "toggle" => {
            let s = node.toggle.clone().unwrap_or_else(|| "indeterminate".into());
            let want = pred.get("equals").and_then(|v| v.as_str()).unwrap_or("on");
            (json!(s), s.eq_ignore_ascii_case(want))
        }
        "selected" => {
            let v = node.selected.unwrap_or(false);
            (json!(v), pred.get("equals").and_then(|v| v.as_bool()) == Some(v))
        }
        "expanded" => {
            let s = node.expanded.clone().unwrap_or_else(|| "collapsed".into());
            let want = pred.get("equals").and_then(|v| v.as_str()).unwrap_or("expanded");
            (json!(s), s.eq_ignore_ascii_case(want))
        }
        "range" => {
            let v = node.range.map(|r| r[0]).unwrap_or(0.0);
            (json!(v), compare_number(v, pred))
        }
        other => {
            checks.push(json!({"error": format!("unknown property '{other}'")}));
            return (None, Some("invalid_predicate".into()));
        }
    };
    checks.push(json!({"element": element, "property": property, "actual": actual, "ok": ok}));
    (
        Some(ok),
        if ok { None } else { Some("property_mismatch".into()) },
    )
}

fn select_nodes<'a>(tree: &'a uia::Tree, sel: &Value) -> Vec<&'a uia::Node> {
    if let Some(i) = sel.get("index").and_then(|v| v.as_u64()) {
        return tree
            .nodes
            .iter()
            .filter(|n| n.i as u64 == i)
            .collect();
    }
    let name = sel.get("name").and_then(|v| v.as_str());
    let aid = sel.get("aid").and_then(|v| v.as_str());
    let ctype = sel.get("type").and_then(|v| v.as_str());
    tree.nodes
        .iter()
        .filter(|n| {
            if let Some(v) = name {
                if !n.name.eq_ignore_ascii_case(v) {
                    return false;
                }
            }
            if let Some(v) = aid {
                if !n.aid.eq_ignore_ascii_case(v) {
                    return false;
                }
            }
            if let Some(v) = ctype {
                if !n.ctype.eq_ignore_ascii_case(v) {
                    return false;
                }
            }
            name.is_some() || aid.is_some() || ctype.is_some()
        })
        .collect()
}

fn compare_string(actual: &str, pred: &Value) -> bool {
    if let Some(want) = pred.get("equals").and_then(|v| v.as_str()) {
        return actual == want;
    }
    if let Some(want) = pred.get("contains").and_then(|v| v.as_str()) {
        return actual.to_lowercase().contains(&want.to_lowercase());
    }
    if let Some(want) = pred.get("regex").and_then(|v| v.as_str()) {
        return regex::Regex::new(want)
            .map(|re| re.is_match(actual))
            .unwrap_or(false);
    }
    if let Some(b) = pred.get("equals").and_then(|v| v.as_bool()) {
        return actual.eq_ignore_ascii_case(&b.to_string());
    }
    !actual.is_empty()
}

fn compare_number(actual: f64, pred: &Value) -> bool {
    if let Some(v) = pred.get("equals").and_then(|v| v.as_f64()) {
        return (actual - v).abs() < 1e-9;
    }
    if let Some(v) = pred.get("gt").and_then(|v| v.as_f64()) {
        if !(actual > v) {
            return false;
        }
    }
    if let Some(v) = pred.get("gte").and_then(|v| v.as_f64()) {
        if !(actual >= v) {
            return false;
        }
    }
    if let Some(v) = pred.get("lt").and_then(|v| v.as_f64()) {
        if !(actual < v) {
            return false;
        }
    }
    if let Some(v) = pred.get("lte").and_then(|v| v.as_f64()) {
        if !(actual <= v) {
            return false;
        }
    }
    pred.get("equals").is_some()
        || pred.get("gt").is_some()
        || pred.get("gte").is_some()
        || pred.get("lt").is_some()
        || pred.get("lte").is_some()
}

pub struct SettleOptions {
    pub window: String,
    pub idle_ms: u64,
    pub timeout_ms: u64,
    /// Optional dirty rectangle `x,y,w,h` in window coordinates. The frame
    /// digest then only covers that region, so unrelated animation elsewhere
    /// in the window cannot keep a local form area awake.
    pub rect: Option<(u32, u32, u32, u32)>,
}

/// Wait until the UIA tree stops changing for `idle_ms`. Animations, menus and
/// lazy-loaded lists all settle; a window that never stops animating returns
/// `timeout` with the last revision instead of blocking forever.
pub fn settle(opts: &SettleOptions) -> Result<Value> {
    let started = Instant::now();
    let idle = Duration::from_millis(opts.idle_ms.max(30));
    let timeout = Duration::from_millis(opts.timeout_ms.max(opts.idle_ms + 50));
    let hwnd = crate::win::resolve_window(&opts.window)?;
    let mut last = uia::tree_signature(hwnd).map_err(|e| anyhow::anyhow!("{e:#}"))?;
    let mut last_frame = frame_hash(hwnd, opts.rect);
    let mut since = Instant::now();
    let mut changes = 0u64;
    let mut frames = 0u64;
    loop {
        std::thread::sleep(Duration::from_millis(50));
        let current = match uia::tree_signature(hwnd) {
            Ok(s) => s,
            Err(e) => {
                return Ok(json!({
                    "schema": "cua-settle-v1",
                    "status": "unknown",
                    "reason": format!("{e:#}"),
                    "elapsed_ms": started.elapsed().as_millis() as u64,
                    "revision": last,
                }))
            }
        };
        let frame = frame_hash(hwnd, opts.rect);
        let tree_changed = current != last;
        let frame_changed = match (&frame, &last_frame) {
            (Some(a), Some(b)) => a != b,
            _ => false,
        };
        if tree_changed || frame_changed {
            last = current;
            last_frame = frame;
            since = Instant::now();
            changes += 1;
            if frame_changed {
                frames += 1;
            }
        }
        if since.elapsed() >= idle {
            return Ok(json!({
                "schema": "cua-settle-v1",
                "status": "settled",
                "revision": last,
                "changes": changes,
                "frame_changes": frames,
                "idle_ms": since.elapsed().as_millis() as u64,
                "elapsed_ms": started.elapsed().as_millis() as u64,
                "window": opts.window,
                "rect": opts.rect.map(|r| vec![r.0, r.1, r.2, r.3]),
            }));
        }
        if started.elapsed() >= timeout {
            return Ok(json!({
                "schema": "cua-settle-v1",
                "status": "timeout",
                "revision": last,
                "changes": changes,
                "frame_changes": frames,
                "elapsed_ms": started.elapsed().as_millis() as u64,
                "window": opts.window,
                "rect": opts.rect.map(|r| vec![r.0, r.1, r.2, r.3]),
            }));
        }
    }
}

/// Cheap frame digest; `None` when the window cannot be captured (DRM,
/// minimized). Tree settling still works in that case.
fn frame_hash(
    hwnd: windows::Win32::Foundation::HWND,
    rect: Option<(u32, u32, u32, u32)>,
) -> Option<u64> {
    let shot = crate::capture::shot_window(hwnd, false).ok()?;
    let cropped;
    let target = if let Some((x, y, w, h)) = rect {
        let x = x.min(shot.width.saturating_sub(1));
        let y = y.min(shot.height.saturating_sub(1));
        let w = w.min(shot.width.saturating_sub(x)).max(1);
        let h = h.min(shot.height.saturating_sub(y)).max(1);
        let mut rgba = Vec::with_capacity((w * h * 4) as usize);
        for row in y..y + h {
            let start = ((row * shot.width + x) * 4) as usize;
            let end = start + (w * 4) as usize;
            rgba.extend_from_slice(&shot.rgba[start..end]);
        }
        cropped = crate::capture::Shot {
            width: w,
            height: h,
            rgba,
            rendered: shot.rendered,
            status: shot.status,
            source: shot.source,
        };
        &cropped
    } else {
        &shot
    };
    let fp = crate::util::frame_fingerprint(target);
    Some(crate::util::fnv1a(fp.as_bytes()))
}

pub fn parse_predicate(raw: &str) -> Result<Value> {    let text = if let Some(path) = raw.strip_prefix('@') {
        std::fs::read_to_string(path)?
    } else {
        raw.to_string()
    };
    let v: Value = serde_json::from_str(&text)?;
    if !v.is_object() {
        bail!("predicate must be a JSON object");
    }
    Ok(v)
}
