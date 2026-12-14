// consent.rs — per-application authorization for automation.
//
// The existing gates answer "is this app forbidden" (the never-automate list)
// and "can UIA reach it" (integrity). They do not answer "did the user agree
// that an agent may drive this app". That decision is per application and
// survives restarts, so it lives in a small store keyed by an identity that
// outlives the process: the executable path (or the process name when the path
// is protected). Pid and window title are never the identity — both change
// between runs while the app stays the same.
//
// Modes mirror the guard idiom:
//   off      no record, no gate
//   shadow   record the decision in the receipt, never refuse (default)
//   enforce  refuse unknown apps with APP_APPROVAL_REQUIRED
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

const SCHEMA: &str = "cua-consent-v1";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Off,
    Shadow,
    Enforce,
}

impl Default for Mode {
    fn default() -> Self {
        Mode::Shadow
    }
}

impl Mode {
    pub fn parse(s: &str) -> Result<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "off" => Ok(Mode::Off),
            "shadow" => Ok(Mode::Shadow),
            "enforce" | "on" => Ok(Mode::Enforce),
            other => bail!("unknown consent mode '{other}' (expected off|shadow|enforce)"),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Mode::Off => "off",
            Mode::Shadow => "shadow",
            Mode::Enforce => "enforce",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct App {
    pub id: String,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub exe: String,
    /// allow | deny
    pub decision: String,
    #[serde(default)]
    pub at: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Store {
    #[serde(default = "schema_name")]
    schema: String,
    #[serde(default)]
    mode: Mode,
    #[serde(default)]
    apps: Vec<App>,
}

fn schema_name() -> String {
    SCHEMA.to_string()
}

impl Default for Store {
    fn default() -> Self {
        Store {
            schema: schema_name(),
            mode: Mode::default(),
            apps: Vec::new(),
        }
    }
}

fn path() -> PathBuf {
    crate::util::data_dir().join("control").join("consent.json")
}

fn read() -> Store {
    let p = path();
    let bytes = match std::fs::read(&p) {
        Ok(b) => b,
        Err(_) => return Store::default(),
    };
    let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF".as_slice()).unwrap_or(&bytes);
    serde_json::from_slice(bytes).unwrap_or_default()
}

fn write(store: &Store) -> Result<()> {
    let p = path();
    if let Some(dir) = p.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
    }
    let tmp = p.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(store)?)
        .with_context(|| format!("write {}", tmp.display()))?;
    std::fs::rename(&tmp, &p).with_context(|| format!("replace {}", p.display()))?;
    Ok(())
}

/// Stable identity for a window's application. The exe path wins because it
/// tells two installs of the same process name apart; protected processes fall
/// back to the image name, which is still stable across pids.
pub fn identity(win: &crate::win::WinInfo) -> String {
    let exe = win.exe_path.trim();
    if !exe.is_empty() {
        let clean = exe.strip_prefix(r"\\?\").unwrap_or(exe);
        return format!("exe:{}", clean.to_ascii_lowercase());
    }
    if !win.process.trim().is_empty() {
        return format!("proc:{}", win.process.to_ascii_lowercase());
    }
    format!("pid:{}", win.pid)
}

#[derive(Clone, Debug)]
pub struct Check {
    pub mode: Mode,
    pub id: String,
    pub label: String,
    /// allow | deny | unknown
    pub decision: &'static str,
}

impl Check {
    pub fn to_json(&self) -> serde_json::Value {
        let enforced = self.mode == Mode::Enforce;
        // `unenforced` is the honest word for shadow: the store recorded a
        // decision, but nothing checks it. Reporting `unknown` for that
        // conflated "no record" with "not enforced".
        let decision = match (enforced, self.decision) {
            (false, "unknown") => "unenforced",
            _ => self.decision,
        };
        serde_json::json!({
            "app": self.id,
            "label": self.label,
            "decision": decision,
            "recorded_decision": self.decision,
            "enforced": enforced,
            "mode": self.mode.as_str(),
        })
    }

    pub fn refused(&self) -> Option<(&'static str, String)> {
        if self.mode != Mode::Enforce {
            return None;
        }
        match self.decision {
            "deny" => Some((
                "APP_BLOCKED",
                format!("{} is blocked by cua consent", self.label),
            )),
            "unknown" => Some((
                "APP_APPROVAL_REQUIRED",
                format!("{} has not been approved for automation", self.label),
            )),
            _ => None,
        }
    }
}

pub fn check(win: &crate::win::WinInfo) -> Check {
    let store = read();
    let id = identity(win);
    let label = if win.process.trim().is_empty() {
        id.clone()
    } else {
        win.process.clone()
    };
    let decision = store
        .apps
        .iter()
        .find(|a| a.id == id)
        .map(|a| a.decision.as_str())
        .unwrap_or("unknown");
    Check {
        mode: store.mode,
        id,
        label,
        decision: match decision {
            "allow" => "allow",
            "deny" => "deny",
            _ => "unknown",
        },
    }
}

pub fn status() -> serde_json::Value {
    let store = read();
    serde_json::json!({
        "schema": SCHEMA,
        "mode": store.mode.as_str(),
        "path": path().display().to_string(),
        "apps": store.apps,
    })
}

pub fn set_mode(mode: &str) -> Result<serde_json::Value> {
    let mode = Mode::parse(mode)?;
    let mut store = read();
    store.mode = mode;
    write(&store)?;
    Ok(status())
}

/// Normalize a CLI selector into a store identity: `exe:<path>`, `proc:<name>`
/// or `pid:<n>`; a bare value that looks like a path becomes an exe entry,
/// anything else becomes a process name.
pub fn selector_id(selector: &str) -> String {
    let s = selector.trim();
    let lower = s.to_ascii_lowercase();
    for prefix in ["exe:", "proc:", "pid:"] {
        if lower.starts_with(prefix) {
            return format!("{prefix}{}", lower[prefix.len()..].trim());
        }
    }
    if s.contains('\\') || s.contains('/') || lower.ends_with(".exe") {
        let clean = s.strip_prefix(r"\\?\").unwrap_or(s);
        return format!("exe:{}", clean.to_ascii_lowercase());
    }
    format!("proc:{}", lower)
}

fn label_for(id: &str) -> String {
    if let Some(rest) = id.strip_prefix("exe:") {
        return std::path::Path::new(rest)
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| rest.to_string());
    }
    id.split_once(':').map(|(_, v)| v.to_string()).unwrap_or_default()
}

pub fn decide(selector: &str, decision: &str) -> Result<serde_json::Value> {
    let id = selector_id(selector);
    let mut store = read();
    store.apps.retain(|a| a.id != id);
    store.apps.push(App {
        id: id.clone(),
        label: label_for(&id),
        exe: id.strip_prefix("exe:").unwrap_or("").to_string(),
        decision: decision.to_string(),
        at: crate::util::now_iso(),
    });
    write(&store)?;
    Ok(serde_json::json!({
        "schema": SCHEMA,
        "ok": true,
        "app": id,
        "decision": decision,
        "mode": store.mode.as_str(),
    }))
}

pub fn revoke(selector: &str) -> Result<serde_json::Value> {
    let id = selector_id(selector);
    let mut store = read();
    let before = store.apps.len();
    store.apps.retain(|a| a.id != id);
    let removed = store.apps.len() != before;
    write(&store)?;
    Ok(serde_json::json!({
        "schema": SCHEMA,
        "ok": true,
        "app": id,
        "removed": removed,
    }))
}

pub fn list() -> serde_json::Value {
    let store = read();
    serde_json::json!({
        "schema": SCHEMA,
        "mode": store.mode.as_str(),
        "apps": store.apps,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selectors_normalize_to_stable_ids() {
        assert_eq!(
            selector_id(r"D:\Apps\Notepad.exe"),
            r"exe:d:\apps\notepad.exe"
        );
        assert_eq!(selector_id("notepad.exe"), "exe:notepad.exe");
        assert_eq!(selector_id("Notepad"), "proc:notepad");
        assert_eq!(selector_id("PROC:Code.exe"), "proc:code.exe");
    }

    #[test]
    fn enforce_refuses_unknown_and_denied() {
        let mk = |decision| Check {
            mode: Mode::Enforce,
            id: "exe:x".into(),
            label: "x.exe".into(),
            decision,
        };
        assert_eq!(mk("unknown").refused().unwrap().0, "APP_APPROVAL_REQUIRED");
        assert_eq!(mk("deny").refused().unwrap().0, "APP_BLOCKED");
        assert!(mk("allow").refused().is_none());
    }
}
