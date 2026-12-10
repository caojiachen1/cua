// python_cell.rs — `cua python`: Python cells against a persistent session.
//
// Two layers stay alive between calls:
//   * the Rust control host (`cua host`), so actions are local pipe calls;
//   * a Python worker (`cua.worker`), so the interpreter namespace persists.
// A cell gets a fresh host connection, which is also its desktop input lease:
// closing it at cell end releases the lease and the host's pipe instance.
// `--fresh` keeps the old one-shot process semantics for isolation.
use anyhow::{anyhow, bail, Context, Result};
use serde::Deserialize;
use serde_json::{json, Value};
use std::fs::File;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, ReadFile, FILE_ATTRIBUTE_NORMAL, FILE_GENERIC_READ, FILE_GENERIC_WRITE,
    FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows::Win32::System::Pipes::PeekNamedPipe;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const DETACHED_PROCESS: u32 = 0x0000_0008;
const MAX_MESSAGE: usize = 32 * 1024 * 1024;
/// ERROR_PIPE_BUSY, both as a Win32 code and as the HRESULT the windows crate
/// surfaces through `std::io::Error::raw_os_error`.
const ERROR_PIPE_BUSY: i32 = 231;
const ERROR_PIPE_BUSY_HR: i32 = -2147024665;

fn pipe_busy(e: &std::io::Error) -> bool {
    matches!(e.raw_os_error(), Some(ERROR_PIPE_BUSY) | Some(ERROR_PIPE_BUSY_HR))
}

pub struct Args {
    pub file: Option<String>,
    pub code: Option<String>,
    pub repl: bool,
    pub fresh: bool,
    pub status: bool,
    pub reset: bool,
    pub timeout_ms: u64,
    pub python: Option<String>,
    pub max_width: u32,
}

#[derive(Clone, Debug, Deserialize)]
struct SessionInfo {
    pipe: String,
    token: String,
    pid: u32,
    #[serde(default)]
    started: String,
    #[serde(default)]
    cells: u64,
    #[serde(default)]
    idle_minutes: f64,
}

pub fn run(args: Args) -> Result<i32> {
    if args.status {
        return session_status();
    }
    if args.reset {
        return session_reset();
    }
    if args.repl {
        return run_repl(&args);
    }
    if args.fresh {
        return run_fresh(&args);
    }
    run_cell(&args)
}

// ---------------- persistent session ----------------

/// Python state is scoped like the CLI caches: `CUA_SESSION` agents do not see
/// each other's variables, and the default session keeps the historical file
/// name.
fn session_key() -> String {
    let raw = std::env::var("CUA_SESSION").unwrap_or_default();
    let cleaned: String = raw
        .trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if cleaned.is_empty() {
        "default".into()
    } else {
        cleaned
    }
}

fn session_path() -> PathBuf {
    let key = session_key();
    let name = if key == "default" {
        "python-session.json".to_string()
    } else {
        format!("python-session-{key}.json")
    };
    crate::util::data_dir().join(name)
}

fn read_session() -> Option<SessionInfo> {
    let raw = std::fs::read(session_path()).ok()?;
    serde_json::from_slice(&raw).ok()
}

/// One stable pipe name per data root: two agents on one machine share one
/// interpreter; a second data root gets its own.
fn session_pipe_name() -> String {
    let dir = format!(
        "{}|{}",
        crate::util::data_dir().to_string_lossy().to_ascii_lowercase(),
        session_key()
    );
    let mut h: u64 = 0xcbf29ce484222325;
    for b in dir.bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    format!("cua-python-session-{:x}", h)
}

fn session_token() -> String {
    let t = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("{:x}-{:x}", std::process::id(), t)
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn connect_raw(name: &str) -> std::io::Result<HANDLE> {
    let path = wide(&format!("\\\\.\\pipe\\{name}"));
    let handle = unsafe {
        CreateFileW(
            PCWSTR(path.as_ptr()),
            FILE_GENERIC_READ.0 | FILE_GENERIC_WRITE.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            None,
        )
    };
    match handle {
        Ok(h) if !h.is_invalid() => Ok(h),
        Ok(_) => Err(std::io::Error::last_os_error()),
        Err(e) => Err(std::io::Error::from(e)),
    }
}

fn connect_wait(name: &str, wait: Duration) -> Result<HANDLE> {
    let deadline = Instant::now() + wait;
    loop {
        match connect_raw(name) {
            Ok(handle) => return Ok(handle),
            Err(e) if pipe_busy(&e) => {
                if Instant::now() >= deadline {
                    bail!("cua Python session is busy (another cell is still running)");
                }
                std::thread::sleep(Duration::from_millis(40));
            }
            Err(e) => return Err(anyhow!("cannot connect to cua Python session: {e}")),
        }
    }
}

fn write_request(handle: HANDLE, request: &Value) -> Result<()> {
    crate::host::write_message(handle, &serde_json::to_vec(request)?)
        .map_err(|e| anyhow!("write to cua Python session: {e}"))
}

/// One reply, or None when the deadline passed first.
fn read_reply(handle: HANDLE, buffer: &mut [u8], wait: Duration) -> Result<Option<Vec<u8>>> {
    let deadline = Instant::now() + wait;
    loop {
        let mut available = 0u32;
        unsafe { PeekNamedPipe(handle, None, 0, None, Some(&mut available), None) }
            .map_err(|e| anyhow!("PeekNamedPipe: {e}"))?;
        if available > 0 {
            let mut read = 0u32;
            unsafe { ReadFile(handle, Some(buffer), Some(&mut read), None) }
                .map_err(|e| anyhow!("ReadFile: {e}"))?;
            if read == 0 {
                bail!("cua Python session closed the pipe");
            }
            return Ok(Some(buffer[..read as usize].to_vec()));
        }
        if Instant::now() >= deadline {
            return Ok(None);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn probe(info: &SessionInfo) -> bool {
    let handle = match connect_raw(&info.pipe) {
        Ok(handle) => handle,
        // A busy pipe still has a live owner; any other error means the
        // metadata is stale.
        Err(e) if pipe_busy(&e) => return true,
        Err(_) => return false,
    };
    let mut buffer = vec![0u8; 65536];
    let result = (|| -> Result<Value> {
        write_request(handle, &json!({"token": info.token, "op": "ping"}))?;
        let raw = read_reply(handle, &mut buffer, Duration::from_secs(2))?
            .ok_or_else(|| anyhow!("ping timed out"))?;
        Ok(serde_json::from_slice(&raw)?)
    })();
    unsafe {
        let _ = CloseHandle(handle);
    }
    result
        .map(|v| v.get("ok").and_then(Value::as_bool).unwrap_or(false))
        .unwrap_or(false)
}

fn ensure_session(python: &Path, sdk_dir: &Path, max_width: u32) -> Result<SessionInfo> {
    if let Some(info) = read_session() {
        if probe(&info) {
            return Ok(info);
        }
    }
    let pipe = session_pipe_name();
    let token = session_token();
    spawn_worker(python, sdk_dir, &pipe, &token, max_width)?;
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(5) {
        std::thread::sleep(Duration::from_millis(40));
        if let Some(info) = read_session() {
            if info.pipe == pipe && probe(&info) {
                return Ok(info);
            }
        }
    }
    bail!("cua Python session did not become ready; run `cua python --status` or `cua python --reset`")
}

fn spawn_worker(python: &Path, sdk_dir: &Path, pipe: &str, token: &str, max_width: u32) -> Result<()> {
    let mut cmd = Command::new(python);
    cmd.arg("-m")
        .arg("cua.worker")
        .arg("--pipe")
        .arg(pipe)
        .arg("--max-width")
        .arg(max_width.to_string())
        .env("PYTHONPATH", python_path(sdk_dir))
        .env("CUA_PYTHON_TOKEN", token)
        .env("CUA_PYTHON_META", session_path())
        .env("CUA_DATA_DIR", crate::util::data_dir())
        .env("CUA_EXE", std::env::current_exe()?)
        .env_remove("CUA_HOST_PIPE")
        .env_remove("CUA_HOST_TOKEN")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW | DETACHED_PROCESS);
    cmd.spawn().with_context(|| format!("spawn {}", python.display()))?;
    Ok(())
}

fn run_cell(args: &Args) -> Result<i32> {
    if args.file.is_some() && args.code.is_some() {
        bail!("use either a script path or -c CODE, not both");
    }
    let (source, filename) = match (args.file.as_deref(), args.code.as_deref()) {
        (Some(path), _) => {
            let source = std::fs::read_to_string(path).with_context(|| format!("read {path}"))?;
            let absolute = std::path::absolute(path).unwrap_or_else(|_| PathBuf::from(path));
            (source, absolute.to_string_lossy().to_string())
        }
        (_, Some(code)) => (code.to_string(), String::new()),
        _ => bail!("cua python needs a script path or -c CODE"),
    };
    crate::host::ensure_host().context("ensure Python control host")?;
    let python = find_python(args.python.as_deref())?;
    let sdk_dir = python_sdk_dir()?;
    let info = ensure_session(&python, &sdk_dir, args.max_width)?;

    let wait = Duration::from_millis(args.timeout_ms.max(1));
    let handle = match connect_wait(&info.pipe, wait) {
        Ok(handle) => handle,
        Err(e) => {
            crate::util::print_json(&json!({
                "ok": false,
                "schema": "cua-python-result-v1",
                "status": "error",
                "persistent": true,
                "error": format!("{e:#}"),
                "stdout": "",
                "stderr": "",
                "events": [],
                "images": [],
                "exit_code": 1,
                "session_pid": info.pid,
            }));
            return Ok(1);
        }
    };
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    // PIDs are reused: the session pid was alive when this cell connected, so a
    // kill at the end of the cell is only allowed for that same process
    // instance. `sandbox.rs` and `rec.rs` guard their kills the same way.
    let session_created = crate::win::process_creation_time(info.pid);
    let request = json!({
        "token": info.token,
        "op": "exec",
        "code": source,
        "filename": filename,
        "cwd": cwd.to_string_lossy(),
        "max_width": args.max_width,
        "timeout_ms": args.timeout_ms,
    });
    let mut buffer = vec![0u8; MAX_MESSAGE];
    let started = Instant::now();
    let result = (|| -> Result<Value> {
        write_request(handle, &request)?;
        let raw = read_reply(handle, &mut buffer, wait + Duration::from_millis(500))?
            .ok_or_else(|| anyhow!("cell timed out"))?;
        Ok(serde_json::from_slice(&raw)?)
    })();
    unsafe {
        let _ = CloseHandle(handle);
    }

    let mut result = match result {
        Ok(v) => v,
        Err(e) if e.to_string() == "cell timed out" => {
            // Python cannot safely interrupt an arbitrary call; kill the
            // worker and drop its metadata so the next cell is fresh. Only the
            // process that served this cell may die: a recycled pid belongs to
            // somebody else and killing its tree is not recoverable.
            let same_process = session_created.is_some()
                && crate::win::process_creation_time(info.pid) == session_created;
            let killed = if same_process {
                crate::win::kill_process_tree(info.pid)
            } else {
                0
            };
            let _ = std::fs::remove_file(session_path());
            json!({
                "ok": false,
                "stdout": "",
                "stderr": "",
                "events": [],
                "images": [],
                "error": if same_process {
                    format!(
                        "cell timed out after {} ms; the Python session was killed ({} process(es)) and the next cell starts with a fresh namespace",
                        args.timeout_ms, killed
                    )
                } else {
                    format!(
                        "cell timed out after {} ms; the session pid {} no longer names the process that served this cell, so it was left alone — run `cua python --reset` if the next cell cannot connect",
                        args.timeout_ms, info.pid
                    )
                },
            })
        }
        Err(e) => {
            // A closed pipe means the worker died mid-cell (os._exit, crash).
            // If it is somehow still alive with a broken pipe, stop it so the
            // next cell can bind the same pipe name.
            let same_process = session_created.is_some()
                && crate::win::process_creation_time(info.pid) == session_created;
            let python_like = crate::win::process_name(info.pid)
                .map(|n| n.to_ascii_lowercase().starts_with("python"))
                .unwrap_or(false);
            if same_process && python_like {
                crate::win::kill_process_tree(info.pid);
            }
            let _ = std::fs::remove_file(session_path());
            json!({
                "ok": false,
                "stdout": "",
                "stderr": "",
                "events": [],
                "images": [],
                "error": format!("cua Python session stopped: {e:#}; the next cell starts with a fresh namespace"),
            })
        }
    };
    if !result.is_object() {
        result = json!({"ok": false, "error": result.to_string()});
    }
    let object = result.as_object_mut().expect("object");
    let ok = object.get("ok").and_then(Value::as_bool).unwrap_or(false);
    let timed_out = object
        .get("error")
        .and_then(Value::as_str)
        .map(|s| s.contains("cell timed out"))
        .unwrap_or(false);
    object.insert("schema".into(), json!("cua-python-result-v1"));
    object.insert(
        "status".into(),
        json!(if timed_out { "timeout" } else if ok { "ok" } else { "error" }),
    );
    object.insert("exit_code".into(), json!(if ok { 0 } else { 1 }));
    object.insert("duration_ms".into(), json!(started.elapsed().as_millis() as u64));
    object.insert("session_pid".into(), json!(info.pid));
    crate::util::print_json(&result);
    Ok(if ok { 0 } else { 1 })
}

fn session_status() -> Result<i32> {
    let Some(info) = read_session() else {
        crate::util::print_json(&json!({
            "ok": false,
            "schema": "cua-python-session-v1",
            "persistent": true,
            "running": false,
            "error": "no Python session metadata; the next `cua python` starts one",
        }));
        return Ok(1);
    };
    let alive = probe(&info);
    crate::util::print_json(&json!({
        "ok": alive,
        "schema": "cua-python-session-v1",
        "persistent": true,
        "running": alive,
        "pipe": info.pipe,
        "pid": info.pid,
        "started": info.started,
        "cells": info.cells,
        "idle_minutes": info.idle_minutes,
    }));
    Ok(if alive { 0 } else { 1 })
}

fn stop_session(info: &SessionInfo) -> bool {
    if let Ok(handle) = connect_raw(&info.pipe) {
        let mut buffer = vec![0u8; 4096];
        let clean = (|| -> Result<bool> {
            write_request(handle, &json!({"token": info.token, "op": "shutdown"}))?;
            let _ = read_reply(handle, &mut buffer, Duration::from_secs(2));
            Ok(true)
        })()
        .unwrap_or(false);
        unsafe {
            let _ = CloseHandle(handle);
        }
        if clean {
            return true;
        }
    }
    // A cell may still be running and the pipe busy. Only kill a process that
    // still looks like a Python runtime, never a reused pid.
    let python_like = crate::win::process_name(info.pid)
        .map(|n| {
            let n = n.to_ascii_lowercase();
            n == "python.exe" || n == "python3.exe" || n == "pythonw.exe"
        })
        .unwrap_or(false);
    python_like && crate::win::kill_process_tree(info.pid) > 0
}

fn session_reset() -> Result<i32> {
    let Some(info) = read_session() else {
        crate::util::print_json(&json!({"ok": true, "stopped": false, "reason": "no session"}));
        return Ok(0);
    };
    let stopped = stop_session(&info);
    let _ = std::fs::remove_file(session_path());
    crate::util::print_json(&json!({
        "ok": true,
        "schema": "cua-python-session-v1",
        "persistent": true,
        "stopped": stopped,
        "pid": info.pid,
        "cells": info.cells,
    }));
    Ok(0)
}

// ---------------- one-shot cell (`--fresh`) ----------------

fn run_fresh(args: &Args) -> Result<i32> {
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
    object.insert("persistent".into(), json!(false));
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
    crate::util::print_json(&result);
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
    // Explicit flags are strict: a typo must fail instead of silently falling
    // through to another interpreter.
    if let Some(p) = explicit.filter(|s| !s.trim().is_empty()) {
        return crate::python_runtime::normalize(Path::new(p)).ok_or_else(|| {
            anyhow::anyhow!("--python {p} does not point to python.exe or a directory containing it")
        });
    }
    if let Ok(p) = std::env::var("CUA_PYTHON") {
        if !p.trim().is_empty() {
            return crate::python_runtime::normalize(Path::new(&p)).ok_or_else(|| {
                anyhow::anyhow!("CUA_PYTHON={p} does not point to python.exe or a directory containing it")
            });
        }
    }

    let cfg = crate::util::load_config_json();
    let mode = cfg
        .get(crate::python_runtime::MODE_KEY)
        .and_then(|v| v.as_str())
        .map(crate::python_runtime::PythonMode::from_str)
        .unwrap_or(crate::python_runtime::PythonMode::Bundled);
    let custom = cfg
        .get(crate::python_runtime::PATH_KEY)
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    let exe_dir = std::env::current_exe()?.parent().map(Path::to_path_buf).unwrap_or_default();
    let source_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("python");
    crate::python_runtime::resolve(mode, &custom, &exe_dir, Some(&source_dir))
        .map_err(|e| anyhow::anyhow!("Python runtime: {e}; open cua settings → Python to choose one"))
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
