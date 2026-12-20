// cli_host.rs — optional resident executor for the ordinary `cua` CLI.
//
// The CLI still owns its public argument surface and all one-shot behavior.
// When a resident host is explicitly started with `cua daemon start`, normal
// commands are forwarded to that process instead of paying cold-start/UIA
// initialization again. If the host is absent or unreachable, callers fall
// back to the normal in-process dispatch path.
//
// A request is a single UTF-8 JSON line on a byte-mode named pipe. The host
// captures the command's stdout/stderr around dispatch, so callers see the
// same text and exit code they would get from a one-shot invocation.

use anyhow::{bail, Context, Result};
use clap::Subcommand;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use crate::spawn;

const PIPE_ACCESS_DUPLEX: u32 = 0x0000_0003;
const PIPE_TYPE_BYTE: u32 = 0x0000_0000;
const PIPE_READMODE_BYTE: u32 = 0x0000_0000;
const PIPE_WAIT: u32 = 0x0000_0000;
const ERROR_PIPE_CONNECTED: u32 = 535;
const STD_OUTPUT_HANDLE: u32 = 0xFFFF_FFF5;
const STD_ERROR_HANDLE: u32 = 0xFFFF_FFF4;
const MAX_LINE: usize = 64 * 1024 * 1024;
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

#[link(name = "kernel32")]
extern "system" {
    fn CreateNamedPipeW(
        lpname: *const u16,
        dwopenmode: u32,
        dwpipemode: u32,
        nmaxinstances: u32,
        noutbuffersize: u32,
        ninbuffersize: u32,
        ndefaulttimeout: u32,
        lpsecurityattributes: *mut std::ffi::c_void,
    ) -> isize;
    fn ConnectNamedPipe(hnamedpipe: isize, lpoverlapped: *mut std::ffi::c_void) -> i32;
    fn DisconnectNamedPipe(hnamedpipe: isize) -> i32;
    fn ReadFile(
        hfile: isize,
        lpbuffer: *mut std::ffi::c_void,
        nnumberofbytestoread: u32,
        lpnumberofbytesread: *mut u32,
        lpoverlapped: *mut std::ffi::c_void,
    ) -> i32;
    fn WriteFile(
        hfile: isize,
        lpbuffer: *const std::ffi::c_void,
        nnumberofbytestowrite: u32,
        lpnumberofbyteswritten: *mut u32,
        lpoverlapped: *mut std::ffi::c_void,
    ) -> i32;
    fn FlushFileBuffers(hfile: isize) -> i32;
    fn CloseHandle(hobject: isize) -> i32;
    fn GetLastError() -> u32;
    fn GetStdHandle(nstdhandle: u32) -> isize;
    fn SetStdHandle(nstdhandle: u32, hhandle: isize) -> i32;
}

#[derive(Subcommand, Debug)]
pub(crate) enum DaemonOp {
    /// Start the resident CLI executor in the background and return.
    Start,
    /// Run the resident CLI executor in this terminal (blocking).
    Serve {
        /// Explicit pipe name (defaults to one derived from the PID).
        #[arg(long)]
        pipe: Option<String>,
        /// Explicit token (defaults to one generated at startup).
        #[arg(long)]
        token: Option<String>,
    },
    /// Print resident CLI host status.
    Status,
    /// Ask the resident CLI host to exit.
    Stop,
    /// Restart the resident CLI host elevated through the UAC consent prompt.
    Elevate,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct HostInfo {
    schema: String,
    pipe: String,
    token: String,
    pid: u32,
    started: String,
}

fn metadata_path() -> PathBuf {
    crate::util::ensure_data_dir().join("cli-host.json")
}

fn read_info() -> Option<HostInfo> {
    let raw = std::fs::read(metadata_path()).ok()?;
    serde_json::from_slice(&raw).ok()
}

/// PID of the live resident executor, if one is advertised. Used by diagnostics
/// that must report the integrity of the process that actually performs actions.
pub(crate) fn resident_pid() -> Option<u32> {
    read_info().and_then(|i| pid_alive(i.pid).then_some(i.pid))
}

fn write_info(info: &HostInfo) -> Result<()> {
    let path = metadata_path();
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(info)?)?;
    std::fs::rename(&tmp, &path)?;
    Ok(())
}

fn clear_info() {
    let _ = std::fs::remove_file(metadata_path());
}

/// Remove metadata only when it still describes this host. A newer host can
/// win the startup race just as the old one is shutting down; the old host must
/// not erase the new host's advertisement.
fn clear_info_owned_by(pid: u32) {
    if let Some(info) = read_info() {
        if info.pid == pid {
            clear_info();
        }
    }
}

pub(crate) fn pid_alive(pid: u32) -> bool {
    use windows::Win32::Foundation::{CloseHandle, ERROR_ACCESS_DENIED, STILL_ACTIVE};
    use windows::Win32::System::Threading::{
        GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    unsafe {
        let h = match OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) {
            Ok(h) => h,
            // Access denied means the process exists but lives at a higher
            // integrity level (the elevated executor). Reading that as "dead"
            // would clear its advertisement and spawn a second, unelevated host
            // that answers later commands with less privilege than requested.
            Err(e) if e.code() == ERROR_ACCESS_DENIED.to_hresult() => return true,
            Err(_) => return false,
        };
        let mut code = 0u32;
        let ok = GetExitCodeProcess(h, &mut code).is_ok();
        let _ = CloseHandle(h);
        ok && code == STILL_ACTIVE.0 as u32
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn new_token() -> String {
    format!(
        "{:x}-{:x}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    )
}

fn new_pipe_name() -> String {
    format!("cua-cli-host-{}", std::process::id())
}

fn pipe_path(name: &str) -> String {
    format!(r"\\.\pipe\{name}")
}

fn read_line(handle: isize) -> Result<Option<Vec<u8>>> {
    let mut data = Vec::new();
    loop {
        let mut chunk = [0u8; 64 * 1024];
        let mut read = 0u32;
        let ok = unsafe {
            ReadFile(
                handle,
                chunk.as_mut_ptr() as *mut std::ffi::c_void,
                chunk.len() as u32,
                &mut read,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            let err = unsafe { GetLastError() };
            if err == 109 {
                return Ok(None);
            }
            bail!("ReadFile failed (win32 error {err})");
        }
        if read == 0 {
            return Ok(None);
        }
        data.extend_from_slice(&chunk[..read as usize]);
        if let Some(pos) = data.iter().position(|b| *b == b'\n') {
            data.truncate(pos);
            return Ok(Some(data));
        }
        if data.len() > MAX_LINE {
            bail!("request line exceeds {MAX_LINE} bytes");
        }
    }
}

fn write_bytes(handle: isize, bytes: &[u8]) -> Result<()> {
    let mut offset = 0usize;
    while offset < bytes.len() {
        let mut written = 0u32;
        let ok = unsafe {
            WriteFile(
                handle,
                bytes[offset..].as_ptr() as *const std::ffi::c_void,
                (bytes.len() - offset) as u32,
                &mut written,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 || written == 0 {
            bail!("WriteFile failed (win32 error {})", unsafe { GetLastError() });
        }
        offset += written as usize;
    }
    let _ = unsafe { FlushFileBuffers(handle) };
    Ok(())
}

fn write_line(handle: isize, bytes: &[u8]) -> Result<()> {
    write_bytes(handle, bytes)?;
    write_bytes(handle, b"\n")
}

fn create_pipe(name: &str) -> Result<isize> {
    let path = wide(&pipe_path(name));
    let handle = unsafe {
        CreateNamedPipeW(
            path.as_ptr(),
            PIPE_ACCESS_DUPLEX,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT,
            1,
            64 * 1024,
            64 * 1024,
            0,
            std::ptr::null_mut(),
        )
    };
    if handle == -1 || handle == 0 {
        bail!("CreateNamedPipeW failed (win32 error {})", unsafe { GetLastError() });
    }
    Ok(handle)
}

fn close_pipe(handle: isize) {
    if handle != -1 && handle != 0 {
        let _ = unsafe { CloseHandle(handle) };
    }
}

fn open_pipe(info: &HostInfo) -> Result<File> {
    let path = pipe_path(&info.pipe);
    OpenOptions::new()
        .read(true)
        .write(true)
        .open(&path)
        .with_context(|| format!("open resident pipe {path}"))
}

fn exchange(file: File, request: &Value) -> Result<Value> {
    let mut file = file;
    let body = serde_json::to_vec(request)?;
    file.write_all(&body)?;
    file.write_all(b"\n")?;
    file.flush()?;
    let mut reader = BufReader::new(file);
    let mut line = String::new();
    if reader.read_line(&mut line)? == 0 {
        bail!("resident host closed the pipe without a response");
    }
    let response: Value = serde_json::from_str(line.trim_end())?;
    Ok(response)
}

fn send_request(info: &HostInfo, request: &Value) -> Result<Value> {
    exchange(open_pipe(info)?, request)
}

fn request_timeout(info: &HostInfo, request: &Value, timeout: Duration) -> Result<Value> {
    let deadline = Instant::now() + timeout;
    loop {
        match send_request(info, request) {
            Ok(v) => return Ok(v),
            Err(e) => {
                if Instant::now() >= deadline {
                    return Err(e);
                }
            }
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

fn env_snapshot() -> HashMap<String, String> {
    std::env::vars()
        .filter(|(key, _)| key.starts_with("CUA_"))
        .collect()
}

fn apply_env(snapshot: &HashMap<String, String>) -> Vec<(String, Option<String>)> {
    let old: Vec<(String, Option<String>)> = std::env::vars()
        .filter(|(key, _)| key.starts_with("CUA_"))
        .map(|(key, value)| (key, Some(value)))
        .collect();
    for (key, _) in &old {
        std::env::remove_var(key);
    }
    for (key, value) in snapshot {
        std::env::set_var(key, value);
    }
    std::env::set_var("CUA_CLI_HOST_ACTIVE", "1");
    old
}

fn restore_env(old: &[(String, Option<String>)]) {
    for (key, value) in old {
        match value {
            Some(value) => std::env::set_var(key, value),
            None => std::env::remove_var(key),
        }
    }
    std::env::remove_var("CUA_CLI_HOST_ACTIVE");
}

fn set_std_handles(out: &File, err: &File) -> (isize, isize) {
    let old_out = unsafe { GetStdHandle(STD_OUTPUT_HANDLE) };
    let old_err = unsafe { GetStdHandle(STD_ERROR_HANDLE) };
    unsafe {
        SetStdHandle(STD_OUTPUT_HANDLE, out.as_raw_handle() as isize);
        SetStdHandle(STD_ERROR_HANDLE, err.as_raw_handle() as isize);
    }
    (old_out, old_err)
}

fn restore_std_handles(old_out: isize, old_err: isize) {
    let _ = std::io::stdout().flush();
    let _ = std::io::stderr().flush();
    unsafe {
        SetStdHandle(STD_OUTPUT_HANDLE, old_out);
        SetStdHandle(STD_ERROR_HANDLE, old_err);
    }
}

fn run_captured(
    argv: &[String],
    cwd: Option<&str>,
    env: &HashMap<String, String>,
) -> Result<Value> {
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let out_path = std::env::temp_dir().join(format!(
        "cua-cli-host-{}-{stamp}-{seq}.out",
        std::process::id()
    ));
    let err_path = std::env::temp_dir().join(format!(
        "cua-cli-host-{}-{stamp}-{seq}.err",
        std::process::id()
    ));
    let out_file = File::create(&out_path)?;
    let err_file = File::create(&err_path)?;

    let old_cwd = std::env::current_dir().ok();
    if let Some(cwd) = cwd {
        std::env::set_current_dir(Path::new(cwd))
            .with_context(|| format!("set current directory to {cwd}"))?;
    }
    let old_env = apply_env(env);
    let (old_out, old_err) = set_std_handles(&out_file, &err_file);

    let code = match std::thread::Builder::new()
        .name("cua-daemon-dispatch".into())
        .stack_size(16 * 1024 * 1024)
        .spawn({
            let argv = argv.to_vec();
            move || {
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    crate::run_cli_argv(&argv)
                }))
            }
        }) {
        Ok(worker) => match worker.join() {
            Ok(Ok(code)) => code,
            Ok(Err(_)) | Err(_) => {
                eprintln!("cua resident host: command panicked");
                101
            }
        },
        Err(e) => {
            eprintln!("cua resident host: command worker failed to start: {e}");
            101
        }
    };

    restore_std_handles(old_out, old_err);
    drop(out_file);
    drop(err_file);
    restore_env(&old_env);
    if let Some(old) = old_cwd {
        let _ = std::env::set_current_dir(old);
    }

    let stdout = std::fs::read(&out_path)
        .map(|b| String::from_utf8_lossy(&b).to_string())
        .unwrap_or_else(|e| format!("resident host could not read captured stdout: {e}"));
    let stderr = std::fs::read(&err_path)
        .map(|b| String::from_utf8_lossy(&b).to_string())
        .unwrap_or_else(|e| format!("resident host could not read captured stderr: {e}"));
    let _ = std::fs::remove_file(&out_path);
    let _ = std::fs::remove_file(&err_path);

    Ok(json!({
        "ok": true,
        "exit": code,
        "stdout": stdout,
        "stderr": stderr,
    }))
}

fn serve(pipe: Option<String>, token: Option<String>) -> Result<i32> {
    let pipe = pipe
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(new_pipe_name);
    let token = token
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(new_token);
    if let Some(old) = read_info() {
        if pid_alive(old.pid) && old.pid != std::process::id() {
            bail!("resident CLI host already running (pid {})", old.pid);
        }
    }
    let handle = create_pipe(&pipe)?;
    let info = HostInfo {
        schema: "cua-cli-host-v1".into(),
        pipe: pipe.clone(),
        token: token.clone(),
        pid: std::process::id(),
        started: crate::util::now_iso(),
    };
    write_info(&info)?;
    println!("{}", serde_json::to_string(&json!({
        "schema": "cua-cli-host-v1",
        "listening": true,
        "pid": info.pid,
        "pipe": info.pipe,
    }))?);
    let _ = std::io::stdout().flush();

    let mut stopping = false;
    loop {
        let connected = unsafe { ConnectNamedPipe(handle, std::ptr::null_mut()) };
        if connected == 0 {
            let err = unsafe { GetLastError() };
            if err != ERROR_PIPE_CONNECTED {
                eprintln!("cua resident host: ConnectNamedPipe failed (win32 error {err})");
                break;
            }
        }
        let request_bytes = match read_line(handle) {
            Ok(Some(bytes)) => bytes,
            Ok(None) => {
                let _ = unsafe { DisconnectNamedPipe(handle) };
                continue;
            }
            Err(e) => {
                eprintln!("cua resident host: {e:#}");
                let _ = unsafe { DisconnectNamedPipe(handle) };
                continue;
            }
        };
        let request: Value = match serde_json::from_slice(&request_bytes) {
            Ok(v) => v,
            Err(e) => {
                let _ = write_line(handle, serde_json::to_string(&json!({
                    "ok": false,
                    "error": format!("bad JSON: {e}"),
                }))?.as_bytes());
                let _ = unsafe { DisconnectNamedPipe(handle) };
                continue;
            }
        };
        let authorized = request.get("token").and_then(Value::as_str) == Some(token.as_str());
        let kind = request.get("kind").and_then(Value::as_str).unwrap_or("");
        let stop = authorized && kind == "stop";
        let response = if !authorized {
            json!({"ok": false, "error": "unauthorized"})
        } else {
            match kind {
                "ping" => json!({
                    "ok": true,
                    "schema": "cua-cli-host-v1",
                    "pid": std::process::id(),
                    "version": env!("CARGO_PKG_VERSION"),
                }),
                "stop" => json!({"ok": true, "stopping": true}),
                "run" => {
                    let argv: Vec<String> = request
                        .get("argv")
                        .and_then(Value::as_array)
                        .map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
                        .unwrap_or_default();
                    if argv.is_empty() {
                        json!({"ok": false, "exit": 2, "error": "empty argv"})
                    } else {
                        let cwd = request.get("cwd").and_then(Value::as_str);
                        let env: HashMap<String, String> = request
                            .get("env")
                            .and_then(Value::as_object)
                            .map(|m| {
                                m.iter()
                                    .filter_map(|(k, v)| {
                                        v.as_str().map(|s| (k.clone(), s.to_string()))
                                    })
                                    .collect()
                            })
                            .unwrap_or_default();
                        match run_captured(&argv, cwd, &env) {
                            Ok(v) => v,
                            Err(e) => json!({"ok": false, "exit": 1, "error": format!("{e:#}")}),
                        }
                    }
                }
                _ => json!({"ok": false, "error": format!("unknown request kind: {kind}")}),
            }
        };
        if let Err(e) = write_line(handle, serde_json::to_string(&response)?.as_bytes()) {
            eprintln!("cua resident host: response write failed: {e:#}");
        }
        let _ = unsafe { DisconnectNamedPipe(handle) };
        if stop {
            stopping = true;
            break;
        }
    }
    close_pipe(handle);
    clear_info_owned_by(std::process::id());
    Ok(if stopping { 0 } else { 1 })
}

fn spawn_serve(exe: &Path, flags: u32) -> Result<u32> {
    // The resident host serves the whole session; if it inherited the caller's
    // stdout pipe the caller would never see EOF. `spawn::detached` clears the
    // inherit bit for the duration of the spawn.
    let mut cmd = Command::new(exe);
    cmd.args(["daemon", "serve"]);
    spawn::detached(&mut cmd, flags).context("spawn resident CLI host")
}

fn start() -> Result<i32> {
    if let Some(info) = read_info() {
        if pid_alive(info.pid) {
            crate::util::print_json(&json!({
                "schema": "cua-cli-host-v1",
                "running": true,
                "pid": info.pid,
                "pipe": info.pipe,
            }));
            return Ok(0);
        }
        clear_info_owned_by(info.pid);
    }
    let exe = std::env::current_exe()?;
    let _pid = match spawn_serve(&exe, CREATE_NO_WINDOW | CREATE_BREAKAWAY_FROM_JOB) {
        Ok(pid) => pid,
        Err(_) => spawn_serve(&exe, CREATE_NO_WINDOW)?,
    };
    for _ in 0..40 {
        std::thread::sleep(Duration::from_millis(50));
        if let Some(info) = read_info() {
            if pid_alive(info.pid) {
                crate::util::print_json(&json!({
                    "schema": "cua-cli-host-v1",
                    "running": true,
                    "pid": info.pid,
                    "pipe": info.pipe,
                }));
                return Ok(0);
            }
        }
    }
    bail!("resident CLI host did not start")
}

fn status() -> Result<i32> {
    let info = read_info();
    let running = info.as_ref().map(|i| pid_alive(i.pid)).unwrap_or(false);
    crate::util::print_json(&json!({
        "schema": "cua-cli-host-v1",
        "running": running,
        "pid": info.as_ref().map(|i| i.pid),
        "pipe": info.as_ref().map(|i| i.pipe.clone()),
        "started": info.as_ref().map(|i| i.started.clone()),
        "elevated": info
            .as_ref()
            .filter(|i| running)
            .map(|i| crate::perm::process(i.pid)["elevated"].clone())
            .unwrap_or(Value::Null),
        "version": env!("CARGO_PKG_VERSION"),
        "skills": crate::skills::status(),
    }));
    Ok(if running { 0 } else { 1 })
}

fn stop() -> Result<i32> {
    let Some(info) = read_info() else {
        crate::util::print_json(&json!({
            "schema": "cua-cli-host-v1",
            "running": false,
        }));
        return Ok(0);
    };
    if !pid_alive(info.pid) {
        clear_info_owned_by(info.pid);
        crate::util::print_json(&json!({
            "schema": "cua-cli-host-v1",
            "running": false,
            "pid": info.pid,
        }));
        return Ok(0);
    }
    let request = json!({"kind": "stop", "token": info.token});
    let response = request_timeout(&info, &request, Duration::from_secs(10))?;
    clear_info_owned_by(info.pid);
    crate::util::print_json(&response);
    if response.get("ok").and_then(Value::as_bool) == Some(true) {
        Ok(0)
    } else {
        Ok(1)
    }
}

/// Stop the current unelevated host, then re-launch the same executable with
/// `daemon serve` through ShellExecuteExW("runas"). The new host advertises its
/// own pipe/token in cli-host.json; the next ordinary command reconnects to it,
/// so no caller-side session state needs migrating. The browser bridge is a
/// separate process and keeps running at its own integrity level.
fn elevate() -> Result<i32> {
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_CANCELLED};
    use windows::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW};
    use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;

    if let Some(info) = read_info() {
        if pid_alive(info.pid)
            && crate::perm::process(info.pid)["elevated"].as_bool() == Some(true)
        {
            crate::util::print_json(&json!({
                "schema": "cua-cli-host-v1",
                "elevated": true,
                "running": true,
                "pid": info.pid,
                "detail": "the resident executor is already elevated",
            }));
            return Ok(0);
        }
    }
    if let Some(info) = read_info() {
        if pid_alive(info.pid) {
            // Best-effort stop; a host that ignores the request is replaced below.
            let _ = request_timeout(&info, &json!({"kind": "stop", "token": info.token}), Duration::from_secs(5));
            clear_info_owned_by(info.pid);
            for _ in 0..100 {
                if !pid_alive(info.pid) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        } else {
            clear_info_owned_by(info.pid);
        }
    }

    let exe = std::env::current_exe()?;
    let verb = wide("runas");
    let file: Vec<u16> = exe.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    let params = wide("daemon serve");
    let dir: Vec<u16> = std::env::current_dir()?.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    let mut sei = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS,
        lpVerb: PCWSTR(verb.as_ptr()),
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: PCWSTR(params.as_ptr()),
        lpDirectory: PCWSTR(dir.as_ptr()),
        nShow: SW_HIDE.0,
        ..Default::default()
    };
    let spawned = unsafe { ShellExecuteExW(&mut sei) };
    if let Err(e) = spawned {
        let cancelled = e.code().0 as u32 == 0x8007_04C7
            || unsafe { GetLastError() } == ERROR_CANCELLED;
        crate::util::print_json(&json!({
            "schema": "cua-cli-host-v1",
            "ok": false,
            "elevated": false,
            "code": if cancelled { "uac_cancelled" } else { "uac_failed" },
            "detail": if cancelled {
                "elevation was cancelled at the UAC prompt".to_string()
            } else {
                format!("could not start the elevated executor: {e}")
            },
            "suggestion": "the agent must not click the UAC dialog; the user confirms it on the secure desktop",
        }));
        return Ok(2);
    }
    unsafe {
        if !sei.hProcess.is_invalid() {
            let _ = CloseHandle(sei.hProcess);
        }
    }

    for _ in 0..300 {
        std::thread::sleep(Duration::from_millis(100));
        if let Some(info) = read_info() {
            if pid_alive(info.pid) && crate::perm::process(info.pid)["elevated"].as_bool() == Some(true) {
                crate::util::print_json(&json!({
                    "schema": "cua-cli-host-v1",
                    "ok": true,
                    "elevated": true,
                    "pid": info.pid,
                    "pipe": info.pipe,
                    "detail": "resident executor restarted elevated; the next command reconnects",
                    "browser_bridge": "separate process, unchanged",
                }));
                return Ok(0);
            }
        }
    }
    crate::util::print_json(&json!({
        "schema": "cua-cli-host-v1",
        "ok": false,
        "elevated": false,
        "code": "elevate_timeout",
        "detail": "the elevated executor did not advertise a pipe in 30s",
        "suggestion": "check that UAC was approved; then run `cua daemon status`",
    }));
    Ok(1)
}

pub(crate) fn stop_quiet() -> Result<()> {
    if let Some(info) = read_info() {
        if pid_alive(info.pid) {
            let _ = request_timeout(&info, &json!({"kind": "stop", "token": info.token}), Duration::from_secs(10));
            clear_info_owned_by(info.pid);
            // Renaming a running exe fails with a sharing violation; wait for the
            // old resident executor to actually exit before the caller replaces it.
            for _ in 0..100 {
                if !pid_alive(info.pid) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    }
    Ok(())
}

pub(crate) fn dispatch(op: DaemonOp) -> Result<i32> {
    match op {
        DaemonOp::Start => start(),
        DaemonOp::Serve { pipe, token } => serve(pipe, token),
        DaemonOp::Status => status(),
        DaemonOp::Stop => stop(),
        DaemonOp::Elevate => elevate(),
    }
}

pub(crate) fn should_proxy(cmd: &crate::Cmd) -> bool {
    if std::env::var("CUA_CLI_HOST_ACTIVE").ok().as_deref() == Some("1") {
        return false;
    }
    !matches!(
        cmd,
        crate::Cmd::Daemon { .. }
            | crate::Cmd::Preview { .. }
            | crate::Cmd::Host { .. }
            | crate::Cmd::Session { .. }
            | crate::Cmd::Viewer { .. }
            | crate::Cmd::Settings
            | crate::Cmd::Agent { .. }
            | crate::Cmd::SelfUpdate { .. }
            | crate::Cmd::Doctor { .. }
            | crate::Cmd::Msaa { .. }
            | crate::Cmd::Mcp { .. }
            | crate::Cmd::Bench { .. }
            | crate::Cmd::Verify { .. }
            | crate::Cmd::Settle { .. }
            | crate::Cmd::Traj { .. }
            | crate::Cmd::Schema { .. }
            | crate::Cmd::Stream { .. }
            | crate::Cmd::FormPlan { .. }
            | crate::Cmd::Skill { .. }
            | crate::Cmd::Perm { .. }
            | crate::Cmd::Browser { .. }
            | crate::Cmd::Perception { op: crate::PerceptionOp::Serve { .. } }
            | crate::Cmd::Sandbox { op: crate::SandboxOp::Keepalive }
            | crate::Cmd::Rec { op: crate::RecOp::Capture { .. } }
            | crate::Cmd::Python { repl: true, .. }
    )
}

pub(crate) fn forward(argv: &[String]) -> Option<i32> {
    if std::env::var("CUA_CLI_HOST_ACTIVE").ok().as_deref() == Some("1") {
        return None;
    }
    let info = read_info()?;
    if !pid_alive(info.pid) {
        // Only erase the advertisement this pid owns: a newer host may have
        // replaced it while this command was starting.
        clear_info_owned_by(info.pid);
        return None;
    }
    let request = json!({
        "kind": "run",
        "token": info.token,
        "argv": argv,
        "cwd": std::env::current_dir().ok().map(|p| p.to_string_lossy().to_string()),
        "env": env_snapshot(),
    });
    let file = match open_pipe(&info) {
        Ok(file) => file,
        Err(_) => return None,
    };
    let response = match exchange(file, &request) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("cua: resident host request failed after dispatch ({e:#})");
            return Some(1);
        }
    };
    if let Some(stdout) = response.get("stdout").and_then(Value::as_str) {
        let _ = std::io::stdout().write_all(stdout.as_bytes());
        let _ = std::io::stdout().flush();
    }
    if let Some(stderr) = response.get("stderr").and_then(Value::as_str) {
        let _ = std::io::stderr().write_all(stderr.as_bytes());
        let _ = std::io::stderr().flush();
    }
    if let Some(error) = response.get("error").and_then(Value::as_str) {
        eprintln!("cua: {error}");
    }
    let code = response
        .get("exit")
        .and_then(Value::as_i64)
        .unwrap_or(if response.get("ok").and_then(Value::as_bool) == Some(true) {
            0
        } else {
            1
        });
    Some(code as i32)
}
