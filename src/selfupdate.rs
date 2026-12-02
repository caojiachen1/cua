// selfupdate.rs — replace the installed binaries from a fixed manifest.
// Trust comes from the caller-supplied SHA-256 (delivered out of band with the
// manifest); everything is verified before daemon stop or file replacement.
use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;

const MAX_DOWNLOAD: u64 = 512 * 1024 * 1024;

fn sha256_hex(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(bytes);
    hex::encode(h.finalize())
}

fn fetch(spec: &str) -> Result<Vec<u8>> {
    if spec.starts_with("http://") {
        bail!("refusing plain HTTP; use HTTPS or a local file");
    }
    if spec.starts_with("https://") {
        let resp = ureq::get(spec)
            .call()
            .map_err(|e| anyhow!("download {spec} failed: {e}"))?;
        let mut out = Vec::new();
        resp.into_reader()
            .take(MAX_DOWNLOAD)
            .read_to_end(&mut out)
            .context("read download")?;
        return Ok(out);
    }
    std::fs::read(spec).with_context(|| format!("read {spec}"))
}

fn find_named(root: &Path, name: &str, depth: usize) -> Option<PathBuf> {
    if depth == 0 {
        return None;
    }
    let entries = std::fs::read_dir(root).ok()?;
    for e in entries.flatten() {
        let p = e.path();
        if p.is_file() && p.file_name().and_then(|s| s.to_str()) == Some(name) {
            return Some(p);
        }
        if p.is_dir() {
            if let Some(hit) = find_named(&p, name, depth - 1) {
                return Some(hit);
            }
        }
    }
    None
}

fn extract(zip: &Path, dest: &Path) -> Result<()> {
    std::fs::create_dir_all(dest)?;
    let script = format!(
        "Expand-Archive -LiteralPath '{}' -DestinationPath '{}' -Force",
        zip.to_string_lossy().replace('\'', "''"),
        dest.to_string_lossy().replace('\'', "''")
    );
    let out = Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command", &script])
        .output()
        .context("run Expand-Archive")?;
    if !out.status.success() {
        bail!(
            "Expand-Archive failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(())
}

fn restart_daemon(bin: &Path) {
    let exe = if bin.join("cua.exe").exists() {
        bin.join("cua.exe")
    } else {
        bin.join("cua-core.exe")
    };
    use std::os::windows::process::CommandExt;
    let _ = Command::new(exe)
        .args(["daemon", "start"])
        .creation_flags(0x0800_0000)
        .spawn();
}

fn pick_sha(manifest: &Value, explicit: Option<&str>) -> String {
    explicit
        .or_else(|| manifest["sha256"].as_str())
        .unwrap_or("")
        .to_ascii_lowercase()
}

pub fn run(
    manifest: Option<&str>,
    zip: Option<&str>,
    sha256: Option<&str>,
    yes: bool,
    restart: bool,
) -> Result<i32> {
    let (version, url, expected) = match (manifest, zip) {
        (Some(m), None) => {
            let bytes = fetch(m)?;
            let v: Value = serde_json::from_slice(&bytes).context("manifest is not JSON")?;
            let version = v["version"].as_str().unwrap_or("").to_string();
            let url = v["url"].as_str().unwrap_or("").to_string();
            // an explicit --sha256 is a pin: it must win over the manifest
            let sha = pick_sha(&v, sha256);
            if version.is_empty() || url.is_empty() || sha.len() != 64 {
                bail!("manifest needs version, url and a 64-char sha256");
            }
            (version, url, sha)
        }
        (None, Some(z)) => {
            let sha = sha256
                .ok_or_else(|| anyhow!("--zip requires --sha256 (verify before installing)"))?
                .to_ascii_lowercase();
            ("local".to_string(), z.to_string(), sha)
        }
        _ => bail!("pass exactly one of --manifest or --zip"),
    };

    let bytes = fetch(&url)?;
    let actual = sha256_hex(&bytes);
    if actual != expected {
        crate::util::print_json(&json!({
            "schema": "cua-self-update-v1",
            "ok": false,
            "code": "sha256_mismatch",
            "expected": expected,
            "actual": actual,
            "detail": "archive was not installed",
        }));
        return Ok(1);
    }

    let bin = std::env::current_exe()?
        .parent()
        .ok_or_else(|| anyhow!("current exe has no parent"))?
        .to_path_buf();
    let stage = std::env::temp_dir().join(format!("cua-self-update-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&stage);
    std::fs::create_dir_all(&stage)?;
    let zip_path = stage.join("update.zip");
    std::fs::write(&zip_path, &bytes)?;
    extract(&zip_path, &stage.join("tree"))?;
    let staged_core = find_named(&stage.join("tree"), "cua-core.exe", 4)
        .ok_or_else(|| anyhow!("archive has no cua-core.exe"))?;
    let staged_launcher = find_named(&stage.join("tree"), "cua.exe", 4);
    let target_core = bin.join("cua-core.exe");
    if !target_core.exists() {
        bail!("installed bin has no cua-core.exe at {}", target_core.display());
    }

    let mut files = vec![json!({"path": target_core.to_string_lossy(), "from": staged_core.to_string_lossy()})];
    if let Some(l) = &staged_launcher {
        let target = bin.join("cua.exe");
        if target.exists() {
            files.push(json!({"path": target.to_string_lossy(), "from": l.to_string_lossy()}));
        }
    }
    if !yes {
        crate::util::print_json(&json!({
            "schema": "cua-self-update-v1",
            "ok": true,
            "dry_run": true,
            "version": version,
            "sha256": actual,
            "bin": bin.to_string_lossy(),
            "files": files,
            "detail": "verified; pass --yes to stop the daemon and replace these files",
        }));
        let _ = std::fs::remove_dir_all(&stage);
        return Ok(0);
    }

    crate::cli_host::stop_quiet()?;
    let mut backups: Vec<(PathBuf, PathBuf)> = Vec::new();
    let mut replaced = Vec::new();
    let result = (|| -> Result<()> {
        for f in &files {
            let target = PathBuf::from(f["path"].as_str().unwrap_or(""));
            let src = PathBuf::from(f["from"].as_str().unwrap_or(""));
            let backup = target.with_extension(format!("old-{version}"));
            if target.exists() {
                let _ = std::fs::remove_file(&backup);
                std::fs::rename(&target, &backup)
                    .with_context(|| format!("back up {}", target.display()))?;
                backups.push((target.clone(), backup));
            }
            std::fs::copy(&src, &target)
                .with_context(|| format!("install {}", target.display()))?;
            replaced.push(target.to_string_lossy().to_string());
        }
        Ok(())
    })();

    match result {
        Ok(()) => {
            if restart {
                restart_daemon(&bin);
            }
            crate::util::print_json(&json!({
                "schema": "cua-self-update-v1",
                "ok": true,
                "version": version,
                "sha256": actual,
                "replaced": replaced,
                "restarted": restart,
                "detail": if restart { "updated and daemon restarted" } else { "updated; start the daemon to load the new core" },
            }));
            let _ = std::fs::remove_dir_all(&stage);
            Ok(0)
        }
        Err(e) => {
            for (target, backup) in backups.iter().rev() {
                let _ = std::fs::copy(backup, target);
            }
            crate::util::print_json(&json!({
                "schema": "cua-self-update-v1",
                "ok": false,
                "code": "replace_failed",
                "detail": format!("{e:#}; previous binaries restored"),
            }));
            let _ = std::fs::remove_dir_all(&stage);
            Ok(1)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::pick_sha;
    use serde_json::json;

    #[test]
    fn explicit_sha_wins_over_manifest() {
        let m = json!({"sha256": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"});
        assert_eq!(
            pick_sha(&m, Some("BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB")),
            "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
        );
        assert_eq!(
            pick_sha(&m, None),
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
        );
    }
}
