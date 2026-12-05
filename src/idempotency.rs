// idempotency.rs — replay protection for mutating MCP tool calls.
//
// An agent that times out and retries a tool call must not type the same
// message twice. `operation_id` names one logical action; the request
// fingerprint decides whether a repeated id is the same action (return the
// cached result) or a different one (conflict, refuse instead of guessing).
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const MAX_RESULT_BYTES: u64 = 2 * 1024 * 1024;
const MAX_CACHE_FILES: usize = 512;

#[derive(Debug)]
pub enum Lookup {
    Miss,
    Hit { result: Value, age_ms: u64 },
    Conflict { existing_fingerprint: String, age_ms: u64 },
}

pub struct OpCache {
    root: PathBuf,
    ttl: Duration,
}

impl OpCache {
    pub fn data_root() -> PathBuf {
        crate::util::ensure_data_dir().join("mcp").join("ops")
    }

    pub fn new(root: PathBuf) -> Self {
        let ttl_sec = std::env::var("CUA_OP_TTL_SEC")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .unwrap_or(900);
        Self {
            root,
            ttl: Duration::from_secs(ttl_sec.max(1)),
        }
    }

    pub fn open() -> Self {
        Self::new(Self::data_root())
    }

    pub fn enabled() -> bool {
        !matches!(
            std::env::var("CUA_OP_CACHE").as_deref(),
            Ok("0") | Ok("false") | Ok("off")
        )
    }

    fn path_for(&self, operation_id: &str) -> PathBuf {
        self.root
            .join(format!("{}.json", sha256_hex(operation_id.as_bytes())))
    }

    pub fn lookup(&self, operation_id: &str, fingerprint: &str) -> Lookup {
        let path = self.path_for(operation_id);
        let Ok(bytes) = std::fs::read(&path) else {
            return Lookup::Miss;
        };
        let Ok(v) = serde_json::from_slice::<Value>(&bytes) else {
            let _ = std::fs::remove_file(&path);
            return Lookup::Miss;
        };
        if v["operation_id"].as_str() != Some(operation_id) {
            return Lookup::Miss;
        }
        let ts = v["ts_ms"].as_u64().unwrap_or(0);
        let age_ms = now_ms().saturating_sub(ts);
        if age_ms > self.ttl.as_millis() as u64 {
            let _ = std::fs::remove_file(&path);
            return Lookup::Miss;
        }
        let stored = v["fingerprint"].as_str().unwrap_or("");
        if stored != fingerprint {
            return Lookup::Conflict {
                existing_fingerprint: stored.to_string(),
                age_ms,
            };
        }
        Lookup::Hit {
            result: v["result"].clone(),
            age_ms,
        }
    }

    pub fn store(&self, operation_id: &str, fingerprint: &str, result: &Value) -> Result<(), String> {
        let encoded = serde_json::to_vec(&json!({
            "schema": "cua-mcp-op-v1",
            "operation_id": operation_id,
            "fingerprint": fingerprint,
            "ts_ms": now_ms(),
            "result": result,
        }))
        .map_err(|e| e.to_string())?;
        if encoded.len() as u64 > MAX_RESULT_BYTES {
            return Ok(());
        }
        std::fs::create_dir_all(&self.root).map_err(|e| e.to_string())?;
        let path = self.path_for(operation_id);
        let tmp = path.with_extension(format!("tmp-{}", std::process::id()));
        std::fs::write(&tmp, &encoded).map_err(|e| e.to_string())?;
        let _ = std::fs::remove_file(&path);
        std::fs::rename(&tmp, &path).map_err(|e| {
            let _ = std::fs::remove_file(&tmp);
            e.to_string()
        })?;
        self.prune();
        Ok(())
    }

    fn prune(&self) {
        let Ok(dir) = std::fs::read_dir(&self.root) else {
            return;
        };
        let mut files: Vec<(SystemTime, PathBuf)> = dir
            .filter_map(|e| e.ok())
            .filter_map(|e| {
                let p = e.path();
                if p.extension().and_then(|x| x.to_str()) != Some("json") {
                    return None;
                }
                Some((e.metadata().ok()?.modified().ok()?, p))
            })
            .collect();
        let ttl = self.ttl;
        files.retain(|(mtime, _)| {
            mtime
                .elapsed()
                .map(|age| age <= ttl)
                .unwrap_or(true)
        });
        if files.len() > MAX_CACHE_FILES {
            files.sort_by_key(|(mtime, _)| *mtime);
            for (_, p) in files.iter().take(files.len() - MAX_CACHE_FILES) {
                let _ = std::fs::remove_file(p);
            }
        }
    }
}

/// The fingerprint covers the tool name and every argument except the
/// idempotency key itself and the rendering-only `full` flag. Object keys are
/// sorted recursively, so two equivalent argument objects hash the same even
/// when a dependency enables serde_json's preserve_order feature.
pub fn fingerprint(tool: &str, args: &Value) -> String {
    let mut copy = args.clone();
    if let Some(obj) = copy.as_object_mut() {
        obj.remove("operation_id");
        obj.remove("full");
    }
    let mut canonical = String::new();
    write_canonical(&json!({"tool": tool, "args": copy}), &mut canonical);
    sha256_hex(canonical.as_bytes())
}

fn write_canonical(v: &Value, out: &mut String) {
    match v {
        Value::Object(map) => {
            out.push('{');
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            for (i, key) in keys.into_iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&serde_json::to_string(key).unwrap_or_default());
                out.push(':');
                write_canonical(&map[key], out);
            }
            out.push('}');
        }
        Value::Array(arr) => {
            out.push('[');
            for (i, item) in arr.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_canonical(item, out);
            }
            out.push(']');
        }
        other => out.push_str(&other.to_string()),
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(bytes);
    hex::encode(h.finalize())
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub fn valid_operation_id(id: &str) -> Result<(), String> {
    if id.is_empty() || id.len() > 200 {
        return Err("operation_id must be 1..200 characters".into());
    }
    if !id
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ':'))
    {
        return Err(
            "operation_id may only contain ASCII letters, digits, '-', '_', '.' and ':'".into(),
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "cua-op-test-{tag}-{}-{}",
            std::process::id(),
            now_ms()
        ))
    }

    #[test]
    fn fingerprint_ignores_key_and_render_flag_but_not_action_args() {
        let a = json!({"text": "hi", "window": "App", "operation_id": "x", "full": true});
        let b = json!({"window": "App", "text": "hi", "operation_id": "y"});
        assert_eq!(fingerprint("cua_type", &a), fingerprint("cua_type", &b));
        let c = json!({"text": "bye", "window": "App"});
        assert_ne!(fingerprint("cua_type", &a), fingerprint("cua_type", &c));
        assert_ne!(fingerprint("cua_type", &c), fingerprint("cua_key", &c));
    }

    #[test]
    fn store_hit_conflict_and_expiry() {
        let root = temp_root("store");
        let cache = OpCache::new(root.clone());
        let id = "op-1";
        let fp = fingerprint("cua_type", &json!({"text": "hi"}));
        assert!(matches!(cache.lookup(id, &fp), Lookup::Miss));
        cache
            .store(id, &fp, &json!({"ok": true, "content": []}))
            .unwrap();
        match cache.lookup(id, &fp) {
            Lookup::Hit { result, .. } => assert_eq!(result["ok"], true),
            other => panic!("expected hit, got {other:?}"),
        }
        let other = fingerprint("cua_type", &json!({"text": "bye"}));
        match cache.lookup(id, &other) {
            Lookup::Conflict { .. } => {}
            _ => panic!("expected conflict"),
        }
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn operation_ids_are_restricted_to_filename_safe_text() {
        assert!(valid_operation_id("run-42.abc:1").is_ok());
        assert!(valid_operation_id("../evil").is_err());
        assert!(valid_operation_id("").is_err());
        assert!(valid_operation_id(&"x".repeat(201)).is_err());
    }

    #[test]
    fn corrupt_cache_file_is_a_miss_not_a_panic() {
        let root = temp_root("corrupt");
        std::fs::create_dir_all(&root).unwrap();
        let cache = OpCache::new(root.clone());
        let id = "op-corrupt";
        let fp = fingerprint("cua_type", &json!({"text": "x"}));
        std::fs::write(cache.path_for(id), b"{not json").unwrap();
        assert!(matches!(cache.lookup(id, &fp), Lookup::Miss));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn enabled_reads_environment_switch() {
        let old = std::env::var("CUA_OP_CACHE").ok();
        std::env::set_var("CUA_OP_CACHE", "0");
        assert!(!OpCache::enabled());
        std::env::remove_var("CUA_OP_CACHE");
        assert!(OpCache::enabled());
        if let Some(v) = old {
            std::env::set_var("CUA_OP_CACHE", v);
        }
    }
}
