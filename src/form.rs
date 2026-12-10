// form.rs — local, deterministic form planner.
//
// This is the System-1 decision layer's baseline: given the structured elements
// of a window and a bag of facts, score which field each fact belongs to and
// return a plan. It deliberately does not type anything; the caller applies the
// plan through set-value/click, so a wrong score is visible before it mutates
// the form.
//
// The scoring is lexical (label tokens + a small synonym table), not a model.
// It is the labelled-data-free baseline that a future CUA-S1-style model must
// beat; every plan is also a training example when recorded as a trajectory.
use anyhow::{bail, Context, Result};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;

use crate::uia;

pub struct Options {
    pub window: String,
    pub values: String,
    pub min_score: f64,
    pub depth: usize,
}

pub fn parse_values(raw: &str) -> Result<Map<String, Value>> {
    let text = if let Some(path) = raw.strip_prefix('@') {
        std::fs::read_to_string(path).with_context(|| format!("read values file {path}"))?
    } else {
        raw.to_string()
    };
    let v: Value = serde_json::from_str(&text).context("values must be a JSON object")?;
    match v {
        Value::Object(m) if !m.is_empty() => Ok(m),
        Value::Object(_) => bail!("values object is empty"),
        _ => bail!("values must be a JSON object of field -> value"),
    }
}

pub fn run(opts: &Options) -> Result<Value> {
    let values = parse_values(&opts.values)?;
    let hwnd = crate::win::resolve_window(&opts.window)?;
    let info = crate::win::snapshot_window(hwnd);
    let tree = uia::walk_window_opts(
        hwnd,
        uia::WalkOptions {
            max_depth: opts.depth.clamp(3, 40),
            max_nodes: 3000,
            redact: false,
            with_patterns: false,
            view: uia::WalkView::Control,
        },
    )?;
    let fields: Vec<&uia::Node> = tree
        .nodes
        .iter()
        .filter(|n| is_field(n))
        .collect();
    let mut labels = Vec::new();
    for f in &fields {
        labels.push(label_for(&tree.nodes, f));
    }
    let keys: Vec<&String> = values.keys().collect();
    let mut plan = Vec::new();
    let mut used: BTreeMap<String, bool> = BTreeMap::new();
    for (f, label) in fields.iter().zip(labels.iter()) {
        let mut best: Option<(&String, f64, &'static str)> = None;
        for key in &keys {
            let (score, why) = score(key, label, &f.name, &f.aid);
            if best.map(|(_, s, _)| score > s).unwrap_or(true) {
                best = Some((key, score, why));
            }
        }
        let Some((key, score, why)) = best else { continue };
        if score < opts.min_score {
            continue;
        }
        used.insert((*key).clone(), true);
        plan.push(json!({
            "index": f.i,
            "type": f.ctype,
            "label": label,
            "name": f.name,
            "value": f.value,
            "field_value": values.get(key).cloned().unwrap_or(Value::Null),
            "matched_key": key,
            "score": (score * 1000.0).round() / 1000.0,
            "reason": why,
            "disabled": f.disabled,
            "offscreen": f.offscreen,
        }));
    }
    let unmatched: Vec<Value> = values
        .iter()
        .filter(|(k, _)| !used.contains_key(*k))
        .map(|(k, v)| json!({"key": k, "value": v}))
        .collect();
    let mut warnings = Vec::new();
    if plan.is_empty() {
        warnings.push("no field matched a value; re-observe with --patterns or add synonyms");
    }
    if tree.truncated {
        warnings.push("tree was truncated; some fields may be missing");
    }
    let ambiguous = plan
        .iter()
        .filter(|p| p["score"].as_f64().unwrap_or(0.0) < 0.75)
        .count();
    Ok(json!({
        "schema": "cua-form-plan-v1",
        "window": info.map(|i| json!({"hwnd": i.hwnd, "title": i.title, "class": i.class, "process": i.process})),
        "revision": tree.sig,
        "fields_total": fields.len(),
        "matched": plan.len(),
        "ambiguous": ambiguous,
        "plan": plan,
        "unmatched": unmatched,
        "warnings": warnings,
        "note": "plan only; apply with `cua set-value --window ... --index N --value ...`",
    }))
}

fn is_field(n: &uia::Node) -> bool {
    if n.offscreen || n.disabled {
        return false;
    }
    matches!(
        n.ctype.as_str(),
        "Edit" | "Document" | "ComboBox" | "Spinner" | "Text" | "Custom"
    ) && (n.value.is_some()
        || matches!(n.ctype.as_str(), "Edit" | "Document" | "ComboBox" | "Spinner"))
}

/// The nearest label-looking node: same row to the left, or directly above.
fn label_for(nodes: &[uia::Node], field: &uia::Node) -> String {
    if !field.name.trim().is_empty() && !looks_like_value(&field.name) {
        return field.name.clone();
    }
    // i64: UIA rectangles are doubled into i32 and a hostile provider can put
    // the extremes there; the sums/differences below would otherwise wrap
    // (release) or panic (debug) and mis-score the label.
    let (fx, fy, fw, fh) = (
        field.rect[0] as i64,
        field.rect[1] as i64,
        field.rect[2] as i64,
        field.rect[3] as i64,
    );
    let mut best: Option<(&uia::Node, i64)> = None;
    for n in nodes {
        if n.i == field.i || !is_label(n) {
            continue;
        }
        let (nx, ny, nw, nh) = (
            n.rect[0] as i64,
            n.rect[1] as i64,
            n.rect[2] as i64,
            n.rect[3] as i64,
        );
        let vertical_overlap = ny < fy + fh && ny + nh > fy;
        let left_same_row = vertical_overlap && nx + nw <= fx + 8 && fx - (nx + nw) < 220;
        let above = (fy - (ny + nh)).abs() < 60 && nx < fx + fw && nx + nw > fx;
        if !left_same_row && !above {
            continue;
        }
        let score = if left_same_row {
            (fx - (nx + nw)).max(0)
        } else {
            (fy - (ny + nh)).abs() + 40
        };
        if best.map(|(_, s)| score < s).unwrap_or(true) {
            best = Some((n, score));
        }
    }
    best.map(|(n, _)| n.name.clone())
        .filter(|s| !s.trim().is_empty())
        .or_else(|| (!field.aid.trim().is_empty()).then(|| field.aid.clone()))
        .or_else(|| (!field.class.trim().is_empty()).then(|| field.class.clone()))
        .unwrap_or_else(|| field.name.clone())
}

fn is_label(n: &uia::Node) -> bool {
    matches!(n.ctype.as_str(), "Text" | "StaticText" | "Pane" | "Group")
        && !n.name.trim().is_empty()
        && n.name.len() <= 80
        && n.value.is_none()
}

fn looks_like_value(s: &str) -> bool {
    let t = s.trim();
    !t.is_empty()
        && (t.contains('@') || t.chars().filter(|c| c.is_ascii_digit()).count() > 4)
}

fn normalize(s: &str) -> String {
    s.to_lowercase()
        .replace(['_', '-', ':', '*', '（', '）', '(', ')', '[', ']'], " ")
}

fn score(key: &str, label: &str, name: &str, aid: &str) -> (f64, &'static str) {
    let k = normalize(key);
    let targets = [normalize(label), normalize(name), normalize(aid)];
    if targets.iter().any(|t| !t.is_empty() && *t == k) {
        return (1.0, "exact label");
    }
    if let Some(syn) = synonym(&k) {
        if targets.iter().any(|t| t.contains(syn)) {
            return (0.88, "synonym");
        }
    }
    // Token overlap over the label: "First name" vs "first_name".
    let kt: Vec<&str> = k.split_whitespace().filter(|t| t.len() > 1).collect();
    let mut best = 0.0;
    for t in &targets {
        if t.is_empty() {
            continue;
        }
        let tt: Vec<&str> = t.split_whitespace().filter(|x| x.len() > 1).collect();
        if kt.is_empty() || tt.is_empty() {
            continue;
        }
        let hits = kt.iter().filter(|x| tt.iter().any(|y| *y == **x || y.contains(**x))).count();
        let score = hits as f64 / kt.len().max(tt.len()) as f64;
        if score > best {
            best = score;
        }
    }
    if best > 0.0 {
        return ((0.5 + best * 0.35).min(0.85), "token overlap");
    }
    if targets.iter().any(|t| !t.is_empty() && (t.contains(k.as_str()) || k.contains(t.as_str()))) {
        return (0.6, "substring");
    }
    (0.0, "no match")
}

fn synonym(key: &str) -> Option<&'static str> {
    let table: &[(&str, &str)] = &[
        ("name", "姓名"),
        ("姓名", "name"),
        ("email", "邮箱"),
        ("邮箱", "email"),
        ("mail", "邮箱"),
        ("phone", "电话"),
        ("电话", "phone"),
        ("mobile", "手机"),
        ("手机", "mobile"),
        ("address", "地址"),
        ("地址", "address"),
        ("city", "城市"),
        ("城市", "city"),
        ("company", "公司"),
        ("公司", "company"),
        ("title", "职位"),
        ("职位", "title"),
        ("password", "密码"),
        ("密码", "password"),
        ("search", "搜索"),
        ("搜索", "search"),
        ("user", "用户名"),
        ("用户名", "user"),
    ];
    table.iter().find(|(k, _)| *k == key).map(|(_, v)| *v)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_and_synonym_scores() {
        assert_eq!(score("email", "Email", "", "").0, 1.0);
        assert!(score("email", "邮箱", "", "").0 >= 0.88);
        assert!(score("first_name", "First name", "", "").0 > 0.7);
        assert_eq!(score("zzz", "Email", "", "").0, 0.0);
    }

    #[test]
    fn values_must_be_an_object() {
        assert!(parse_values("[]").is_err());
        assert!(parse_values(r#"{"name":"Ada"}"#).is_ok());
    }
}
