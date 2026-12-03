// policy.rs — persistent input delivery preference.
//
// This is a default for actions that do not pass --background; an explicit
// flag still wins. Values are intentionally narrow: `auto` and `background`.
use anyhow::{bail, Context, Result};
use serde_json::{json, Value};

pub fn status() -> Value {
    json!({
        "schema": "cua-policy-v1",
        "input": crate::util::input_policy(),
        "path": crate::util::config_path(),
    })
}

pub fn set_input(policy: &str) -> Result<Value> {
    let policy = policy.to_ascii_lowercase();
    if policy != "auto" && policy != "background" {
        bail!("--input must be auto or background");
    }
    let path = crate::util::config_path();
    let mut raw: Value = match std::fs::read(&path) {
        Ok(bytes) => {
            let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF".as_slice()).unwrap_or(&bytes);
            serde_json::from_slice(bytes)
                .with_context(|| format!("{} is not valid JSON; refusing to overwrite", path.display()))?
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => json!({}),
        Err(e) => return Err(e).with_context(|| format!("read {}", path.display())),
    };
    let obj = raw
        .as_object_mut()
        .with_context(|| format!("{} must contain a JSON object", path.display()))?;
    obj.insert("input_policy".into(), json!(policy));
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&path, serde_json::to_vec_pretty(&raw)?)?;
    Ok(json!({
        "schema": "cua-policy-v1",
        "ok": true,
        "input": policy,
        "path": path,
    }))
}
