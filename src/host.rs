// host.rs — persistent control host for the Python cell runtime.
//
// The Python SDK talks to one long-lived process over a named pipe, so a cell
// can issue many observe/action calls without paying cua.exe startup costs per
// action. The host owns the last UIA observation per window, writes images to
// disk, and reuses cua's existing shot_id/observation safety rules.
use anyhow::{anyhow, bail, Context, Result};
use clap::Subcommand;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED, HANDLE, HWND,
    INVALID_HANDLE_VALUE,
};
use windows::Win32::Storage::FileSystem::{
    FlushFileBuffers, ReadFile, WriteFile, PIPE_ACCESS_DUPLEX,
};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PeekNamedPipe, WaitNamedPipeW,
    PIPE_READMODE_MESSAGE, PIPE_TYPE_MESSAGE, PIPE_WAIT,
};
use windows::Win32::System::Threading::{
    CreateProcessW, CREATE_NEW_PROCESS_GROUP, DETACHED_PROCESS, PROCESS_INFORMATION,
    STARTF_USESTDHANDLES, STARTUPINFOW,
};

const MAX_MESSAGE: usize = 32 * 1024 * 1024;
const MAX_OBSERVATIONS: usize = 64;

#[derive(Subcommand)]
pub enum HostOp {
    /// Start the persistent Python control host (usually auto-started by `cua python`).
    Serve {
        #[arg(long)]
        pipe: Option<String>,
        #[arg(long)]
        token: Option<String>,
    },
    /// Ping the current host.
    Status,
    /// Stop the current host.
    Stop,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HostInfo {
    pub pipe: String,
    pub token: String,
    pub pid: u32,
    pub started: String,
}

pub fn metadata_path() -> PathBuf {
    crate::util::ensure_data_dir().join("python-host.json")
}

pub fn read_info() -> Option<HostInfo> {
    let raw = std::fs::read(metadata_path()).ok()?;
    serde_json::from_slice(&raw).ok()
}

fn write_info(info: &HostInfo) -> Result<()> {
    let path = metadata_path();
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(info)?)?;
    std::fs::rename(&tmp, &path)?;
    Ok(())
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn new_token() -> String {
    let t = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("{:x}-{:x}", std::process::id(), t)
}

fn new_pipe_name() -> String {
    format!("cua-python-host-{}", std::process::id())
}

/// Read one message from a message-mode pipe. Returns 0 on client disconnect.
fn read_message(handle: HANDLE, buffer: &mut [u8]) -> Result<usize> {
    let mut read = 0u32;
    unsafe {
        ReadFile(handle, Some(buffer), Some(&mut read), None)
            .map_err(|e| anyhow!("ReadFile: {e}"))?;
    }
    Ok(read as usize)
}

/// Read one message, but never block past `timeout`. A stale metadata file can
/// point at a pipe instance that accepts a connection and then never answers;
/// an unbounded ReadFile there would hang `cua python` before the cell starts.
fn read_message_timeout(handle: HANDLE, buffer: &mut [u8], timeout: Duration) -> Result<usize> {
    let deadline = Instant::now() + timeout;
    loop {
        let mut available = 0u32;
        let peek = unsafe {
            PeekNamedPipe(handle, None, 0, None, Some(&mut available), None)
        };
        if let Err(e) = peek {
            bail!("PeekNamedPipe: {e}");
        }
        if available > 0 {
            return read_message(handle, buffer);
        }
        if Instant::now() >= deadline {
            bail!("cua host response timed out after {} ms", timeout.as_millis());
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

pub(crate) fn write_message(handle: HANDLE, bytes: &[u8]) -> Result<()> {
    let mut written = 0u32;
    unsafe {
        WriteFile(handle, Some(bytes), Some(&mut written), None)
            .map_err(|e| anyhow!("WriteFile: {e}"))?;
        let _ = FlushFileBuffers(handle);
    }
    Ok(())
}

fn create_pipe(name: &str) -> Result<HANDLE> {
    let path = wide(&format!("\\\\.\\pipe\\{name}"));
    let handle = unsafe {
        CreateNamedPipeW(
            PCWSTR(path.as_ptr()),
            PIPE_ACCESS_DUPLEX,
            PIPE_TYPE_MESSAGE | PIPE_READMODE_MESSAGE | PIPE_WAIT,
            1,
            MAX_MESSAGE as u32,
            MAX_MESSAGE as u32,
            0,
            None,
        )
    };
    if handle.is_invalid() {
        bail!(
            "CreateNamedPipeW failed for {name} (0x{:08x})",
            unsafe { GetLastError() }.0
        );
    }
    Ok(handle)
}

fn connect_pipe(name: &str) -> Result<HANDLE> {
    let path = wide(&format!("\\\\.\\pipe\\{name}"));
    // A one-instance server needs a moment between a client closing and the
    // server calling DisconnectNamedPipe/ConnectNamedPipe again. A CLI call
    // that does `ensure_host` (ping) and then a real request opens two
    // connections back-to-back, so retry ERROR_PIPE_BUSY instead of failing
    // the whole command on that race.
    for attempt in 0..5 {
        let raw = unsafe {
            windows::Win32::Storage::FileSystem::CreateFileW(
                PCWSTR(path.as_ptr()),
                windows::Win32::Storage::FileSystem::FILE_GENERIC_READ.0
                    | windows::Win32::Storage::FileSystem::FILE_GENERIC_WRITE.0,
                windows::Win32::Storage::FileSystem::FILE_SHARE_READ
                    | windows::Win32::Storage::FileSystem::FILE_SHARE_WRITE,
                None,
                windows::Win32::Storage::FileSystem::OPEN_EXISTING,
                windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_NORMAL,
                None,
            )
        };
        match raw {
            Ok(handle) if !handle.is_invalid() => return Ok(handle),
            Ok(_) => bail!("cannot connect to cua host pipe {name}: invalid handle"),
            Err(e) => {
                let code = unsafe { GetLastError() }.0;
                if code == ERROR_PIPE_BUSY.0 && attempt < 4 {
                    unsafe {
                        let _ = WaitNamedPipeW(PCWSTR(path.as_ptr()), 250);
                    }
                    continue;
                }
                return Err(anyhow!("cannot connect to cua host pipe {name}: {e}"));
            }
        }
    }
    bail!("cannot connect to cua host pipe {name}: still busy")
}

fn close(handle: HANDLE) {
    unsafe {
        let _ = CloseHandle(handle);
    }
}

/// One request/response on a fresh connection. Used for ping/stop, not for a
/// cell's long-lived connection.
fn call_once(name: &str, token: &str, request: &Value, timeout: Duration) -> Result<Value> {
    let handle = connect_pipe(name)?;
    let result = (|| -> Result<Value> {
        let mut req = request.clone();
        if let Some(object) = req.as_object_mut() {
            object.insert("token".into(), json!(token));
        }
        let bytes = serde_json::to_vec(&req)?;
        write_message(handle, &bytes)?;
        let mut buffer = vec![0u8; MAX_MESSAGE];
        let n = read_message_timeout(handle, &mut buffer, timeout)?;
        if n == 0 {
            bail!("cua host closed the pipe");
        }
        Ok(serde_json::from_slice(&buffer[..n])?)
    })();
    close(handle);
    result
}

pub fn ping(info: &HostInfo) -> bool {
    call_once(
        &info.pipe,
        &info.token,
        &json!({"op": "ping"}),
        Duration::from_secs(2),
    )
    .map(|v| v.get("ok").and_then(Value::as_bool).unwrap_or(false))
    .unwrap_or(false)
}

/// Send one request to the live host (starting it if needed). CLI calls use
/// this when they need state that outlives a single process, such as handles.
pub fn request(info: &HostInfo, request: &Value, timeout: Duration) -> Result<Value> {
    call_once(&info.pipe, &info.token, request, timeout)
}

/// Resolve an app-…/win-… handle to its current HWND through the host.
/// Window selectors in every CLI path call this; the host's own request
/// dispatcher never does (it rewrites handles before dispatch).
pub fn resolve_handle_hwnd(token: &str) -> Result<HWND> {
    let info = ensure_host()?;
    let response = request(
        &info,
        &json!({"op": "handle_resolve", "handle": token}),
        Duration::from_secs(4),
    )?;
    if response.get("ok").and_then(Value::as_bool) != Some(true) {
        return Err(anyhow!(
            "{}",
            response
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("handle did not resolve")
        ));
    }
    let hwnd = response
        .get("window")
        .and_then(|w| w.get("hwnd"))
        .and_then(Value::as_i64)
        .ok_or_else(|| anyhow!("handle '{token}' has no live window"))?;
    Ok(HWND(hwnd as isize as *mut _))
}

/// Return a live host, starting one detached if necessary.
pub fn ensure_host() -> Result<HostInfo> {
    if let Some(info) = read_info() {
        if ping(&info) {
            return Ok(info);
        }
        // Not answering is not the same as gone: one cell owns the pipe at a
        // time, so a long op makes the host look dead for its duration. A
        // replacement would start without complaint and split the handle
        // registry in two, so a live host is reported instead of replaced.
        if info.pid != std::process::id() && crate::cli_host::pid_alive(info.pid) {
            // A host still loading its image answers shortly; a busy one never
            // does. Give the first case a moment before reporting the second.
            let wait = Instant::now();
            loop {
                std::thread::sleep(Duration::from_millis(100));
                if ping(&info) {
                    return Ok(info);
                }
                if wait.elapsed() >= Duration::from_secs(2) {
                    bail!(
                        "cua host (pid {}) is running but not answering; another cell may own it. \
                         Retry when that cell ends, or end the host with `taskkill /PID {} /F`",
                        info.pid,
                        info.pid
                    );
                }
            }
        }
        let _ = std::fs::remove_file(metadata_path());
    }
    let exe = std::env::current_exe().context("current executable")?;
    spawn_host(&exe).context("start cua host")?;
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(4) {
        std::thread::sleep(Duration::from_millis(50));
        if let Some(info) = read_info() {
            if ping(&info) {
                return Ok(info);
            }
        }
    }
    bail!("cua host did not become ready")
}

/// Start the host with `bInheritHandles = FALSE`. A plain `Command::spawn`
/// passes the parent's inheritable handles (including the caller's stdout pipe)
/// to the detached host, so a shell capturing `cua python` waits forever for
/// EOF after the cell exits.
fn spawn_host(exe: &Path) -> Result<()> {
    let cmdline = format!("\"{}\" host serve", exe.display());
    let mut cmdline_w: Vec<u16> = cmdline.encode_utf16().collect();
    cmdline_w.push(0);
    let mut startup: STARTUPINFOW = unsafe { std::mem::zeroed() };
    startup.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
    // Standard handles are copied to a child even when bInheritHandles is
    // false. Give the host invalid standard handles so it cannot keep the
    // caller's captured stdout pipe open after `cua python` exits.
    startup.dwFlags = STARTF_USESTDHANDLES;
    startup.hStdInput = INVALID_HANDLE_VALUE;
    startup.hStdOutput = INVALID_HANDLE_VALUE;
    startup.hStdError = INVALID_HANDLE_VALUE;
    let mut info: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
    unsafe {
        CreateProcessW(
            None,
            PWSTR(cmdline_w.as_mut_ptr()),
            None,
            None,
            false,
            DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP,
            None,
            None,
            &startup,
            &mut info,
        )?;
        let _ = CloseHandle(info.hProcess);
        let _ = CloseHandle(info.hThread);
    }
    Ok(())
}

pub fn dispatch(op: HostOp) -> Result<i32> {
    match op {
        HostOp::Serve { pipe, token } => serve(pipe, token),
        HostOp::Status => {
            let Some(info) = read_info() else {
                println!("{}", json!({"ok": false, "error": "no python host metadata"}));
                return Ok(1);
            };
            let alive = ping(&info);
            crate::util::print_json(&json!({
                "ok": alive,
                "pipe": info.pipe,
                "pid": info.pid,
                "started": info.started,
            }));
            Ok(if alive { 0 } else { 1 })
        }
        HostOp::Stop => {
            let Some(info) = read_info() else {
                println!("{}", json!({"ok": true, "stopped": false, "reason": "no host"}));
                return Ok(0);
            };
            let response = call_once(
                &info.pipe,
                &info.token,
                &json!({"op": "stop"}),
                Duration::from_secs(3),
            );
            // A busy host does not answer within the deadline but keeps running,
            // and its metadata is the only way to reach it later: the file is
            // removed once the host acknowledged the stop or is really gone.
            let acknowledged = response
                .as_ref()
                .ok()
                .and_then(|v| v.get("ok").and_then(Value::as_bool))
                .unwrap_or(false);
            let alive = !acknowledged && crate::cli_host::pid_alive(info.pid);
            if !alive {
                let _ = std::fs::remove_file(metadata_path());
            }
            match response {
                Ok(v) => {
                    crate::util::print_json(&json!({"ok": true, "host": v}));
                    Ok(0)
                }
                Err(e) => {
                    let mut out = json!({"ok": false, "error": e.to_string()});
                    if alive {
                        out["host_alive"] = json!(true);
                        out["pid"] = json!(info.pid);
                        out["hint"] = json!(
                            "the host is still running (a cell may own its pipe); retry when that cell ends, or end it with taskkill /PID /F"
                        );
                    }
                    crate::util::print_json(&out);
                    Ok(1)
                }
            }
        }
    }
}

struct Observation {
    id: String,
    hwnd: isize,
    window: Value,
    nodes: Vec<crate::uia::Node>,
    shot: Option<Value>,
}

#[derive(Default)]
struct HostState {
    observations: HashMap<String, Observation>,
    observation_order: VecDeque<String>,
    last_by_hwnd: HashMap<isize, String>,
    last: Option<String>,
    /// Long-lived app/window handles survive CLI invocations because this host
    /// process does. The registry is selection-only; it never takes input.
    handles: crate::handle::Registry,
}

struct Host {
    token: String,
    state: HostState,
    /// Desktop input lease for the current Python cell. A cell takes it on its
    /// first mutating op and releases it when the cell's connection closes.
    lease: Option<crate::lease::Lease>,
}

/// Ops that change focus, text, selection, window state or inject input.
/// Reads, screenshots, observation and `ping` must not light the frame: the
/// frame means "this process is actively controlling the machine".
fn is_control_op(op: &str) -> bool {
    matches!(
        op,
        "click"
            | "type"
            | "key"
            | "activate"
            | "scroll"
            | "drag"
            | "drag_path"
            | "set_value"
            | "action"
            | "select_text"
            | "toggle"
            | "select"
            | "select_add"
            | "select_remove"
            | "expand"
            | "collapse"
            | "set_range"
            | "hover"
            | "minimize"
            | "maximize"
            | "restore"
            | "resize"
            | "close"
    )
}

/// An `ok:false` reply for a policy refusal: the gate's machine-readable code
/// (`APP_APPROVAL_REQUIRED`, `USER_ACTIVE`, `MODAL_BLOCKED`, …) and its
/// evidence fields at the top level, like a CLI receipt.
fn gate_refusal(r: &crate::action::ActionRefusal) -> Value {
    let mut v = json!({
        "ok": false,
        "code": r.code,
        "error": r.detail,
        "suggestion": r.suggestion,
    });
    for (k, extra) in &r.extra {
        v[k.as_str()] = extra.clone();
    }
    v
}

fn serve(pipe: Option<String>, token: Option<String>) -> Result<i32> {
    crate::win::dpi_aware();
    let pipe = pipe.filter(|s| !s.trim().is_empty()).unwrap_or_else(new_pipe_name);
    let token = token.filter(|s| !s.trim().is_empty()).unwrap_or_else(new_token);
    // One host per session. A second one starts just fine — its pipe is named
    // after its own pid — and then overwrites the metadata, leaving two handle
    // registries and a process nothing can address.
    if let Some(old) = read_info() {
        if old.pid != std::process::id() && crate::cli_host::pid_alive(old.pid) {
            bail!("python host already running (pid {})", old.pid);
        }
    }
    let handle = create_pipe(&pipe)?;
    let info = HostInfo {
        pipe: pipe.clone(),
        token: token.clone(),
        pid: std::process::id(),
        started: crate::util::now_iso(),
    };
    write_info(&info)?;
    let mut buffer = vec![0u8; MAX_MESSAGE];
    let mut host = Host { token, state: HostState::default(), lease: None };
    loop {
        // A fresh connection is a fresh cell: no lease may survive from the
        // previous client even if its disconnect path was skipped.
        host.lease = None;
        let connected = unsafe { ConnectNamedPipe(handle, None) };
        if connected.is_err() {
            let err = unsafe { GetLastError() };
            if err != ERROR_PIPE_CONNECTED {
                break;
            }
        }
        loop {
            let n = match read_message(handle, &mut buffer) {
                Ok(0) => break,
                Ok(n) => n,
                Err(_) => break,
            };
            let request: Value = serde_json::from_slice(&buffer[..n]).unwrap_or_else(|e| {
                json!({"op":"error","error":format!("bad JSON: {e}")})
            });
            let authorized = request.get("token").and_then(Value::as_str) == Some(host.token.as_str());
            let stop = authorized && request.get("op").and_then(Value::as_str) == Some("stop");
            let response = if !authorized {
                json!({"ok": false, "code": 2, "error": "unauthorized"})
            } else {
                // One panicking op must not take down the resident host and
                // every cell connected to it; the CLI host guards its dispatch
                // the same way.
                match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| host.handle(&request))) {
                    Ok(Ok(v)) => v,
                    Ok(Err(e)) => {
                        let mut v = json!({"ok": false, "code": 1, "error": e.to_string()});
                        // A physical Esc during a real-input action is a user
                        // stop, not a host failure: make it machine-readable.
                        if crate::input::take_user_interrupted() {
                            v["code"] = json!("interrupted_by_user");
                            v["interrupted_by_user"] = json!(true);
                        }
                        v
                    }
                    Err(_) => json!({
                        "ok": false,
                        "code": 1,
                        "error": "internal error: the host op panicked; the host is still alive",
                    }),
                }
            };
            host.audit(&request, &response);
            let _ = write_message(handle, &serde_json::to_vec(&response)?);
            if stop {
                let _ = unsafe { DisconnectNamedPipe(handle) };
                close(handle);
                let _ = std::fs::remove_file(metadata_path());
                return Ok(0);
            }
        }
        // The Python process closed the pipe: the cell ended, so does its
        // hold on the desktop.
        host.lease = None;
        let _ = unsafe { DisconnectNamedPipe(handle) };
    }
    close(handle);
    Ok(0)
}

impl Host {
    fn handle(&mut self, request: &Value) -> Result<Value> {
        crate::input::reset_user_interrupt();
        let _host_scope = crate::win::HostScope::enter();
        // Every host op that takes a `window` selector can also take an opaque
        // `handle:app-…`/`handle:win-…`. Resolve inside the host (the registry
        // lives here); the CLI never has to know the HWND behind a handle.
        let rewritten = self.resolve_window_handle(request)?;
        let request = rewritten.as_ref().unwrap_or(request);
        let op = request.get("op").and_then(Value::as_str).unwrap_or("ping");
        // The resident host is the Python SDK's actuator. It bypasses
        // `cua`'s CLI dispatch, so without this every SDK click ran with no
        // control frame at all. Hold the frame for the mutation, then release
        // it with the same short tail the CLI uses; reads never light it.
        let control = is_control_op(op);
        if control {
            if crate::lease::applies() {
                match self.lease.as_mut() {
                    Some(lease) => lease.touch(crate::lease::CELL_TTL),
                    None => match crate::lease::acquire(op, crate::lease::CELL_TTL) {
                        Ok(lease) => self.lease = Some(lease),
                        Err(crate::lease::LeaseError::Busy(holder)) => {
                            return Ok(json!({
                                "ok": false,
                                "code": "BUSY",
                                "error": format!(
                                    "desktop input is busy: '{}' (pid {}, session {}, since {})",
                                    holder.cmd, holder.pid, holder.session, holder.since
                                ),
                                "holder": holder.describe(),
                            }));
                        }
                        Err(crate::lease::LeaseError::Io(e)) => {
                            return Err(anyhow!(
                                "input lease unavailable: {e}; set CUA_NO_INPUT_LEASE=1 to bypass"
                            ));
                        }
                    },
                }
            }
            if let Some(refusal) = self.gate(op, request)? {
                return Ok(refusal);
            }
            crate::control::begin("控制", op);
        }
        let result = (|| -> Result<Value> {
            match op {
                "ping" => Ok(json!({"ok": true, "pid": std::process::id()})),
                "observe" => self.observe(request),
                "screenshot" => self.screenshot(request),
                "windows" => Ok(json!({"ok": true, "windows": self.windows()})),
                "foreground" => self.foreground(),
                "click" => self.click(request),
                "type" => self.type_text(request),
                "key" => self.key(request),
                "activate" => self.activate(request),
                "scroll" => self.scroll(request),
                "drag" => self.drag(request),
                "drag_path" => self.drag_path(request),
                "set_value" => self.set_value(request),
                "app_get" => self.app_get(request),
                "app_window" => self.app_window(request),
                "app_windows" => self.app_windows(request),
                "handle_resolve" => self.handle_resolve(request),
                "handles" => self.handles(request),
                "actions" => self.actions(request),
                "action" => self.action(request),
                "action_schema" => {
                    let name = request.get("name").and_then(Value::as_str).unwrap_or("");
                    Ok(json!({"ok": true, "action": name, "schema": crate::actions::schema(name)?}))
                }
                "select_text" => self.select_text(request),
                "get_value" => self.get_value(request),
                "toggle" => self.toggle(request),
                "select" => self.select(request),
                "select_add" => self.select_many(request, true),
                "select_remove" => self.select_many(request, false),
                "expand" => self.expand(request),
                "collapse" => self.collapse(request),
                "set_range" => self.set_range(request),
                "get_range" => self.get_range(request),
                "hover" => self.hover(request),
                "minimize" | "maximize" | "restore" => self.window_state(request, op),
                "resize" => self.resize(request),
                "close" => self.close(request),
                "browser" => self.browser(request),
                "stop" => Ok(json!({"ok": true, "stopping": true})),
                other => bail!("unknown op: {other}"),
            }
        })();
        if control {
            crate::control::end();
        }
        result
    }

    fn observe(&mut self, request: &Value) -> Result<Value> {
        let scope = request.get("scope").and_then(Value::as_str).unwrap_or("window");
        let shot = request.get("screenshot").and_then(Value::as_bool).unwrap_or(true);
        let max_width = request.get("max_width").and_then(Value::as_u64).unwrap_or(1280) as u32;
        let id = crate::util::new_state_id();
        let mut warnings: Vec<String> = Vec::new();
        if scope == "screen" {
            let (screen, shot_json) = if shot {
                match crate::capture::shot_screen(true).and_then(|capture| {
                    let frame = [capture.width, capture.height];
                    let value = self.save_shot(&capture, &id, max_width)?;
                    Ok((frame, value))
                }) {
                    Ok((frame, value)) => {
                        crate::util::save_last_state_ex(&id, 0, "", None, Some(frame));
                        (Some(frame), Some(value))
                    }
                    Err(e) => {
                        warnings.push(format!("screenshot unavailable: {e}"));
                        crate::util::save_last_state_ex(&id, 0, "", None, None);
                        (None, None)
                    }
                }
            } else {
                crate::util::save_last_state_ex(&id, 0, "", None, None);
                (None, None)
            };
            crate::util::save_observation(
                &id,
                0,
                "",
                false,
                &json!([]),
                shot_json.as_ref(),
            )?;
            crate::util::save_last_observation(0, &id);
            let window = json!({
                "screen": true,
                "width": screen.map(|f| f[0]),
                "height": screen.map(|f| f[1]),
            });
            self.state.last = Some(id.clone());
            self.state.observations.insert(id.clone(), Observation {
                id: id.clone(),
                hwnd: 0,
                window: window.clone(),
                nodes: Vec::new(),
                shot: shot_json.clone(),
            });
            self.state.observation_order.push_back(id.clone());
            self.trim_observations();
            return Ok(json!({
                "ok": true,
                "observation_id": id,
                "shot_id": shot_json.as_ref().map(|_| id),
                "window": window,
                "nodes": [],
                "node_count": 0,
                "truncated": false,
                "screenshot": shot_json,
                "warnings": warnings,
            }));
        }

        let hwnd = self.target_hwnd(request)?;
        let win = self.window_json(hwnd)?;
        let depth = request.get("depth").and_then(Value::as_u64).unwrap_or(12) as usize;
        let max_nodes = request.get("max_nodes").and_then(Value::as_u64).unwrap_or(2000) as usize;
        let patterns = request.get("patterns").and_then(Value::as_bool).unwrap_or(false);
        let tree = crate::uia::walk_window_opts(hwnd, crate::uia::WalkOptions {
            max_depth: depth.min(40),
            max_nodes: max_nodes.clamp(32, 2000),
            redact: false,
            with_patterns: patterns,
            view: crate::uia::WalkView::Control,
        })?;
        let nodes = tree.nodes.clone();
        let nodes_json = json!(crate::uia::nodes_json(&nodes));
        crate::util::save_elements(hwnd.0 as isize, &nodes_json);
        let shot_json = if shot {
            match crate::capture::shot_window(hwnd, false).and_then(|capture| {
                let frame = [capture.width, capture.height];
                let value = self.save_shot(&capture, &id, max_width)?;
                Ok((frame, value))
            }) {
                Ok((frame, value)) => {
                    crate::util::save_last_state_ex(&id, hwnd.0 as isize, &tree.sig, Some(self.rect(hwnd)?), Some(frame));
                    Some(value)
                }
                Err(e) => {
                    warnings.push(format!("screenshot unavailable: {e}"));
                    crate::util::save_last_state_ex(&id, hwnd.0 as isize, &tree.sig, Some(self.rect(hwnd)?), None);
                    None
                }
            }
        } else {
            crate::util::save_last_state_ex(&id, hwnd.0 as isize, &tree.sig, Some(self.rect(hwnd)?), None);
            None
        };
        crate::util::save_observation(
            &id,
            hwnd.0 as isize,
            &tree.sig,
            tree.truncated,
            &nodes_json,
            shot_json.as_ref(),
        )?;
        crate::util::save_last_observation(hwnd.0 as isize, &id);
        self.state.last = Some(id.clone());
        self.state.last_by_hwnd.insert(hwnd.0 as isize, id.clone());
        self.state.observations.insert(id.clone(), Observation {
            id: id.clone(),
            hwnd: hwnd.0 as isize,
            window: win.clone(),
            nodes: nodes.clone(),
            shot: shot_json.clone(),
        });
        self.state.observation_order.push_back(id.clone());
        self.trim_observations();
        Ok(json!({
            "ok": true,
            "observation_id": id,
            "shot_id": shot_json.as_ref().map(|_| id),
            "window": win,
            "nodes": crate::uia::nodes_json_lean(&nodes),
            "node_count": nodes.len(),
            "truncated": tree.truncated,
            "screenshot": shot_json,
            "warnings": warnings,
        }))
    }

    fn save_shot(&self, shot: &crate::capture::Shot, id: &str, max_width: u32) -> Result<Value> {
        let max_width = max_width.clamp(320, 4096);
        let path = crate::util::ensure_data_dir()
            .join("cache")
            .join(format!("py-shot-{id}.png"));
        let (width, height, scale) = if shot.width > max_width {
            let scale = max_width as f32 / shot.width as f32;
            let h = ((shot.height as f32) * scale).round().max(1.0) as u32;
            let image = image::RgbaImage::from_raw(shot.width, shot.height, shot.rgba.clone())
                .ok_or_else(|| anyhow!("bad RGBA frame"))?;
            let resized = image::imageops::resize(
                &image,
                max_width,
                h,
                image::imageops::FilterType::CatmullRom,
            );
            resized.save(&path)?;
            (max_width, h, scale)
        } else {
            let image = image::RgbaImage::from_raw(shot.width, shot.height, shot.rgba.clone())
                .ok_or_else(|| anyhow!("bad RGBA frame"))?;
            image.save(&path)?;
            (shot.width, shot.height, 1.0)
        };
        let mut value = json!({
            "path": path.to_string_lossy(),
            "width": width,
            "height": height,
            "original_width": shot.width,
            "original_height": shot.height,
            "scale": scale,
            "rendered": shot.rendered,
            "status": shot.status,
            "source": shot.source,
        });
        if let Some(o) = crate::shot_index::fresh(id, &path.to_string_lossy(), "window").as_object() {
            for (k, v) in o {
                value[k] = v.clone();
            }
        }
        Ok(value)
    }

    fn screenshot(&mut self, request: &Value) -> Result<Value> {
        let scope = request.get("scope").and_then(Value::as_str).unwrap_or("window");
        let max_width = request.get("max_width").and_then(Value::as_u64).unwrap_or(1280) as u32;
        let id = crate::util::new_state_id();
        if scope == "screen" {
            let capture = crate::capture::shot_screen(true)?;
            let frame = [capture.width, capture.height];
            let value = self.save_shot(&capture, &id, max_width)?;
            crate::util::save_last_state_ex(&id, 0, "", None, Some(frame));
            return Ok(json!({"ok": true, "shot_id": id, "screenshot": value}));
        }
        let hwnd = self.target_hwnd(request)?;
        let capture = crate::capture::shot_window(hwnd, false)?;
        let frame = [capture.width, capture.height];
        let value = self.save_shot(&capture, &id, max_width)?;
        crate::util::save_last_state_ex(&id, hwnd.0 as isize, "", Some(self.rect(hwnd)?), Some(frame));
        Ok(json!({"ok": true, "shot_id": id, "screenshot": value}))
    }

    fn windows(&self) -> Vec<Value> {
        crate::win::list_windows(false)
            .into_iter()
            .map(|w| {
                json!({
                    "hwnd": w.hwnd,
                    "title": w.title,
                    "class": w.class,
                    "pid": w.pid,
                    "process": w.process,
                    "visible": w.visible,
                    "minimized": w.minimized,
                    "maximized": w.maximized,
                    "foreground": w.foreground,
                    "rect": w.rect,
                })
            })
            .collect()
    }

    fn foreground(&self) -> Result<Value> {
        let hwnd = crate::win::foreground_hwnd();
        if hwnd.0.is_null() {
            bail!("no foreground window");
        }
        self.window_json(hwnd).map(|window| json!({"ok": true, "window": window}))
    }

    fn click(&mut self, request: &Value) -> Result<Value> {
        let hwnd = self.target_hwnd(request)?;
        let background = request.get("background").and_then(Value::as_bool).unwrap_or(false);
        let right = request.get("right").and_then(Value::as_bool).unwrap_or(false);
        let double = request.get("double").and_then(Value::as_bool).unwrap_or(false);
        let btn = if right { crate::input::ClickBtn::Right } else { crate::input::ClickBtn::Left };
        let detail;
        if let Some(index) = request.get("index").and_then(Value::as_u64) {
            let obs = self.resolve_observation(request, hwnd)?;
            let node = obs.nodes.iter().find(|n| n.i as u64 == index)
                .ok_or_else(|| anyhow!("element index {index} not in observation {}", obs.id))?;
            detail = if background {
                crate::uia::click_element_background(hwnd, &node.rid, double, btn)?
            } else {
                crate::uia::click_element(hwnd, &node.rid, double, btn)?
            };
        } else {
            let (x, y) = self.click_point(request, hwnd)?;
            let shot = request.get("shot_id").and_then(Value::as_str);
            crate::check_shot_id(shot, hwnd).map_err(|e| anyhow!(e))?;
            if background {
                if let Some(d) = crate::uia::click_at_point_background(hwnd, x, y)? {
                    detail = d;
                } else {
                    crate::input::post_click(hwnd, x, y, btn, double)?;
                    detail = format!("clicked ({x},{y}) via background message input");
                }
            } else {
                crate::input::click(x, y, btn, double)?;
                detail = format!("clicked ({x},{y}) via real input");
            }
        }
        if request.get("consume_shot").and_then(Value::as_bool).unwrap_or(false) {
            crate::util::consume_last_state();
        }
        Ok(json!({"ok": true, "action": "click", "detail": detail}))
    }

    fn type_text(&mut self, request: &Value) -> Result<Value> {
        let text = request.get("text").and_then(Value::as_str).unwrap_or("");
        let background = request.get("background").and_then(Value::as_bool).unwrap_or(false);
        let paste = request.get("paste").and_then(Value::as_bool).unwrap_or(false);
        let verify = request.get("verify").and_then(Value::as_bool).unwrap_or(false);
        let replace = request.get("replace").and_then(Value::as_bool).unwrap_or(false);
        let submit = request.get("submit").and_then(Value::as_bool).unwrap_or(false);
        if verify && !paste {
            bail!("verify only applies to paste");
        }
        if paste && background {
            bail!("paste delivers a real Ctrl+V and needs the foreground; drop background");
        }
        if background && (replace || submit) {
            bail!("replace/submit need real input; drop background or drop those flags");
        }
        let hwnd = self.target_hwnd(request)?;
        let index = request.get("index").and_then(Value::as_u64);
        if index.is_some() && !background {
            bail!("index typing needs background=true or use set_value; foreground typing goes to the focused control");
        }
        if paste {
            if !crate::win::is_foreground(hwnd) {
                bail!("target window is not foreground; activate it before pasting");
            }
            if replace {
                crate::input::press_combo(&crate::input::parse_combo("ctrl+a")?)?;
                std::thread::sleep(std::time::Duration::from_millis(30));
            }
            let no_restore = request
                .get("no_clipboard_restore")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let mut clip = if no_restore {
                crate::clipboard_set(text)?;
                None
            } else {
                Some(crate::clipboard::PrivatePaste::begin(text)?)
            };
            std::thread::sleep(std::time::Duration::from_millis(30));
            if let Some(c) = &clip {
                c.verify_ours()
                    .map_err(|code| anyhow!("clipboard transaction lost ownership ({code}); Ctrl+V was not sent"))?;
            }
            crate::input::press_combo(&crate::input::parse_combo("ctrl+v")?)?;
            std::thread::sleep(std::time::Duration::from_millis(160));
            if crate::input::escape_down() {
                let status = crate::finish_clipboard(&mut clip);
                bail!("user pressed Esc during paste; clipboard {status}");
            }
            let mut submitted = "";
            let mut out = json!({
                "ok": true,
                "action": "type",
                "paste": true,
            });
            if verify {
                let pid = crate::win::snapshot_window(hwnd).map(|w| w.pid).unwrap_or(0);
                let check = crate::paste_readback(text, pid);
                let matched = check["match"].as_bool().unwrap_or(false);
                out["paste_verify"] = check.clone();
                let status = crate::finish_clipboard(&mut clip);
                out["clipboard_restore"] = json!(status);
                if !matched {
                    return Ok(json!({
                        "ok": false,
                        "code": "paste_verify_failed",
                        "error": format!("pasted text but the focused control's readback did not match; Enter was not sent (clipboard {status})"),
                        "paste": true,
                        "paste_verify": check,
                        "clipboard_restore": status,
                    }));
                }
                out["verified"] = json!(true);
            }
            if submit {
                std::thread::sleep(std::time::Duration::from_millis(30));
                crate::input::press_combo(&crate::input::parse_combo("enter")?)?;
                submitted = ", submitted";
                out["submitted"] = json!(true);
            }
            let status = crate::finish_clipboard(&mut clip);
            out["clipboard_restore"] = json!(status);
            out["detail"] = json!(format!(
                "pasted {} chars via clipboard (Ctrl+V){}; clipboard {status}",
                text.chars().count(),
                submitted
            ));
            if verify {
                out["detail"] = json!(format!(
                    "pasted {} chars via clipboard (Ctrl+V), verified via {}{}; clipboard {status}",
                    text.chars().count(),
                    out["paste_verify"]["method"].as_str().unwrap_or("uia"),
                    submitted
                ));
            }
            return Ok(out);
        }
        if replace {
            if !crate::win::is_foreground(hwnd) {
                bail!("target window is not foreground; activate it before replacing");
            }
            crate::input::press_combo(&crate::input::parse_combo("ctrl+a")?)?;
            std::thread::sleep(std::time::Duration::from_millis(30));
        }
        let detail = if let Some(index) = index {
            let obs = self.resolve_observation(request, hwnd)?;
            let node = obs.nodes.iter().find(|n| n.i as u64 == index)
                .ok_or_else(|| anyhow!("element index {index} not in observation {}", obs.id))?;
            let root = crate::win::root_window(hwnd);
            let (cx, cy) = crate::uia::element_center(hwnd, &node.rid)?.1;
            let n = crate::input::post_type_at_point(root, cx, cy, text)?;
            format!("typed {n} units into element {index} via background input")
        } else if background {
            let root = crate::win::root_window(hwnd);
            let target = crate::input::find_input_target(root);
            let n = crate::input::post_type(target, text)?;
            format!("typed {n} units via background input")
        } else {
            if !crate::win::is_foreground(hwnd) {
                bail!("target window is not foreground; activate it before real typing");
            }
            crate::input::type_text(text)?;
            if submit {
                std::thread::sleep(std::time::Duration::from_millis(30));
                crate::input::press_combo(&crate::input::parse_combo("enter")?)?;
            }
            format!("typed {} chars via real input{}", text.chars().count(), if submit { ", submitted" } else { "" })
        };
        Ok(json!({"ok": true, "action": "type", "detail": detail}))
    }

    fn activate(&mut self, request: &Value) -> Result<Value> {
        let hwnd = self.target_hwnd(request)?;
        let ok = crate::win::activate_window(hwnd)?;
        Ok(json!({"ok": true, "action": "activate", "active": ok}))
    }

    /// The CLI passes every action through `pre_dispatch` and the target guards
    /// before anything is injected: app approval, stale held-input recovery, the
    /// quiet window, the modal and self-target refusals. The host injects
    /// through the same primitives, so a control op meets the same gates here.
    /// The lease is already held by this point and the op follows at once, so
    /// the CLI's quiet re-check after the lease wait has no gap to cover.
    /// A refusal comes back as an `ok:false` reply with the gate's code, the
    /// way `BUSY` does.
    fn gate(&self, op: &str, request: &Value) -> Result<Option<Value>> {
        let hwnd = crate::win::root_window(self.target_hwnd(request)?);
        let info = crate::win::snapshot_window(hwnd).ok_or_else(|| anyhow!("cannot snapshot target window"))?;
        let target = crate::Target { info, hwnd };
        // The host spells the op `drag_path`; the CLI's policies know `drag-path`.
        let cmd = match op {
            "drag_path" => "drag-path",
            other => other,
        };
        let background = request.get("background").and_then(Value::as_bool).unwrap_or(false);
        let req = crate::action::ActionRequest::new(
            cmd,
            Vec::new(),
            &None,
            crate::action::InputMode::from_background(background),
        );
        if let Some(r) = crate::target_refusal(cmd, &target) {
            return Ok(Some(gate_refusal(&r)));
        }
        match crate::pre_dispatch(&req, &target) {
            Err(r) => Ok(Some(gate_refusal(&r))),
            Ok(_) => Ok(None),
        }
    }

    fn key(&mut self, request: &Value) -> Result<Value> {
        let keys = request.get("keys").and_then(Value::as_str).unwrap_or("");
        let combo = crate::input::parse_combo(keys)?;
        // Always-Confirm, as for `cua key`: alt+f4 is matched on the parsed
        // combo, so modifier order and spacing cannot slip past it.
        if crate::input::is_alt_f4(&combo)
            && !request.get("confirm").and_then(Value::as_bool).unwrap_or(false)
        {
            bail!("key alt+f4 requires confirm=true (Always-Confirm policy)");
        }
        let background = request.get("background").and_then(Value::as_bool).unwrap_or(false);
        if background {
            let hwnd = self.target_hwnd(request)?;
            crate::input::post_key(crate::win::root_window(hwnd), &combo, false)?;
            Ok(json!({"ok": true, "action": "key", "detail": format!("sent {keys} via background")}))
        } else {
            let hwnd = self.target_hwnd(request)?;
            if !crate::win::is_foreground(hwnd) {
                bail!("target window is not foreground; activate it before real key input");
            }
            crate::input::press_combo(&combo)?;
            Ok(json!({"ok": true, "action": "key", "detail": format!("pressed {keys}")}))
        }
    }

    fn scroll(&mut self, request: &Value) -> Result<Value> {
        let dx = request.get("dx").and_then(Value::as_i64).unwrap_or(0) as i32;
        let dy = request.get("dy").and_then(Value::as_i64).unwrap_or(0) as i32;
        let background = request.get("background").and_then(Value::as_bool).unwrap_or(false);
        let (x, y) = match (request.get("x").and_then(Value::as_i64), request.get("y").and_then(Value::as_i64)) {
            (Some(x), Some(y)) => (x as i32, y as i32),
            _ => crate::input::cursor_pos(),
        };
        let hwnd = self.target_hwnd(request)?;
        let before = crate::scroll_probe(hwnd);
        if background {
            crate::input::post_scroll(crate::win::root_window(hwnd), x, y, dx, dy)?;
        } else {
            crate::input::scroll(x, y, dx, dy)?;
        }
        std::thread::sleep(std::time::Duration::from_millis(140));
        let ev = crate::scroll_evidence(&before, &crate::scroll_probe(hwnd));
        Ok(json!({
            "ok": true,
            "action": "scroll",
            "detail": format!("scroll ({dx},{dy}) at ({x},{y})"),
            "scroll_evidence": ev,
        }))
    }

    fn drag(&mut self, request: &Value) -> Result<Value> {
        let x1 = request.get("x1").and_then(Value::as_i64).ok_or_else(|| anyhow!("x1 required"))? as i32;
        let y1 = request.get("y1").and_then(Value::as_i64).ok_or_else(|| anyhow!("y1 required"))? as i32;
        let x2 = request.get("x2").and_then(Value::as_i64).ok_or_else(|| anyhow!("x2 required"))? as i32;
        let y2 = request.get("y2").and_then(Value::as_i64).ok_or_else(|| anyhow!("y2 required"))? as i32;
        let background = request.get("background").and_then(Value::as_bool).unwrap_or(false);
        if background {
            let hwnd = self.target_hwnd(request)?;
            crate::input::post_drag(hwnd, x1, y1, x2, y2)?;
        } else {
            crate::input::drag(x1, y1, x2, y2)?;
        }
        Ok(json!({"ok": true, "action": "drag", "detail": format!("drag ({x1},{y1}) -> ({x2},{y2})")}))
    }

    fn drag_path(&mut self, request: &Value) -> Result<Value> {
        let arr = request
            .get("points")
            .and_then(Value::as_array)
            .ok_or_else(|| anyhow!("points required: [[x,y],...]"))?;
        let mut pts = Vec::with_capacity(arr.len());
        for p in arr {
            let pair = p
                .as_array()
                .filter(|a| a.len() == 2)
                .ok_or_else(|| anyhow!("each point must be [x,y]"))?;
            let x = pair[0].as_i64().ok_or_else(|| anyhow!("point x is not an integer"))? as i32;
            let y = pair[1].as_i64().ok_or_else(|| anyhow!("point y is not an integer"))? as i32;
            pts.push((x, y));
        }
        if pts.len() < 2 || pts.len() > 1024 {
            bail!("drag_path needs 2-1024 points (got {})", pts.len());
        }
        let hwnd = self.target_hwnd(request)?;
        let shot = request.get("shot_id").and_then(Value::as_str);
        crate::check_shot_id(shot, hwnd).map_err(|e| anyhow!(e))?;
        let timing = crate::input::DragTiming {
            start_ms: request.get("start_delay").and_then(Value::as_u64).unwrap_or(40),
            press_ms: request.get("press_delay").and_then(Value::as_u64).unwrap_or(25),
            step_ms: request.get("step_delay").and_then(Value::as_u64).unwrap_or(8),
            release_ms: request.get("release_delay").and_then(Value::as_u64).unwrap_or(60),
        };
        crate::input::drag_path(&pts, &timing)?;
        Ok(json!({
            "ok": true,
            "action": "drag_path",
            "detail": format!("dragged through {} points", pts.len()),
            "points": pts.len(),
        }))
    }

    fn set_value(&mut self, request: &Value) -> Result<Value> {
        let hwnd = self.target_hwnd(request)?;
        let index = request.get("index").and_then(Value::as_u64).ok_or_else(|| anyhow!("index required"))?;
        let value = request.get("value").and_then(Value::as_str).unwrap_or("");
        let rid = self.action_rid(request, hwnd, "set_value")?;
        let detail = crate::uia::set_value_element(hwnd, &rid, value)?;
        Ok(json!({"ok": true, "action": "set_value", "index": index, "detail": detail}))
    }

    fn app_get(&mut self, request: &Value) -> Result<Value> {
        let selector = request.get("window").and_then(Value::as_str).unwrap_or("");
        self.state.handles.mint_app(selector)
    }

    fn resolve_window_handle(&mut self, request: &Value) -> Result<Option<Value>> {
        let Some(selector) = request.get("window").and_then(Value::as_str) else {
            return Ok(None);
        };
        let Some(token) = selector.strip_prefix("handle:") else {
            return Ok(None);
        };
        let resolved = self.state.handles.resolve(token)?;
        let hwnd = resolved
            .get("window")
            .and_then(|w| w.get("hwnd"))
            .and_then(Value::as_i64)
            .ok_or_else(|| anyhow!("handle '{token}' has no live window"))?;
        let mut request = request.clone();
        if let Some(object) = request.as_object_mut() {
            object.insert("window".into(), json!(format!("hwnd:{hwnd}")));
        }
        Ok(Some(request))
    }

    fn app_window(&mut self, request: &Value) -> Result<Value> {
        let selector = request
            .get("window")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow!("window selector required"))?;
        self.state.handles.mint_window(selector)
    }

    fn app_windows(&mut self, request: &Value) -> Result<Value> {
        let handle = request
            .get("app")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow!("app handle required"))?;
        self.state.handles.windows(handle)
    }

    fn handle_resolve(&mut self, request: &Value) -> Result<Value> {
        let handle = request
            .get("handle")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow!("handle required"))?;
        self.state.handles.resolve(handle)
    }

    fn handles(&mut self, request: &Value) -> Result<Value> {
        if request.get("clear").and_then(Value::as_bool).unwrap_or(false) {
            let n = self.state.handles.clear();
            return Ok(json!({"schema": "cua-object-handles-v1", "ok": true, "cleared": n}));
        }
        if let Some(token) = request.get("release").and_then(Value::as_str) {
            let removed = self.state.handles.release(token);
            return Ok(json!({
                "schema": "cua-object-handles-v1",
                "ok": true,
                "release": token,
                "removed": removed,
            }));
        }
        Ok(self.state.handles.list())
    }

    fn actions(&self, request: &Value) -> Result<Value> {
        let hwnd = self.target_hwnd(request)?;
        let index = request.get("index").and_then(Value::as_u64).ok_or_else(|| anyhow!("index required"))?;
        let rid = self.action_rid(request, hwnd, "actions")?;
        let names = crate::actions::names(hwnd.0 as isize, &rid)?;
        Ok(json!({"ok": true, "action": "actions", "index": index, "actions": names}))
    }

    fn action(&self, request: &Value) -> Result<Value> {
        let hwnd = self.target_hwnd(request)?;
        let index = request.get("index").and_then(Value::as_u64).ok_or_else(|| anyhow!("index required"))?;
        let name = request
            .get("name")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow!("action name required"))?;
        let argument = request.get("argument");
        let rid = self.action_rid(request, hwnd, "action")?;
        if name == "Close" && !request.get("confirm").and_then(Value::as_bool).unwrap_or(false) {
            bail!("action Close requires confirm=true (Always-Confirm policy)");
        }
        let detail = crate::actions::perform(hwnd.0 as isize, &rid, name, argument)?;
        Ok(json!({"ok": true, "action": "action", "name": name, "index": index, "detail": detail}))
    }

    fn select_text(&self, request: &Value) -> Result<Value> {
        let hwnd = self.target_hwnd(request)?;
        let index = request.get("index").and_then(Value::as_u64).ok_or_else(|| anyhow!("index required"))?;
        let text = request
            .get("text")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow!("text required"))?;
        let prefix = request.get("prefix").and_then(Value::as_str);
        let suffix = request.get("suffix").and_then(Value::as_str);
        let selection_type = request
            .get("selection_type")
            .and_then(Value::as_str)
            .unwrap_or("text");
        let rid = self.action_rid(request, hwnd, "select_text")?;
        let (detail, state_id) =
            crate::uia::select_text_element(hwnd, &rid, text, prefix, suffix, selection_type)?;
        Ok(json!({
            "ok": true,
            "action": "select_text",
            "index": index,
            "detail": detail,
            "state_id": state_id,
        }))
    }

    fn action_rid(&self, request: &Value, hwnd: HWND, action: &str) -> Result<Vec<i32>> {
        let index = request.get("index").and_then(Value::as_u64)
            .ok_or_else(|| anyhow!("{action}: index required"))?;
        let obs = self.resolve_observation(request, hwnd)?;
        let node = obs.nodes.iter().find(|n| n.i as u64 == index)
            .ok_or_else(|| anyhow!("element index {index} not in observation {}", obs.id))?;
        if node.rid.is_empty() {
            bail!("index {index} has no runtime id; this app's UIA provider does not expose one, so pattern actions cannot target it");
        }
        Ok(node.rid.clone())
    }

    fn get_value(&self, request: &Value) -> Result<Value> {
        let hwnd = self.target_hwnd(request)?;
        let index = request.get("index").and_then(Value::as_u64).ok_or_else(|| anyhow!("index required"))?;
        let rid = self.action_rid(request, hwnd, "get_value")?;
        let value = crate::uia::get_value_element(hwnd, &rid)?;
        Ok(json!({"ok": true, "action": "get_value", "index": index, "value": value}))
    }

    fn toggle(&self, request: &Value) -> Result<Value> {
        let hwnd = self.target_hwnd(request)?;
        let index = request.get("index").and_then(Value::as_u64).ok_or_else(|| anyhow!("index required"))?;
        let rid = self.action_rid(request, hwnd, "toggle")?;
        let (detail, state) = crate::uia::toggle_element(hwnd, &rid)?;
        Ok(json!({"ok": true, "action": "toggle", "index": index, "detail": format!("{detail} (now {state})"), "state": state}))
    }

    fn select(&self, request: &Value) -> Result<Value> {
        let hwnd = self.target_hwnd(request)?;
        let index = request.get("index").and_then(Value::as_u64).ok_or_else(|| anyhow!("index required"))?;
        let rid = self.action_rid(request, hwnd, "select")?;
        let (detail, selected) = crate::uia::select_element(hwnd, &rid)?;
        Ok(json!({"ok": true, "action": "select", "index": index, "detail": format!("{detail} (selected={selected})"), "selected": selected}))
    }

    fn select_many(&self, request: &Value, add: bool) -> Result<Value> {
        let hwnd = self.target_hwnd(request)?;
        let index = request.get("index").and_then(Value::as_u64).ok_or_else(|| anyhow!("index required"))?;
        let action = if add { "select_add" } else { "select_remove" };
        let rid = self.action_rid(request, hwnd, action)?;
        let detail = if add {
            crate::uia::select_add_element(hwnd, &rid)?
        } else {
            crate::uia::select_remove_element(hwnd, &rid)?
        };
        Ok(json!({"ok": true, "action": action, "index": index, "detail": detail}))
    }

    fn expand(&self, request: &Value) -> Result<Value> {
        let hwnd = self.target_hwnd(request)?;
        let index = request.get("index").and_then(Value::as_u64).ok_or_else(|| anyhow!("index required"))?;
        let rid = self.action_rid(request, hwnd, "expand")?;
        let (detail, state) = crate::uia::expand_element(hwnd, &rid)?;
        Ok(json!({"ok": true, "action": "expand", "index": index, "detail": format!("{detail} (now {state})"), "state": state}))
    }

    fn collapse(&self, request: &Value) -> Result<Value> {
        let hwnd = self.target_hwnd(request)?;
        let index = request.get("index").and_then(Value::as_u64).ok_or_else(|| anyhow!("index required"))?;
        let rid = self.action_rid(request, hwnd, "collapse")?;
        let (detail, state) = crate::uia::collapse_element(hwnd, &rid)?;
        Ok(json!({"ok": true, "action": "collapse", "index": index, "detail": format!("{detail} (now {state})"), "state": state}))
    }

    fn set_range(&self, request: &Value) -> Result<Value> {
        let hwnd = self.target_hwnd(request)?;
        let index = request.get("index").and_then(Value::as_u64).ok_or_else(|| anyhow!("index required"))?;
        let value = request.get("value").and_then(Value::as_f64)
            .ok_or_else(|| anyhow!("numeric value required"))?;
        let rid = self.action_rid(request, hwnd, "set_range")?;
        let detail = crate::uia::set_range_element(hwnd, &rid, value)?;
        Ok(json!({"ok": true, "action": "set_range", "index": index, "detail": detail, "value": value}))
    }

    fn get_range(&self, request: &Value) -> Result<Value> {
        let hwnd = self.target_hwnd(request)?;
        let index = request.get("index").and_then(Value::as_u64).ok_or_else(|| anyhow!("index required"))?;
        let rid = self.action_rid(request, hwnd, "get_range")?;
        let range = crate::uia::get_range_element(hwnd, &rid)?;
        Ok(json!({"ok": true, "action": "get_range", "index": index, "range": range}))
    }

    fn hover(&mut self, request: &Value) -> Result<Value> {
        let hwnd = self.target_hwnd(request)?;
        let background = request.get("background").and_then(Value::as_bool).unwrap_or(false);
        let index = request.get("index").and_then(Value::as_u64);
        let (x, y, label) = if index.is_some() {
            let rid = self.action_rid(request, hwnd, "hover")?;
            let (_rect, (cx, cy), name) = crate::uia::element_center(hwnd, &rid)?;
            (cx, cy, format!("over '{name}': "))
        } else {
            let shot = request.get("shot_id").and_then(Value::as_str);
            crate::check_shot_id(shot, hwnd).map_err(|e| anyhow!(e))?;
            let x = request.get("x").and_then(Value::as_i64).ok_or_else(|| anyhow!("x required"))? as i32;
            let y = request.get("y").and_then(Value::as_i64).ok_or_else(|| anyhow!("y required"))? as i32;
            (x, y, String::new())
        };
        let detail = if background {
            crate::input::post_hover(crate::win::root_window(hwnd), x, y)?;
            format!("{label}hovered ({x},{y}) via message-level input (background; pointer untouched)")
        } else {
            crate::win::ensure_point_hits(hwnd, x, y)?;
            crate::input::move_to(x, y)?;
            format!("{label}hovered at ({x},{y})")
        };
        Ok(json!({"ok": true, "action": "hover", "x": x, "y": y, "detail": detail}))
    }

    fn window_state(&mut self, request: &Value, op: &str) -> Result<Value> {
        use windows::Win32::UI::WindowsAndMessaging::{ShowWindow, SW_MAXIMIZE, SW_MINIMIZE, SW_RESTORE};
        let hwnd = self.target_hwnd(request)?;
        let ok = unsafe {
            match op {
                "minimize" => ShowWindow(hwnd, SW_MINIMIZE),
                "maximize" => ShowWindow(hwnd, SW_MAXIMIZE),
                "restore" => ShowWindow(hwnd, SW_RESTORE),
                _ => bail!("unknown window state"),
            }
        };
        let changed = ok.as_bool();
        Ok(json!({"ok": true, "action": op, "changed": changed}))
    }

    fn resize(&mut self, request: &Value) -> Result<Value> {
        use windows::Win32::UI::WindowsAndMessaging::{SetWindowPos, SWP_NOACTIVATE, SWP_NOZORDER};
        let hwnd = self.target_hwnd(request)?;
        let cur = self.rect(hwnd)?;
        let x = request.get("x").and_then(Value::as_i64).unwrap_or(cur[0] as i64) as i32;
        let y = request.get("y").and_then(Value::as_i64).unwrap_or(cur[1] as i64) as i32;
        let width = request.get("width").and_then(Value::as_i64).unwrap_or(cur[2] as i64) as i32;
        let height = request.get("height").and_then(Value::as_i64).unwrap_or(cur[3] as i64) as i32;
        if width < 50 || height < 50 {
            bail!("refusing resize below 50x50 (got {width}x{height})");
        }
        unsafe {
            SetWindowPos(hwnd, None, x, y, width, height, SWP_NOZORDER | SWP_NOACTIVATE)
                .map_err(|e| anyhow!("SetWindowPos: {e}"))?;
        }
        Ok(json!({"ok": true, "action": "resize", "rect": [x, y, width, height]}))
    }

    fn close(&mut self, request: &Value) -> Result<Value> {
        use windows::Win32::UI::WindowsAndMessaging::{GetWindowThreadProcessId, PostMessageW, WM_CLOSE};
        use windows::Win32::Foundation::{LPARAM, WPARAM};
        if !request.get("confirm").and_then(Value::as_bool).unwrap_or(false) {
            bail!("close requires confirm=true (Always-Confirm policy)");
        }
        let hwnd = self.target_hwnd(request)?;
        let mut owner = 0u32;
        let _ = unsafe { GetWindowThreadProcessId(hwnd, Some(&mut owner)) };
        let _ = unsafe { PostMessageW(hwnd, WM_CLOSE, WPARAM(0), LPARAM(0)) };
        for _ in 0..30 {
            if !crate::win::is_window_alive(hwnd) {
                return Ok(json!({"ok": true, "action": "close", "detail": "window closed gracefully"}));
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let mut pid = 0u32;
        let _ = unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
        // Only a window that still belongs to the process that was asked may be
        // force-closed: the handle value can pass to a new window the moment
        // the old one is destroyed.
        if pid == 0 || pid != owner {
            return Ok(json!({"ok": true, "action": "close", "detail": "window closed gracefully"}));
        }
        let killed = crate::win::kill_process_tree(pid);
        Ok(json!({"ok": true, "action": "close", "detail": format!("window did not close in 3s; force-terminated {killed} process(es)")}))
    }

    fn browser(&mut self, request: &Value) -> Result<Value> {
        let method = request.get("method").and_then(Value::as_str).ok_or_else(|| anyhow!("method required"))?;
        let params = request.get("params").cloned().unwrap_or_else(|| json!({}));
        let result = crate::browser::call_json(method, &params)?;
        Ok(json!({"ok": true, "action": "browser", "result": result}))
    }

    fn click_point(&self, request: &Value, hwnd: HWND) -> Result<(i32, i32)> {
        let xp = request.get("x_pct").and_then(Value::as_i64);
        let yp = request.get("y_pct").and_then(Value::as_i64);
        if let (Some(xp), Some(yp)) = (xp, yp) {
            if !(0..=1000).contains(&xp) || !(0..=1000).contains(&yp) {
                bail!("x_pct/y_pct must be within 0..=1000");
            }
            let [rx, ry, rw, rh] = crate::win::window_rect(hwnd)?;
            return Ok((
                rx + (xp as i64 * rw as i64 / 1000) as i32,
                ry + (yp as i64 * rh as i64 / 1000) as i32,
            ));
        }
        let x = request.get("x").and_then(Value::as_i64).ok_or_else(|| anyhow!("x or x_pct required"))? as i32;
        let y = request.get("y").and_then(Value::as_i64).ok_or_else(|| anyhow!("y or y_pct required"))? as i32;
        Ok((x, y))
    }

    fn target_hwnd(&self, request: &Value) -> Result<HWND> {
        if let Some(hwnd) = request.get("hwnd").and_then(Value::as_i64) {
            if hwnd > 0 {
                return Ok(HWND(hwnd as *mut _));
            }
        }
        if let Some(sel) = request.get("window").and_then(Value::as_str) {
            if !sel.trim().is_empty() {
                return crate::win::resolve_window(sel);
            }
        }
        if let Some(id) = request.get("observation_id").and_then(Value::as_str) {
            if let Some(obs) = self.state.observations.get(id) {
                if obs.hwnd > 0 {
                    return Ok(HWND(obs.hwnd as *mut _));
                }
            }
        }
        let hwnd = crate::win::foreground_hwnd();
        if hwnd.0.is_null() {
            bail!("no target window");
        }
        Ok(hwnd)
    }

    fn resolve_observation(&self, request: &Value, hwnd: HWND) -> Result<&Observation> {
        if let Some(id) = request.get("observation_id").and_then(Value::as_str) {
            let obs = self.state.observations.get(id)
                .ok_or_else(|| anyhow!("observation {id} not found"))?;
            if obs.hwnd != 0 && obs.hwnd != hwnd.0 as isize {
                bail!("observation {id} belongs to another window; re-observe the target");
            }
            return Ok(obs);
        }
        let key = hwnd.0 as isize;
        let id = self.state.last_by_hwnd.get(&key)
            .or(self.state.last.as_ref())
            .ok_or_else(|| anyhow!("no observation for this window; call observe first"))?;
        self.state.observations.get(id)
            .ok_or_else(|| anyhow!("observation {id} not found"))
    }

    fn window_json(&self, hwnd: HWND) -> Result<Value> {
        let info = crate::win::snapshot_window(hwnd)
            .ok_or_else(|| anyhow!("window is no longer available"))?;
        Ok(json!({
            "hwnd": info.hwnd,
            "title": info.title,
            "class": info.class,
            "pid": info.pid,
            "process": info.process,
            "rect": info.rect,
        }))
    }

    fn rect(&self, hwnd: HWND) -> Result<[i32; 4]> {
        crate::win::window_rect(hwnd)
    }

    fn trim_observations(&mut self) {
        // Evict in insertion order, not by randomized HashMap iteration. The
        // previous `keys().next()` could delete the observation just created,
        // making the very next index action fail with "not found".
        while self.state.observations.len() > MAX_OBSERVATIONS {
            let Some(oldest) = self.state.observation_order.pop_front() else { break; };
            self.state.observations.remove(&oldest);
            self.state.last_by_hwnd.retain(|_, id| id != &oldest);
            if self.state.last.as_ref() == Some(&oldest) {
                self.state.last = None;
            }
        }
    }

    fn audit(&self, request: &Value, response: &Value) {
        let path = crate::util::ensure_data_dir()
            .join("cache")
            .join("python-host-audit.jsonl");
        let entry = json!({
            "ts": crate::util::now_iso(),
            "pid": std::process::id(),
            "op": request.get("op").and_then(Value::as_str).unwrap_or("?"),
            "ok": response.get("ok").and_then(Value::as_bool).unwrap_or(false),
            "window": request.get("window"),
            "hwnd": request.get("hwnd"),
            "index": request.get("index"),
            "keys": request.get("keys"),
            "chars": request.get("text").and_then(Value::as_str).map(|s| s.chars().count()),
            "method": request.get("method"),
            "error": response.get("error").and_then(Value::as_str),
        });
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
            let _ = writeln!(f, "{}", serde_json::to_string(&entry).unwrap_or_default());
        }
    }
}
