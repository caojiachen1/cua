// bench.rs — task-level benchmark harness.
//
// A task is a directory with a task.json and three PowerShell steps: setup,
// oracle and evaluate. `cua bench run` executes them in order, turns the
// evaluator's stdout into a 0..1 reward, and writes result.json/summary.json
// with pass@k. The oracle run is the task's self-check: a task whose own
// solution cannot score 1.0 is broken, not the agent.
//
// This is deliberately file-and-process based: evaluations stay in the
// language the task already uses, and the harness does not need to be linked
// against the apps under test.
use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::io::Read;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub struct RunOptions {
    pub task: String,
    pub variant: Option<usize>,
    pub attempts: u32,
    pub oracle: bool,
    pub timeout_ms: u64,
}

struct Spec {
    name: String,
    variants: Vec<Variant>,
}

struct Variant {
    id: usize,
    setup: Option<PathBuf>,
    oracle: Option<PathBuf>,
    evaluate: Option<PathBuf>,
}

pub fn list(root: &Path) -> Result<Value> {
    let mut tasks = Vec::new();
    if root.is_dir() {
        for entry in std::fs::read_dir(root)? {
            let path = entry?.path();
            if path.is_dir() {
                if let Ok(spec) = load(&path) {
                    tasks.push(json!({
                        "name": spec.name,
                        "path": path.to_string_lossy(),
                        "variants": spec.variants.len(),
                        "oracle": spec.variants.iter().any(|v| v.oracle.is_some()),
                        "evaluate": spec.variants.iter().any(|v| v.evaluate.is_some()),
                    }));
                }
            }
        }
    }
    Ok(json!({"schema": "cua-bench-list-v1", "root": root.to_string_lossy(), "tasks": tasks}))
}

fn load(dir: &Path) -> Result<Spec> {
    let cfg_path = dir.join("task.json");
    if cfg_path.is_file() {
        let raw = std::fs::read(&cfg_path)?;
        let cfg: Value = serde_json::from_slice(&raw).context("task.json is not valid JSON")?;
        let name = cfg["name"]
            .as_str()
            .map(str::to_string)
            .unwrap_or_else(|| dir_name(dir));
        let variants = match cfg.get("variants").and_then(|v| v.as_array()) {
            Some(list) if !list.is_empty() => list
                .iter()
                .enumerate()
                .map(|(i, v)| Variant {
                    id: v["id"].as_u64().map(|n| n as usize).unwrap_or(i),
                    setup: script(dir, v.get("setup")),
                    oracle: script(dir, v.get("oracle")),
                    evaluate: script(dir, v.get("evaluate")),
                })
                .collect(),
            _ => vec![Variant {
                id: 0,
                setup: script(dir, Some(&json!("setup.ps1"))),
                oracle: script(dir, Some(&json!("oracle.ps1"))),
                evaluate: script(dir, Some(&json!("evaluate.ps1"))),
            }],
        };
        return Ok(Spec { name, variants });
    }
    Ok(Spec {
        name: dir_name(dir),
        variants: vec![Variant {
            id: 0,
            setup: existing(dir, "setup.ps1"),
            oracle: existing(dir, "oracle.ps1"),
            evaluate: existing(dir, "evaluate.ps1"),
        }],
    })
}

fn dir_name(dir: &Path) -> String {
    dir.file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "task".into())
}

fn script(dir: &Path, value: Option<&Value>) -> Option<PathBuf> {
    value
        .and_then(|v| v.as_str())
        .map(|p| dir.join(p))
        .filter(|p| p.is_file())
}

fn existing(dir: &Path, name: &str) -> Option<PathBuf> {
    let p = dir.join(name);
    p.is_file().then_some(p)
}

pub fn run(opts: &RunOptions) -> Result<Value> {
    let dir = PathBuf::from(&opts.task);
    let dir = if dir.is_dir() {
        dir
    } else {
        bail!("task directory not found: {}", opts.task)
    };
    let spec = load(&dir)?;
    let variants: Vec<&Variant> = match opts.variant {
        Some(id) => spec
            .variants
            .iter()
            .filter(|v| v.id == id)
            .collect(),
        None => spec.variants.iter().collect(),
    };
    if variants.is_empty() {
        bail!("no variant matches --variant {:?}", opts.variant);
    }
    let run_id = format!(
        "{}-{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0),
        std::process::id()
    );
    let out_root = crate::util::data_dir()
        .join("bench")
        .join("runs")
        .join(format!("{}-{}", spec.name, run_id));
    std::fs::create_dir_all(&out_root)?;

    let mut results = Vec::new();
    for variant in &variants {
        let attempt_rewards = if opts.oracle {
            let mut rewards = Vec::new();
            for attempt in 0..opts.attempts {
                let vdir = out_root.join(format!("{}_v{}{}", spec.name, variant.id, if opts.attempts > 1 { format!("_a{attempt}") } else { String::new() }));
                std::fs::create_dir_all(&vdir)?;
                let started = Instant::now();
                let env = [
                    ("CUA_BENCH_TASK", spec.name.clone()),
                    ("CUA_BENCH_VARIANT", variant.id.to_string()),
                    ("CUA_BENCH_RUN", vdir.to_string_lossy().to_string()),
                    (
                        "CUA_EXE",
                        std::env::current_exe()
                            .map(|p| p.to_string_lossy().to_string())
                            .unwrap_or_else(|_| "cua".into()),
                    ),
                ];
                let setup = run_script("setup", variant.setup.as_deref(), &env, opts.timeout_ms);
                let oracle = if setup["ok"].as_bool() == Some(true) {
                    run_script("oracle", variant.oracle.as_deref(), &env, opts.timeout_ms)
                } else {
                    json!({"ok": false, "skipped": true, "reason": "setup failed"})
                };
                let eval = if oracle["ok"].as_bool() == Some(true) {
                    run_script("evaluate", variant.evaluate.as_deref(), &env, opts.timeout_ms)
                } else {
                    json!({"ok": false, "skipped": true, "reason": "oracle failed", "reward": 0.0})
                };
                let reward = eval["reward"].as_f64().unwrap_or(0.0);
                let result = json!({
                    "task": spec.name,
                    "variant": variant.id,
                    "attempt": attempt,
                    "status": if eval["ok"].as_bool() == Some(true) { "completed" } else { "failed" },
                    "reward": reward,
                    "duration_ms": started.elapsed().as_millis() as u64,
                    "setup": setup,
                    "oracle": oracle,
                    "evaluate": eval,
                });
                std::fs::write(
                    vdir.join("result.json"),
                    serde_json::to_vec_pretty(&result).unwrap_or_default(),
                )?;
                rewards.push(reward);
                results.push(result);
            }
            rewards
        } else {
            let vdir = out_root.join(format!("{}_v{}", spec.name, variant.id));
            std::fs::create_dir_all(&vdir)?;
            results.push(json!({
                "task": spec.name,
                "variant": variant.id,
                "status": "prepared",
                "reward": Value::Null,
                "note": "run --no-oracle leaves execution to the caller; score with `cua bench score`",
                "run_dir": vdir.to_string_lossy(),
            }));
            Vec::new()
        };
        if opts.oracle {
            let _ = attempt_rewards;
        }
    }
    let rewards: Vec<f64> = results
        .iter()
        .filter_map(|r| r["reward"].as_f64())
        .collect();
    let avg = if rewards.is_empty() {
        Value::Null
    } else {
        json!(rewards.iter().sum::<f64>() / rewards.len() as f64)
    };
    let passed = rewards.iter().filter(|r| **r >= 1.0).count();
    let pass_k = if opts.attempts > 1 && !rewards.is_empty() {
        let n = rewards.len() as u64;
        let c = passed as u64;
        json!(pass_at_k(n, c, opts.attempts as u64))
    } else {
        Value::Null
    };
    let summary = json!({
        "schema": "cua-bench-summary-v1",
        "task": spec.name,
        "run_id": run_id,
        "total": results.len(),
        "passed": passed,
        "avg_reward": avg,
        "pass_at_k": pass_k,
        "targets": [{"kind": "local-desktop", "os": "windows"}],
        "results": results,
        "run_dir": out_root.to_string_lossy(),
    });
    std::fs::write(
        out_root.join("summary.json"),
        serde_json::to_vec_pretty(&summary).unwrap_or_default(),
    )?;
    // Drop the bulky per-step payload from the printed view; it stays on disk.
    let mut view = summary.clone();
    if let Some(arr) = view["results"].as_array_mut() {
        for r in arr {
            if let Some(o) = r.as_object_mut() {
                o.remove("setup");
                o.remove("oracle");
                o.remove("evaluate");
            }
        }
    }
    Ok(view)
}

fn run_script(kind: &str, script: Option<&Path>, env: &[(&str, String)], timeout_ms: u64) -> Value {
    let Some(path) = script else {
        return json!({"ok": true, "skipped": true, "detail": "no script"});
    };
    let path = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let started = Instant::now();
    let mut cmd = Command::new("pwsh");
    cmd.arg("-NoProfile")
        .arg("-NonInteractive")
        .arg("-ExecutionPolicy")
        .arg("Bypass")
        .arg("-File")
        .arg(&path)
        .current_dir(path.parent().unwrap_or(Path::new(".")))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (k, v) in env {
        cmd.env(k, v);
    }
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            return json!({"ok": false, "error": format!("spawn pwsh: {e}"), "duration_ms": started.elapsed().as_millis() as u64});
        }
    };
    // Drain both pipes while the child runs; otherwise a chatty script fills
    // the pipe buffer and deadlocks before try_wait can see it exit.
    let mut child_stdout = child.stdout.take().expect("piped stdout");
    let mut child_stderr = child.stderr.take().expect("piped stderr");
    let out_reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = child_stdout.read_to_end(&mut buf);
        buf
    });
    let err_reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = child_stderr.read_to_end(&mut buf);
        buf
    });

    let deadline = Instant::now() + Duration::from_millis(timeout_ms.max(1));
    let mut timed_out = false;
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break Some(s),
            Ok(None) => {
                if Instant::now() >= deadline {
                    timed_out = true;
                    crate::win::kill_process_tree(child.id());
                    let _ = child.kill();
                    break child.wait().ok();
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(_) => {
                crate::win::kill_process_tree(child.id());
                let _ = child.kill();
                break child.wait().ok();
            }
        }
    };

    let stdout = String::from_utf8_lossy(&out_reader.join().unwrap_or_default()).to_string();
    let stderr = String::from_utf8_lossy(&err_reader.join().unwrap_or_default()).to_string();
    let code = if timed_out {
        -1
    } else {
        status.and_then(|s| s.code()).unwrap_or(1)
    };
    let reward = if kind == "evaluate" {
        parse_reward(&stdout, code)
    } else {
        None
    };
    let mut v = json!({
        "ok": code == 0 && !timed_out,
        "script": path.to_string_lossy(),
        "code": code,
        "timed_out": timed_out,
        "timeout_ms": timeout_ms,
        "duration_ms": started.elapsed().as_millis() as u64,
        "stdout": truncate(&stdout, 4000),
        "stderr": truncate(&stderr, 2000),
    });
    if timed_out {
        v["error"] = json!(format!("script exceeded timeout_ms={timeout_ms} and was killed"));
    }
    if let Some(r) = reward {
        v["reward"] = json!(r);
    }
    v
}

fn parse_reward(stdout: &str, code: i32) -> Option<f64> {
    for line in stdout.lines().rev() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if let Ok(v) = serde_json::from_str::<Value>(line) {
            if let Some(r) = v.get("reward").and_then(|x| x.as_f64()) {
                return Some(r.clamp(0.0, 1.0));
            }
            if let Some(r) = v.as_f64() {
                return Some(r.clamp(0.0, 1.0));
            }
        }
        if let Ok(r) = line.parse::<f64>() {
            return Some(r.clamp(0.0, 1.0));
        }
        break;
    }
    Some(if code == 0 { 1.0 } else { 0.0 })
}

fn truncate(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    let mut end = max;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &s[..end])
}

fn pass_at_k(n: u64, c: u64, k: u64) -> f64 {
    if n == 0 {
        return 0.0;
    }
    if n.saturating_sub(c) < k {
        return 1.0;
    }
    let mut prod = 1.0f64;
    for i in 0..k {
        prod *= (n.saturating_sub(c).saturating_sub(i)) as f64 / (n.saturating_sub(i)) as f64;
    }
    1.0 - prod
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reward_prefers_last_json_line() {
        assert_eq!(parse_reward("noise\n{\"reward\": 0.25}\n", 0), Some(0.25));
        assert_eq!(parse_reward("0.5\n", 0), Some(0.5));
        assert_eq!(parse_reward("", 0), Some(1.0));
        assert_eq!(parse_reward("boom", 1), Some(0.0));
    }

    #[test]
    fn pass_at_k_is_one_when_any_attempt_passes() {
        assert_eq!(pass_at_k(5, 1, 5), 1.0);
        assert!((pass_at_k(10, 0, 3) - 0.0).abs() < 1e-9);
        assert!(pass_at_k(10, 1, 1) > 0.09 && pass_at_k(10, 1, 1) < 0.11);
    }

    #[test]
    fn task_json_variants_use_per_variant_scripts() {
        let dir = std::env::temp_dir().join(format!("cua-bench-load-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.ps1"), "").unwrap();
        std::fs::write(
            dir.join("task.json"),
            r#"{"name":"t","variants":[{"id":7,"setup":"a.ps1"}]}"#,
        )
        .unwrap();
        let spec = load(&dir).unwrap();
        assert_eq!(spec.name, "t");
        assert_eq!(spec.variants.len(), 1);
        assert_eq!(spec.variants[0].id, 7);
        assert!(spec.variants[0].setup.is_some());
        assert!(spec.variants[0].evaluate.is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn script_timeout_kills_the_process() {
        let dir = std::env::temp_dir().join(format!("cua-bench-timeout-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("slow.ps1");
        std::fs::write(&script, "Start-Sleep -Seconds 30\n").unwrap();
        let started = Instant::now();
        let v = run_script("setup", Some(&script), &[], 300);
        assert_eq!(v["timed_out"], true, "{v}");
        assert_eq!(v["ok"], false, "{v}");
        assert_eq!(v["code"], -1, "{v}");
        assert!(started.elapsed() < Duration::from_secs(10), "{v}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
