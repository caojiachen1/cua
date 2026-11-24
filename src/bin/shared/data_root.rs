// Small shared resolver for the standalone GUI/launcher binaries.
//
// `config.json` stays in the fixed bootstrap directory; the `data_root` key in
// it points at the movable cache/recordings/browser-profile/model tree. Tests
// and isolated sessions still pin everything with `CUA_DATA_DIR`.

#![allow(dead_code)]

use serde_json::Value;
use std::path::{Path, PathBuf};

pub const KEY: &str = "data_root";

pub fn env_override() -> bool {
    std::env::var("CUA_DATA_DIR")
        .ok()
        .is_some_and(|d| !d.trim().is_empty())
}

pub fn base_dir() -> PathBuf {
    if let Ok(d) = std::env::var("CUA_DATA_DIR") {
        if !d.trim().is_empty() {
            return PathBuf::from(d);
        }
    }
    default_base_dir()
}

fn default_base_dir() -> PathBuf {
    let base = std::env::var("LOCALAPPDATA")
        .or_else(|_| std::env::var("USERPROFILE"))
        .unwrap_or_else(|_| ".".into());
    PathBuf::from(base).join("cua")
}

/// Config file location. `CUA_CONFIG_DIR` lets a child session keep the
/// bootstrap settings while `CUA_DATA_DIR` points at the movable tree.
pub fn config_path() -> PathBuf {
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

pub fn config_json() -> Value {
    std::fs::read(config_path())
        .ok()
        .and_then(|b| {
            let b = b
                .strip_prefix(b"\xEF\xBB\xBF".as_slice())
                .unwrap_or(&b)
                .to_vec();
            serde_json::from_slice(&b).ok()
        })
        .unwrap_or_else(|| serde_json::json!({}))
}

pub fn configured() -> Option<PathBuf> {
    let raw = config_json()
        .get(KEY)
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)?;
    Some(raw)
}

/// Effective root the CLI will use for this settings file.
pub fn dir() -> PathBuf {
    if env_override() {
        return base_dir();
    }
    configured().unwrap_or_else(base_dir)
}

/// Root after applying one candidate value, without waiting for a save.
pub fn effective(raw: &str) -> PathBuf {
    if env_override() {
        return base_dir();
    }
    let raw = raw.trim();
    if raw.is_empty() {
        base_dir()
    } else {
        PathBuf::from(raw)
    }
}

/// Paths that would let robocopy copy a directory into itself.
pub fn nested(a: &Path, b: &Path) -> bool {
    let key = |p: &Path| {
        p.to_string_lossy()
            .replace('/', "\\")
            .trim_end_matches('\\')
            .to_ascii_lowercase()
    };
    let a = key(a);
    let b = key(b);
    if a == b {
        return true;
    }
    b.starts_with(&(a.clone() + "\\")) || a.starts_with(&(b + "\\"))
}
