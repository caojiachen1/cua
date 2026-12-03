// skills.rs — install the shipped SKILL.md into every agent runtime's skill
// directory and report version drift. The contents are embedded so a prebuilt
// binary can install its matching skill without a source checkout.
use anyhow::{Context, Result};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

pub const SKILL_VERSION: &str = env!("CARGO_PKG_VERSION");
const CUA_SKILL: &str = include_str!("../SKILL.md");
const CUA_REFERENCE: &str = include_str!("../skill/REFERENCE.md");
const CUA_COOKBOOK: &str = include_str!("../skill/COOKBOOK.md");
const BROWSER_SKILL: &str = include_str!("../browser/SKILL.md");

pub fn default_roots() -> Vec<PathBuf> {
    if let Ok(raw) = std::env::var("CUA_SKILL_ROOTS") {
        let roots: Vec<PathBuf> = raw
            .split(';')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .collect();
        if !roots.is_empty() {
            return roots;
        }
    }
    let home = std::env::var("USERPROFILE")
        .ok()
        .map(PathBuf::from)
        .or_else(|| std::env::var("HOME").ok().map(PathBuf::from))
        .unwrap_or_default();
    vec![home.join(".agents").join("skills")]
}

fn marker_path(dir: &Path) -> PathBuf {
    dir.join(".cua-skill.json")
}

fn read_marker(dir: &Path) -> Option<Value> {
    let raw = std::fs::read(marker_path(dir)).ok()?;
    serde_json::from_slice(&raw).ok()
}

fn write_skill(dir: &Path, body: &str, dry_run: bool) -> Result<&'static str> {
    write_skill_file(dir, "SKILL.md", body, dry_run)
}

fn write_skill_file(dir: &Path, name: &str, body: &str, dry_run: bool) -> Result<&'static str> {
    let path = dir.join(name);
    let same = std::fs::read_to_string(&path)
        .map(|old| old == body)
        .unwrap_or(false);
    if !same && !dry_run {
        std::fs::create_dir_all(dir)
            .with_context(|| format!("create skill directory {}", dir.display()))?;
        std::fs::write(&path, body)
            .with_context(|| format!("write {}", path.display()))?;
    }
    Ok(if same { "unchanged" } else if dry_run { "would_write" } else { "written" })
}

/// Install both skills under each root. Returns a machine-readable report.
pub fn sync(roots: &[PathBuf], dry_run: bool) -> Result<Value> {
    let stamp = crate::util::now_iso();
    let mut reports = Vec::new();
    for root in roots {
        let mut entry = serde_json::Map::new();
        entry.insert("root".into(), json!(root.to_string_lossy()));
        for (name, body) in [("cua", CUA_SKILL), ("cua-browser", BROWSER_SKILL)] {
            let dir = root.join(name);
            let state = write_skill(&dir, body, dry_run)?;
            let layers = if name == "cua" {
                json!({
                    "REFERENCE.md": write_skill_file(&dir, "REFERENCE.md", CUA_REFERENCE, dry_run)?,
                    "COOKBOOK.md": write_skill_file(&dir, "COOKBOOK.md", CUA_COOKBOOK, dry_run)?,
                })
            } else {
                Value::Null
            };
            if !dry_run {
                let marker = json!({
                    "schema": "cua-skill-v1",
                    "name": name,
                    "version": SKILL_VERSION,
                    "installed": stamp,
                    "source": "embedded",
                    "layers": if name == "cua" { json!(["core", "reference", "cookbook"]) } else { json!(["core"]) },
                });
                std::fs::create_dir_all(&dir)?;
                std::fs::write(marker_path(&dir), serde_json::to_vec_pretty(&marker)?)?;
            }
            entry.insert(name.into(), json!(state));
            if name == "cua" {
                entry.insert("cua_layers".into(), layers);
            }
        }
        entry.insert("version".into(), json!(SKILL_VERSION));
        reports.push(Value::Object(entry));
    }
    Ok(json!({
        "schema": "cua-skill-sync-v1",
        "ok": true,
        "version": SKILL_VERSION,
        "dry_run": dry_run,
        "roots": reports,
    }))
}

/// Every installed skill root that has at least one of the two skills, with
/// its marker version. A missing marker is reported as null (legacy install).
pub fn status() -> Value {
    let roots = default_roots();
    let mut entries = Vec::new();
    for root in roots {
        for name in ["cua", "cua-browser"] {
            let dir = root.join(name);
            let skill = dir.join("SKILL.md");
            if !skill.exists() {
                continue;
            }
            let marker = read_marker(&dir);
            entries.push(json!({
                "root": root.to_string_lossy(),
                "name": name,
                "path": skill.to_string_lossy(),
                "version": marker.as_ref().and_then(|m| m.get("version")).cloned().unwrap_or(Value::Null),
                "installed": marker.as_ref().and_then(|m| m.get("installed")).cloned().unwrap_or(Value::Null),
            }));
        }
    }
    let stale: Vec<&Value> = entries
        .iter()
        .filter(|e| e["version"].as_str() != Some(SKILL_VERSION))
        .collect();
    json!({
        "schema": "cua-skill-status-v1",
        "core_version": SKILL_VERSION,
        "installed": entries,
        "count": entries.len(),
        "drift": !stale.is_empty(),
        "stale": stale,
        "fix": if stale.is_empty() { Value::Null } else { json!("cua skill sync") },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sync_writes_embedded_skills_and_status_sees_them() {
        let dir = std::env::temp_dir().join(format!("cua-skill-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let report = sync(std::slice::from_ref(&dir), false).unwrap();
        assert_eq!(report["version"], SKILL_VERSION);
        assert!(dir.join("cua").join("SKILL.md").exists());
        assert!(dir.join("cua").join("REFERENCE.md").exists());
        assert!(dir.join("cua").join("COOKBOOK.md").exists());
        assert!(dir.join("cua-browser").join("SKILL.md").exists());
        let marker: Value =
            serde_json::from_slice(&std::fs::read(dir.join("cua").join(".cua-skill.json")).unwrap())
                .unwrap();
        assert_eq!(marker["version"], SKILL_VERSION);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
