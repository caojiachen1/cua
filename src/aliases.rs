// aliases.rs — stable app names for launch/open.
//
// Resolution order: user aliases (data_dir/aliases.json) -> URL/protocol ->
// exact local path -> Start-menu search. The chosen route is reported as
// `resolved_by` so a caller can tell an alias from a raw path or protocol.
use anyhow::Result;
use serde_json::{json, Value};
use std::path::Path;

#[derive(Debug, Clone)]
pub struct Resolved {
    pub target: String,
    pub resolved_by: &'static str,
    pub input: String,
}

fn user_aliases() -> serde_json::Map<String, Value> {
    let path = crate::util::data_dir().join("aliases.json");
    let Ok(raw) = std::fs::read(path) else { return Default::default() };
    let Ok(v) = serde_json::from_slice::<Value>(&raw) else { return Default::default() };
    v.as_object().cloned().unwrap_or_default()
}

fn builtin_terms(name: &str) -> Option<&'static str> {
    match name.to_ascii_lowercase().as_str() {
        "wechat" | "weixin" | "微信" => Some("微信"),
        "wecom" | "wxwork" | "企业微信" => Some("企业微信"),
        "qq" => Some("QQ"),
        "feishu" | "lark" | "飞书" => Some("飞书"),
        "dingtalk" | "钉钉" => Some("钉钉"),
        "edge" | "msedge" => Some("Microsoft Edge"),
        "chrome" | "googlechrome" => Some("Google Chrome"),
        "notepad" | "记事本" => Some("记事本"),
        "explorer" | "资源管理器" => Some("文件资源管理器"),
        _ => None,
    }
}

pub fn resolve(name: &str) -> Result<Option<Resolved>> {
    let q = name.trim();
    if q.is_empty() {
        return Ok(None);
    }
    let aliases = user_aliases();
    if let Some(v) = aliases.get(q).or_else(|| aliases.get(&q.to_ascii_lowercase())) {
        if let Some(target) = v.as_str() {
            return Ok(Some(Resolved {
                target: target.to_string(),
                resolved_by: "alias",
                input: q.to_string(),
            }));
        }
    }
    if q.contains("://") || q.starts_with("ms-") || q.starts_with("shell:") {
        return Ok(Some(Resolved {
            target: q.to_string(),
            resolved_by: "protocol",
            input: q.to_string(),
        }));
    }
    if Path::new(q).is_file() {
        return Ok(Some(Resolved {
            target: q.to_string(),
            resolved_by: "path",
            input: q.to_string(),
        }));
    }
    let term = builtin_terms(q).unwrap_or(q);
    if let Ok(v) = crate::startapps::resolve(term) {
        if let Some(aumid) = v["match"]["aumid"].as_str() {
            return Ok(Some(Resolved {
                target: format!("shell:AppsFolder\\{aumid}"),
                resolved_by: "startapps",
                input: q.to_string(),
            }));
        }
    }
    Ok(None)
}

pub fn list() -> Value {
    let aliases = user_aliases();
    let mut rows = Vec::new();
    for (k, v) in aliases {
        rows.push(json!({"name": k, "target": v, "resolved_by": "alias"}));
    }
    for (alias, term) in [
        ("wechat", "WeChat"), ("wecom", "WeCom"), ("qq", "QQ"),
        ("feishu", "Feishu"), ("dingtalk", "DingTalk"), ("edge", "Microsoft Edge"),
        ("chrome", "Google Chrome"), ("notepad", "Notepad"), ("explorer", "File Explorer"),
    ] {
        rows.push(json!({"name": alias, "search": term, "resolved_by": "startapps"}));
    }
    json!({"schema": "cua-aliases-v1", "aliases": rows, "path": crate::util::data_dir().join("aliases.json")})
}
