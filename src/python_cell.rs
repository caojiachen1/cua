// python_cell.rs — `cua python`: one Python cell against the persistent host.
//
// A cell gets a fresh Python process and namespace, plus a preinstalled `cua`
// SDK. The control host stays alive across cells, so actions inside a cell are
// local pipe calls instead of spawning cua.exe for each step.
use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use std::fs::File;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub struct Args {
    pub file: Option<String>,
    pub code: Option<String>,
    pub repl: bool,
    pub timeout_ms: u64,
    pub python: Option<String>,
    pub max_width: u32,
}

pub fn run(args: Args) -> Result<i32> {
    if args.repl {
        return run_repl(&args);
    }
    if args.file.is_some() && args.code.is_some() {
        bail!("use either a script path or -c CODE, not both");
    }
    if args.file.is_none() && args.code.is_none() {
        bail!("cua python needs a script path or -c CODE");
    }
    let host = crate::host::ensure_host().context("ensure Python control host")?;
    let python = find_python(args.python.as_deref())?;
    let sdk_dir = python_sdk_dir()?;
    let source = if let Some(path) = args.file.as_deref() {
        std::fs::read_to_string(path).with_context(|| format!("read {path}"))?
    } else {
        args.code.clone().unwrap_or_default()
    };
    let stamp = format!("{}-{}", std::process::id(), crate::util::new_state_id());
    let dir = std::env::temp_dir().join(format!("cua-python-{stamp}"));
    std::fs::create_dir_all(&dir)?;
    let script_path = dir.join("cell.py");
    let result_path = dir.join("result.json");
    std::fs::write(&script_path, source)?;
    let stdout_path = dir.join("stdout.txt");
    let stderr_path = dir.join("stderr.txt");
    let stdout = File::create(&stdout_path)?;
    let stderr = File::create(&stderr_path)?;
    let mut cmd = Command::new(&python);
    cmd.arg("-u")
        .arg("-m")
        .arg("cua.runner")
        .arg("--script")
        .arg(&script_path)
        .arg("--result")
        .arg(&result_path)
        .arg("--max-width")
        .arg(args.max_width.to_string())
        .current_dir(std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")))
        .env("CUA_HOST_PIPE", &host.pipe)
        .env("CUA_HOST_TOKEN", &host.token)
        .env("CUA_EXE", std::env::current_exe()?)
        .env("PYTHONPATH", python_path(&sdk_dir))
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::from(stdout))
        .stderr(Stdio::from(stderr));
    let started = Instant::now();
    let mut child = cmd.spawn().with_context(|| format!("spawn {}", python.display()))?;
    let timeout = Duration::from_millis(args.timeout_ms.max(1));
    let mut timed_out = false;
    let status = loop {
        match child.try_wait()? {
            Some(status) => break Some(status),
            None if started.elapsed() >= timeout => {
                timed_out = true;
                crate::win::kill_process_tree(child.id());
                let _ = child.wait();
                break None;
            }
            None => std::thread::sleep(Duration::from_millis(20)),
        }
    };
    let code = status.and_then(|s| s.code()).unwrap_or(-1);
    let runner_stdout = std::fs::read_to_string(&stdout_path).unwrap_or_default();
    let runner_stderr = std::fs::read_to_string(&stderr_path).unwrap_or_default();
    let mut result = std::fs::read(&result_path)
        .ok()
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        .unwrap_or_else(|| json!({
            "ok": false,
            "stdout": "",
            "stderr": "",
            "events": [],
            "images": [],
            "error": if timed_out { "cell timed out" } else { "Python cell produced no result" },
        }));
    if !result.is_object() {
        result = json!({"ok": false, "error": result.to_string()});
    }
    let object = result.as_object_mut().expect("object");
    object.insert("schema".into(), json!("cua-python-result-v1"));
    object.insert("status".into(), json!(if timed_out { "timeout" } else if object.get("ok").and_then(Value::as_bool).unwrap_or(false) { "ok" } else { "error" }));
    object.insert("exit_code".into(), json!(code));
    object.insert("duration_ms".into(), json!(started.elapsed().as_millis() as u64));
    object.insert("runner_stdout".into(), json!(truncate(&runner_stdout, 65536)));
    object.insert("runner_stderr".into(), json!(truncate(&runner_stderr, 65536)));
    if timed_out {
        object.insert("ok".into(), json!(false));
        object.insert("error".into(), json!(format!("cell timed out after {} ms; process tree killed", args.timeout_ms)));
    }
    let ok = object.get("status").and_then(Value::as_str) == Some("ok")
        && object.get("ok").and_then(Value::as_bool).unwrap_or(false);
    println!("{}", serde_json::to_string_pretty(&result)?);
    let _ = std::fs::remove_dir_all(&dir);
    Ok(if ok { 0 } else { 1 })
}

fn run_repl(args: &Args) -> Result<i32> {
    let host = crate::host::ensure_host().context("ensure Python control host")?;
    let python = find_python(args.python.as_deref())?;
    let sdk_dir = python_sdk_dir()?;
    let mut cmd = Command::new(&python);
    cmd.arg("-i")
        .arg("-c")
        .arg("import cua; print('cua Python REPL: `import cua` is ready; cua.observe(...) etc.')")
        .env("CUA_HOST_PIPE", &host.pipe)
        .env("CUA_HOST_TOKEN", &host.token)
        .env("CUA_EXE", std::env::current_exe()?)
        .env("PYTHONPATH", python_path(&sdk_dir));
    let status = cmd.status().context("start Python REPL")?;
    Ok(status.code().unwrap_or(1))
}

fn python_path(sdk_dir: &Path) -> String {
    let mut value = sdk_dir.to_string_lossy().to_string();
    if let Ok(existing) = std::env::var("PYTHONPATH") {
        if !existing.trim().is_empty() {
            value.push(';');
            value.push_str(&existing);
        }
    }
    value
}

fn find_python(explicit: Option<&str>) -> Result<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(p) = explicit.filter(|s| !s.trim().is_empty()) {
        candidates.push(PathBuf::from(p));
    }
    if let Ok(p) = std::env::var("CUA_PYTHON") {
        if !p.trim().is_empty() {
            candidates.push(PathBuf::from(p));
        }
    }
    let exe_dir = std::env::current_exe()?.parent().map(Path::to_path_buf).unwrap_or_default();
    candidates.push(exe_dir.join("python").join("python.exe"));
    candidates.push(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("python").join("python.exe"));
    for name in ["python.exe", "python3.exe"] {
        if let Some(path) = find_in_path(name) {
            candidates.push(path);
        }
    }
    for candidate in candidates {
        if candidate.is_file() {
            return Ok(candidate);
        }
    }
    bail!("Python not found; set CUA_PYTHON or install Python 3, or use --python")
}

fn find_in_path(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        let candidate = dir.join(name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn python_sdk_dir() -> Result<PathBuf> {
    let exe_dir = std::env::current_exe()?.parent().map(Path::to_path_buf).unwrap_or_default();
    let bundled = exe_dir.join("python");
    if bundled.join("cua").join("__init__.py").is_file() {
        return Ok(bundled);
    }
    let dev = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("python");
    if dev.join("cua").join("__init__.py").is_file() {
        return Ok(dev);
    }
    bail!("cua Python SDK not found; expected python/cua next to cua.exe or source tree")
}

fn truncate(value: &str, max: usize) -> String {
    if value.len() <= max {
        return value.to_string();
    }
    let mut out = value.chars().take(max).collect::<String>();
    out.push_str("\n...[truncated]");
    out
}
