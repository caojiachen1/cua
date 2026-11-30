// shot_index.rs — keep the last screenshot's identity and age so a model never
// mistakes an old frame for current state. Nothing embeds image bytes here; the
// placeholder is a textual marker a client can show instead of re-reading a
// stale file.
use serde_json::{json, Value};
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn index_path() -> PathBuf {
    let s = crate::util::session();
    let name = if s == "default" {
        "shot-index.json".to_string()
    } else {
        format!("shot-index-{s}.json")
    };
    crate::util::data_dir().join(name)
}

fn placeholder_after_ms() -> u64 {
    std::env::var("CUA_SHOT_PLACEHOLDER_MS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(120_000)
}

/// Record a new screenshot and return the previous-shot placeholder when that
/// previous frame is old enough to be misleading.
pub fn record(id: &str, path: &str, scope: &str) -> Value {
    let path_buf = index_path();
    let prev: Option<Value> = std::fs::read(&path_buf)
        .ok()
        .and_then(|raw| serde_json::from_slice(&raw).ok());
    let now = now_ms();
    let previous = prev.as_ref().and_then(|p| {
        let old_id = p["shot_id"].as_str().unwrap_or("");
        if old_id.is_empty() || old_id == id {
            return None;
        }
        let ts = p["ts_ms"].as_u64().unwrap_or(now);
        let age = now.saturating_sub(ts);
        if age < placeholder_after_ms() {
            return None;
        }
        Some(json!({
            "shot_id": old_id,
            "path": p["path"].clone(),
            "scope": p["scope"].clone(),
            "age_ms": age,
            "placeholder": format!("[earlier screenshot omitted: {:.1}s old, {}]", age as f64 / 1000.0, old_id),
        }))
    });
    let entry = json!({
        "schema": "cua-shot-index-v1",
        "shot_id": id,
        "path": path,
        "scope": scope,
        "ts_ms": now,
        "captured_at": crate::util::now_iso(),
    });
    let tmp = path_buf.with_extension("json.tmp");
    if std::fs::write(&tmp, serde_json::to_vec_pretty(&entry).unwrap_or_default()).is_ok() {
        let _ = std::fs::rename(&tmp, &path_buf);
    }
    previous.unwrap_or(Value::Null)
}

/// Metadata attached to every fresh screenshot.
pub fn fresh(id: &str, path: &str, scope: &str) -> Value {
    json!({
        "shot_id": id,
        "captured_at": crate::util::now_iso(),
        "age_ms": 0,
        "previous_screenshot": record(id, path, scope),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn placeholder_text_names_the_age() {
        let age = 185_000u64;
        let text = format!("[earlier screenshot omitted: {:.1}s old, {}]", age as f64 / 1000.0, "s-1");
        assert!(text.contains("185.0s"));
    }
}
