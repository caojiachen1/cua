// traj.rs — per-step trajectory recording.
//
// A trajectory is a directory of ordered steps. Every JSON document that goes
// through util::print_json (state, observations, action receipts, verify
// results, ...) is written as one step with the argv that produced it, and any
// screenshot it references is copied next to it. This gives a replayable,
// reviewable record without touching each command's implementation.
//
// Recording is opt-in: `cua traj start` writes a small state file under the
// data root. `CUA_TRAJECTORY_DIR` enables the same capture for one shell
// without the state file.
use anyhow::{Context, Result};
use serde_json::{json, Value};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

const STATE_FILE: &str = "trajectory.json";
const REDACTED: &str = "[redacted]";

thread_local! {
    static IN_CAPTURE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn now_iso() -> String {
    crate::util::now_iso()
}

fn state_path() -> PathBuf {
    crate::util::data_dir().join(STATE_FILE)
}

fn read_state() -> Option<Value> {
    let raw = std::fs::read(state_path()).ok()?;
    serde_json::from_slice(&raw).ok()
}

fn env_dir() -> Option<PathBuf> {
    std::env::var("CUA_TRAJECTORY_DIR")
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

/// Start a trajectory. `dir` is used verbatim when absolute; a relative value
/// is resolved under the data root's `trajectories` folder.
pub fn start(name: &str, dir: Option<&str>, redact: &[String], shots: bool) -> Result<Value> {
    let name = if name.trim().is_empty() {
        format!(
            "run-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0)
        )
    } else {
        name.trim().to_string()
    };
    let root = match dir {
        Some(d) if !d.trim().is_empty() => PathBuf::from(d),
        _ => crate::util::data_dir().join("trajectories").join(&name),
    };
    std::fs::create_dir_all(&root)
        .with_context(|| format!("create trajectory dir {}", root.display()))?;
    let mut meta = json!({
        "schema": "cua-trajectory-v1",
        "name": name,
        "dir": root.to_string_lossy(),
        "started": now_iso(),
        "cwd": std::env::current_dir().map(|p| p.to_string_lossy().to_string()).unwrap_or_default(),
        "version": env!("CARGO_PKG_VERSION"),
        "redact": redact,
        "shots": shots,
        "steps": 0,
    });
    write_state(&meta)?;
    // Keep the matching rules in the active recorder only. They can
    // themselves be sensitive and must not travel with an exported run.
    meta.as_object_mut().unwrap().remove("redact");
    let _ = std::fs::write(
        root.join("metadata.json"),
        serde_json::to_vec_pretty(&meta).unwrap_or_default(),
    );
    Ok(meta)
}

fn write_state(v: &Value) -> Result<()> {
    let path = state_path();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let bytes = serde_json::to_vec_pretty(v).unwrap_or_default();
    let mut f = std::fs::File::create(&path)?;
    f.write_all(&bytes)?;
    f.flush()?;
    Ok(())
}

pub fn stop() -> Result<Value> {
    let state = read_state();
    let summary = match &state {
        Some(s) => json!({
            "schema": "cua-trajectory-stop-v1",
            "stopped": true,
            "name": s["name"].clone(),
            "dir": s["dir"].clone(),
            "steps": s["steps"].clone(),
        }),
        None => json!({"schema": "cua-trajectory-stop-v1", "stopped": false, "detail": "no active trajectory"}),
    };
    let _ = std::fs::remove_file(state_path());
    Ok(summary)
}

pub fn status() -> Value {
    match read_state() {
        Some(mut s) => {
            if let Some(obj) = s.as_object_mut() {
                obj.remove("redact");
            }
            s["active"] = Value::Bool(true);
            s["state_file"] = json!(state_path().to_string_lossy());
            s
        }
        None => json!({
            "schema": "cua-trajectory-v1",
            "active": false,
            "env": env_dir().map(|p| p.to_string_lossy().to_string()),
        }),
    }
}

/// Export a recorded trajectory as ATIF-shaped JSON or JSONL. The exporter is
/// deliberately lossless about the raw step documents: `argv`, `cwd` and the
/// full observation stay available, while the ATIF keys give downstream
/// trainers a stable, ordered shape.
pub fn export(
    name: Option<&str>,
    dir: Option<&str>,
    format: &str,
    out: Option<&str>,
) -> Result<Value> {
    let root = match dir {
        Some(d) if !d.trim().is_empty() => PathBuf::from(d),
        _ => match name {
            Some(n) if !n.trim().is_empty() => {
                crate::util::data_dir().join("trajectories").join(n.trim())
            }
            _ => read_state()
                .and_then(|s| s["dir"].as_str().map(PathBuf::from))
                .or_else(env_dir)
                .unwrap_or_else(|| crate::util::data_dir().join("trajectories")),
        },
    };
    if !root.is_dir() {
        anyhow::bail!("trajectory directory not found: {}", root.display());
    }
    let metadata: Value = std::fs::read(root.join("metadata.json"))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_else(|| json!({"dir": root.to_string_lossy()}));
    let mut paths: Vec<PathBuf> = std::fs::read_dir(&root)?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .map(|n| n.starts_with("step-") && n.ends_with(".json"))
                .unwrap_or(false)
        })
        .collect();
    paths.sort();
    let mut steps = Vec::new();
    for path in paths {
        let step: Value = serde_json::from_slice(&std::fs::read(&path)?)
            .with_context(|| format!("parse {}", path.display()))?;
        steps.push(json!({
            "index": step["step"].clone(),
            "timestamp": step["ts"].clone(),
            "argv": step["argv"].clone(),
            "cwd": step["cwd"].clone(),
            "action": step["argv"].as_array().and_then(|a| a.first()).and_then(|v| v.as_str()).unwrap_or(""),
            "observation": step["output"].clone(),
        }));
    }
    let trajectory_id = name
        .map(str::to_string)
        .or_else(|| metadata["name"].as_str().map(str::to_string))
        .unwrap_or_else(|| {
            root.file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("trajectory")
                .to_string()
        });
    match format {
        "atif" => {
            let doc = json!({
                "schema": "cua-atif-export-v1",
                "format": "ATIF-v1.8",
                "producer": "cua",
                "trajectory_id": trajectory_id,
                "metadata": metadata,
                "steps": steps,
            });
            if let Some(out) = out {
                std::fs::write(out, serde_json::to_vec_pretty(&doc)?)
                    .with_context(|| format!("write {out}"))?;
                Ok(json!({"schema": "cua-atif-export-v1", "format": "ATIF-v1.8", "out": out, "steps": steps.len()}))
            } else {
                Ok(doc)
            }
        }
        "jsonl" | "ndjson" => {
            let mut text = String::new();
            for s in &steps {
                text.push_str(&serde_json::to_string(s)?);
                text.push('\n');
            }
            if let Some(out) = out {
                std::fs::write(out, text).with_context(|| format!("write {out}"))?;
                Ok(json!({"schema": "cua-jsonl-export-v1", "out": out, "steps": steps.len()}))
            } else {
                Ok(json!({"schema": "cua-jsonl-export-v1", "lines": text}))
            }
        }
        other => anyhow::bail!("format must be atif or jsonl, got {other:?}"),
    }
}

/// Render a compact HTML report from a trajectory. The report is read-only and
/// embeds only the exported step metadata; raw screenshots stay on disk.
pub fn report(name: Option<&str>, dir: Option<&str>, out: &str) -> Result<Value> {
    let exported = export(name, dir, "atif", None)?;
    let steps = exported["steps"].as_array().cloned().unwrap_or_default();
    let mut rows = String::new();
    let mut failed = 0usize;
    for s in &steps {
        let obs = &s["observation"];
        let ok = obs["ok"].as_bool().or_else(|| Some(obs["status"].as_str() == Some("ok"))).unwrap_or(false);
        if !ok {
            failed += 1;
        }
        let argv = s["argv"].as_array().map(|a| a.iter().filter_map(|v| v.as_str()).collect::<Vec<_>>().join(" ")).unwrap_or_default();
        let detail = obs["detail"].as_str().or_else(|| obs["error"].as_str()).unwrap_or("");
        rows.push_str(&format!(
            "<tr class=\"{}\"><td>{}</td><td><code>{}</code></td><td>{}</td><td>{}</td></tr>\n",
            if ok { "ok" } else { "bad" },
            s["index"].as_u64().unwrap_or(0),
            html_escape(&argv),
            if ok { "ok" } else { "failed" },
            html_escape(detail),
        ));
    }
    let title = exported["trajectory_id"].as_str().unwrap_or("run");
    let html = format!(
        "<!doctype html><meta charset=\"utf-8\"><title>{title}</title>\
         <style>body{{font:14px system-ui,sans-serif;margin:24px;color:#17202a}}\
         table{{border-collapse:collapse;width:100%}}th,td{{border-bottom:1px solid #e5e7eb;padding:6px 8px;text-align:left;vertical-align:top}}\
         tr.bad{{background:#fff1f2}}code{{font-family:ui-monospace,monospace;font-size:12px}}</style>\
         <h1>{title}</h1><p>steps: {steps} · failed: {failed}</p>\
         <table><thead><tr><th>#</th><th>argv</th><th>status</th><th>detail</th></tr></thead><tbody>{rows}</tbody></table>",
        title = html_escape(title),
        steps = steps.len(),
        failed = failed,
        rows = rows,
    );
    std::fs::write(out, html).with_context(|| format!("write {out}"))?;
    Ok(json!({
        "schema": "cua-run-report-v1",
        "ok": failed == 0,
        "out": out,
        "steps": steps.len(),
        "failed": failed,
    }))
}

/// Draft a reusable skill from a recorded trajectory. The commands are kept
/// verbatim; the caller reviews selectors and removes environment-specific
/// values before installing it.
pub fn skill(name: Option<&str>, dir: Option<&str>, out: &str) -> Result<Value> {
    let exported = export(name, dir, "atif", None)?;
    let steps = exported["steps"].as_array().cloned().unwrap_or_default();
    let title = exported["trajectory_id"].as_str().unwrap_or("recorded-task");
    let mut body = format!(
        "---\nname: {}\ndescription: |\n  Reusable desktop task recorded by cua. Review selectors before use.\n---\n\n# {}\n\n",
        title.replace(|c: char| !c.is_ascii_alphanumeric() && c != '-', "-"),
        title
    );
    body.push_str("Run each step with `cua`; prefer element indices only after a fresh `cua state`.\n\n");
    let mut commands = Vec::new();
    for step in &steps {
        let argv = step["argv"]
            .as_array()
            .map(|a| a.iter().filter_map(|v| v.as_str()).collect::<Vec<_>>().join(" "))
            .unwrap_or_default();
        if argv.is_empty() {
            continue;
        }
        commands.push(argv.clone());
        body.push_str(&format!("{}. `cua {}`\n", commands.len(), argv));
    }
    std::fs::write(out, body).with_context(|| format!("write {out}"))?;
    Ok(json!({
        "schema": "cua-trajectory-skill-v1",
        "ok": true,
        "out": out,
        "name": title,
        "steps": commands.len(),
    }))
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// The argv without the executable and without a leading `--flag` pair that
/// belongs to the global CLI. Used only to recognise `traj` itself.
fn command_name() -> String {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut i = 0usize;
    while i < args.len() {
        let a = &args[i];
        if a == "--brief" {
            i += 1;
            continue;
        }
        if a == "--observation-id" || a == "--revision" {
            i += 2;
            continue;
        }
        if a.starts_with("--observation-id=") || a.starts_with("--revision=") {
            i += 1;
            continue;
        }
        if a.starts_with('-') {
            i += 1;
            continue;
        }
        return a.clone();
    }
    String::new()
}

fn next_step(dir: &Path) -> u64 {
    for n in 1..=1_000_000u64 {
        if !dir.join(format!("step-{n:04}.json")).exists() {
            return n;
        }
    }
    1
}

fn redact_argv(argv: &mut [String]) {
    let mut next = false;
    for arg in argv {
        if next {
            *arg = REDACTED.to_owned();
            next = false;
            continue;
        }
        let (name, value) = arg.split_once('=').map_or((arg.as_str(), None), |(k, v)| (k, Some(v)));
        if matches!(name, "--password" | "--api-key" | "--token" | "--access-token" | "--secret") {
            if value.is_some() {
                *arg = format!("{name}={REDACTED}");
            } else {
                next = true;
            }
        }
    }
}

fn screenshot_path(v: &Value) -> Option<PathBuf> {
    let direct = v
        .get("screenshot")
        .and_then(|s| s.get("path"))
        .and_then(|p| p.as_str());
    let single = v
        .get("path")
        .and_then(|p| p.as_str())
        .filter(|_| v.get("width").is_some() && v.get("height").is_some());
    direct.or(single).map(PathBuf::from)
}

/// Called from util::print_json. Best-effort: a broken trajectory must never
/// fail the command that produced the output.
pub fn capture_output(v: &Value) {
    let dir = match read_state()
        .and_then(|s| s["dir"].as_str().map(PathBuf::from))
        .or_else(env_dir)
    {
        Some(d) => d,
        None => return,
    };
    if command_name() == "traj" {
        return;
    }
    if IN_CAPTURE.with(|c| c.get()) {
        return;
    }
    IN_CAPTURE.with(|c| c.set(true));
    let result = (|| -> Result<()> {
        std::fs::create_dir_all(&dir)?;
        let mut state = read_state().unwrap_or_else(|| json!({"dir": dir.to_string_lossy(), "redact": [], "shots": true}));
        let n = next_step(&dir);
        let step = dir.join(format!("step-{n:04}.json"));
        let mut argv: Vec<String> = std::env::args().skip(1).collect();
        redact_argv(&mut argv);
        let mut payload = json!({
            "schema": "cua-trajectory-step-v1",
            "step": n,
            "ts": now_iso(),
            "argv": argv,
            "cwd": std::env::current_dir().map(|p| p.to_string_lossy().to_string()).unwrap_or_default(),
            "output": v,
        });
        let redact: Vec<String> = state["redact"]
            .as_array()
            .map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect())
            .unwrap_or_default();
        crate::util::redact_diagnostics(&mut payload, &redact);
        let text = serde_json::to_string_pretty(&payload)?;
        std::fs::write(&step, text)?;
        if state["shots"].as_bool().unwrap_or(true) {
            if let Some(src) = screenshot_path(v) {
                if src.is_file() {
                    if let Ok(meta) = std::fs::metadata(&src) {
                        if meta.len() <= 32 * 1024 * 1024 {
                            let dst = dir.join(format!("step-{n:04}.png"));
                            let _ = std::fs::copy(&src, &dst);
                        }
                    }
                }
            }
        }
        state["steps"] = json!(n);
        state["last_step"] = json!(now_iso());
        let _ = write_state(&state);
        Ok(())
    })();
    if let Err(e) = result {
        eprintln!("cua: trajectory step not recorded: {e:#}");
    }
    IN_CAPTURE.with(|c| c.set(false));
}

#[cfg(test)]
mod tests {
    #[test]
    fn masks_separate_and_inline_secret_options() {
        let mut args = ["--token", "sensitive", "--password=sensitive", "--out", "result"].map(String::from);
        super::redact_argv(&mut args);
        assert_eq!(args, ["--token", "[redacted]", "--password=[redacted]", "--out", "result"]);
    }
}
