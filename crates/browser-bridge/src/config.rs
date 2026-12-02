//! Where the bridge keeps its token, its port and the installed extension copy.
//!
//! Everything lives under cua's movable data root (`%LOCALAPPDATA%\cua` by
//! default, or the `data_root` key in `config.json`, or `$CUA_DATA_DIR` when a
//! test or an isolated agent session overrides it), so a single folder holds
//! the config, the daemon log and the extension the browser was pointed at.
//! `config.json` itself stays in the bootstrap directory because it carries
//! the data-root pointer.

use serde_json::{json, Value};
use std::path::PathBuf;

/// Port the daemon listens on when nothing overrides it.
pub const DEFAULT_PORT: u16 = 8765;

fn default_base_dir() -> PathBuf {
    let base = std::env::var("LOCALAPPDATA")
        .or_else(|_| std::env::var("USERPROFILE"))
        .unwrap_or_else(|_| ".".into());
    PathBuf::from(base).join("cua")
}

fn base_data_dir() -> PathBuf {
    if let Ok(d) = std::env::var("CUA_DATA_DIR") {
        if !d.trim().is_empty() {
            return PathBuf::from(d);
        }
    }
    default_base_dir()
}

/// A child session inherits `CUA_DATA_DIR` pointing at the movable tree and
/// receives `CUA_CONFIG_DIR` for the bootstrap settings. Keep the config
/// isolated when `CUA_DATA_DIR` itself carries one (tests, isolated runs).
fn config_path() -> PathBuf {
    if let Ok(d) = std::env::var("CUA_CONFIG_DIR") {
        let d = d.trim();
        if !d.is_empty() {
            return PathBuf::from(d).join("config.json");
        }
    }
    if let Ok(d) = std::env::var("CUA_DATA_DIR") {
        let d = d.trim();
        if !d.is_empty() {
            return PathBuf::from(d).join("config.json");
        }
    }
    default_base_dir().join("config.json")
}

pub fn data_dir() -> PathBuf {
    if let Ok(d) = std::env::var("CUA_DATA_DIR") {
        if !d.trim().is_empty() {
            return PathBuf::from(d);
        }
    }
    if let Ok(bytes) = std::fs::read(config_path()) {
        let bytes = bytes
            .strip_prefix(b"\xEF\xBB\xBF".as_slice())
            .unwrap_or(&bytes);
        if let Ok(v) = serde_json::from_slice::<Value>(&bytes) {
            if let Some(root) = v
                .get("data_root")
                .and_then(|x| x.as_str())
                .map(str::trim)
                .filter(|p| !p.is_empty())
            {
                return PathBuf::from(root);
            }
        }
    }
    base_data_dir()
}

/// `browser.json` — kept apart from cua's own `config.json` so neither writer
/// can clobber the other.
pub fn path() -> PathBuf {
    data_dir().join("browser.json")
}

/// The unpacked extension cua installs and the browser loads.
pub fn default_extension_dir() -> PathBuf {
    data_dir().join("browser-ext")
}

pub fn read() -> Value {
    std::fs::read_to_string(path())
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or(Value::Null)
}

pub fn write(map: &serde_json::Map<String, Value>) {
    let p = path();
    if let Some(dir) = p.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(p, serde_json::to_string_pretty(map).unwrap_or_default());
}

pub fn port_of(v: &Value) -> u16 {
    v.get("port")
        .and_then(|x| x.as_u64())
        .filter(|n| *n > 0 && *n < 65536)
        .map(|n| n as u16)
        .unwrap_or(DEFAULT_PORT)
}

/// 64 hex chars from the OS CSPRNG. `None` means the platform RNG failed and
/// pairing must be refused rather than fall back to something guessable.
pub fn random_token() -> Option<String> {
    let mut bytes = [0u8; 32];
    getrandom::getrandom(&mut bytes).ok()?;
    let mut t = String::with_capacity(64);
    for b in bytes {
        t.push_str(&format!("{b:02x}"));
    }
    Some(t)
}

/// Token and port, generating and persisting a token on first use.
///
/// This is the **extension** token: it is handed to the browser extension and
/// only authenticates the `cua-auth.*` (reverse-RPC) role. Agents use
/// [`agent_token`] instead, so a leaked agent credential cannot impersonate the
/// extension and intercept tool calls.
pub fn token_and_port() -> Result<(String, u16), String> {
    tokens_and_port().map(|(ext, _, port)| (ext, port))
}

/// Both role tokens and the port, generating either on first use.
pub fn tokens_and_port() -> Result<(String, String, u16), String> {
    let mut cfg = read().as_object().cloned().unwrap_or_default();
    let mut generated = false;
    let mut ensure = |key: &str| -> Result<String, String> {
        match cfg.get(key).and_then(|v| v.as_str()) {
            Some(t) if t.len() >= 32 => Ok(t.to_string()),
            _ => {
                let t = random_token()
                    .ok_or("OS CSPRNG unavailable — refusing to generate a predictable token")?;
                cfg.insert(key.into(), json!(t));
                generated = true;
                Ok(t)
            }
        }
    };
    let ext = ensure("token")?;
    let agent = ensure("agent_token")?;
    if generated {
        write(&cfg);
    }
    let port = cfg
        .get("port")
        .and_then(|v| v.as_u64())
        .filter(|n| *n > 0 && *n < 65536)
        .map(|n| n as u16)
        .unwrap_or(DEFAULT_PORT);
    Ok((ext, agent, port))
}

/// The agent-role token. Never handed to the extension or a web page.
pub fn agent_token() -> Result<String, String> {
    tokens_and_port().map(|(_, agent, _)| agent)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn port_falls_back_and_rejects_zero() {
        assert_eq!(port_of(&json!({})), DEFAULT_PORT);
        assert_eq!(port_of(&json!({"port": 0})), DEFAULT_PORT);
        assert_eq!(port_of(&json!({"port": 9000})), 9000);
    }

    #[test]
    fn token_shape() {
        let a = random_token().expect("OS CSPRNG must work on the test host");
        assert_eq!(a.len(), 64);
        assert!(a.chars().all(|c| c.is_ascii_hexdigit()));
    }
}
