use std::io::{ErrorKind, Read, Write};
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Mutex, OnceLock};
use std::thread;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde_json::{json, Value};
use windows::Win32::System::RemoteDesktop::WTSGetChildSessionId;

use crate::rdp::{FocusRect, RdpEvent};

#[derive(Clone, Debug)]
pub struct WgcStream {
    pub path: String,
    pub width: u32,
    pub height: u32,
    pub origin_x: i32,
    pub origin_y: i32,
}

static AGENT_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

fn agent_lock() -> &'static Mutex<()> {
    AGENT_LOCK.get_or_init(|| Mutex::new(()))
}

pub fn agent_pipe() -> Result<String> {
    let mut session_id = 0u32;
    let ok = unsafe { WTSGetChildSessionId(&mut session_id) }.as_bool();
    if !ok || session_id == 0 {
        bail!("not running inside a child session");
    }
    Ok(format!(r"\\.\pipe\cua-child-agent-{session_id}"))
}

pub fn session_id() -> Result<u32> {
    let mut session_id = 0u32;
    let ok = unsafe { WTSGetChildSessionId(&mut session_id) }.as_bool();
    if !ok || session_id == 0 {
        bail!("not running inside a child session");
    }
    Ok(session_id)
}

fn agent_call(request: &Value) -> Result<Value> {
    let _guard = agent_lock().lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let pipe = agent_pipe()?;
    let mut client = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&pipe)
        .with_context(|| format!("open child agent pipe {pipe}"))?;
    client.write_all(serde_json::to_string(request)?.as_bytes())?;
    client.flush()?;
    let mut buffer = vec![0u8; 64 * 1024];
    let read = client.read(&mut buffer)?;
    if read == 0 {
        bail!("child agent closed the pipe");
    }
    serde_json::from_slice(&buffer[..read]).context("decode child agent response")
}

pub fn foreground_window() -> Result<(isize, String)> {
    let value = agent_call(&json!({ "op": "foreground" }))?;
    if !value.get("ok").and_then(Value::as_bool).unwrap_or(false) {
        bail!(
            "{}",
            value.get("error").and_then(Value::as_str).unwrap_or("no foreground application")
        );
    }
    let hwnd = value.get("hwnd").and_then(Value::as_i64).unwrap_or(0);
    if hwnd == 0 {
        bail!("foreground response has no hwnd");
    }
    Ok((
        hwnd as isize,
        value.get("title").and_then(Value::as_str).unwrap_or_default().to_owned(),
    ))
}

pub fn start_wgc(hwnd: isize, fps: u32) -> Result<WgcStream> {
    let value = agent_call(&json!({ "op": "wgc_start", "hwnd": hwnd, "fps": fps }))?;
    if !value.get("ok").and_then(Value::as_bool).unwrap_or(false) {
        bail!(
            "{}",
            value.get("error").and_then(Value::as_str).unwrap_or("WGC start failed")
        );
    }
    let origin = value.get("origin").and_then(Value::as_array);
    Ok(WgcStream {
        path: value.get("path").and_then(Value::as_str).context("WGC response has no path")?.to_owned(),
        width: value.get("width").and_then(Value::as_u64).unwrap_or(0) as u32,
        height: value.get("height").and_then(Value::as_u64).unwrap_or(0) as u32,
        origin_x: origin
            .and_then(|a| a.first())
            .and_then(Value::as_i64)
            .unwrap_or(0) as i32,
        origin_y: origin
            .and_then(|a| a.get(1))
            .and_then(Value::as_i64)
            .unwrap_or(0) as i32,
    })
}

pub fn stop_wgc() {
    let _ = agent_call(&json!({ "op": "wgc_stop" }));
}

pub fn open_edge() -> Result<Value> {
    let value = agent_call(&json!({ "op": "open_edge" }))?;
    if !value.get("ok").and_then(Value::as_bool).unwrap_or(false) {
        bail!(
            "{}",
            value.get("error").and_then(Value::as_str).unwrap_or("open_edge failed")
        );
    }
    Ok(value)
}

pub fn edge_status() -> Result<Value> {
    let value = agent_call(&json!({ "op": "edge_status" }))?;
    if !value.get("ok").and_then(Value::as_bool).unwrap_or(false) {
        bail!(
            "{}",
            value.get("error").and_then(Value::as_str).unwrap_or("edge status failed")
        );
    }
    Ok(value)
}

pub struct AppFocusWatcher {
    stop: Arc<AtomicBool>,
}

impl Drop for AppFocusWatcher {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

pub fn spawn(events: Sender<RdpEvent>, frame_width: u16, frame_height: u16) -> Result<AppFocusWatcher> {
    let mut session_id = 0u32;
    let ok = unsafe { WTSGetChildSessionId(&mut session_id) }.as_bool();
    if !ok || session_id == 0 {
        bail!("not running inside a child session");
    }

    let pipe = format!(r"\\.\pipe\cua-child-agent-{session_id}");
    let stop = Arc::new(AtomicBool::new(false));
    let stop_thread = Arc::clone(&stop);
    thread::Builder::new()
        .name("cua-app-focus".to_owned())
        .spawn(move || {
            let mut last: Option<FocusRect> = None;
            let mut last_error = String::new();
            let mut launched = false;
            let mut startup_at = std::time::Instant::now();
            while !stop_thread.load(Ordering::Relaxed) {
                let result = query(&pipe, frame_width, frame_height);
                let mut error = String::new();
                let next = match result {
                    Ok(focus) => focus,
                    Err(cause) => {
                        let missing = cause
                            .downcast_ref::<std::io::Error>()
                            .map(|io| io.kind() == ErrorKind::NotFound)
                            .unwrap_or(false);
                        if missing && !launched && startup_at.elapsed() > Duration::from_millis(700) {
                            launched = true;
                            startup_at = std::time::Instant::now();
                            if let Err(launch_error) = launch_agent(session_id) {
                                error = format!("Child agent could not be started: {launch_error}");
                            } else {
                                error = "Starting the child agent".to_owned();
                            }
                        } else if missing && launched {
                            error = if startup_at.elapsed() > Duration::from_secs(8) {
                                "Child agent is not responding. App focus needs cua.exe beside the viewer."
                                    .to_owned()
                            } else {
                                "Starting the child agent".to_owned()
                            };
                        } else if !missing {
                            error = format!("App focus probe failed: {cause}");
                        }
                        None
                    }
                };
                if error != last_error {
                    let _ = events.send(RdpEvent::AppFocusError(error.clone()));
                    last_error = error;
                }
                let changed = match (&last, &next) {
                    (Some(a), Some(b)) => {
                        a.left != b.left
                            || a.top != b.top
                            || a.width != b.width
                            || a.height != b.height
                    }
                    (None, Some(_)) | (Some(_), None) => true,
                    (None, None) => false,
                };
                if changed {
                    let _ = events.send(RdpEvent::AppFocus(next.clone()));
                }
                last = next;
                thread::sleep(Duration::from_millis(320));
            }
        })
        .context("spawn app-focus watcher")?;

    Ok(AppFocusWatcher { stop })
}

fn launch_agent(session_id: u32) -> Result<()> {
    let cua_exe = find_cua_exe().context("cua.exe was not found beside the viewer")?;
    let data_dir = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .map(|path| path.join("cua"))
        .unwrap_or_default();
    let arguments = format!("__agent --data-dir \"{}\"", data_dir.display());
    launch_in_session(session_id, &cua_exe, &arguments)
}

/// Start a detached process in the child session through Task Scheduler.
/// Task Scheduler is the only non-elevated way to cross the session boundary
/// without an interactive logon.
pub fn launch_in_session(session_id: u32, exe: &std::path::Path, arguments: &str) -> Result<()> {
    let working_dir = exe
        .parent()
        .map(PathBuf::from)
        .unwrap_or_default();
    let script = task_script(exe, arguments, &working_dir, session_id);
    let output = Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-WindowStyle",
            "Hidden",
            "-Command",
            &script,
        ])
        .creation_flags(0x0800_0000)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .context("start child-session task")?;
    if !output.status.success() {
        let reason = String::from_utf8_lossy(&output.stderr);
        bail!("task scheduler rejected the child process: {}", reason.trim());
    }
    Ok(())
}

pub fn find_cua_exe() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("CUA_AGENT_EXE") {
        let path = PathBuf::from(path);
        if path.is_file() {
            return Some(path);
        }
    }
    let sibling = std::env::current_exe().ok().and_then(|path| path.parent().map(PathBuf::from))?;
    // The installed bin directory may keep an older long-running cua.exe for the
    // browser bridge; a matching cua-agent.exe beside the viewer is preferred so
    // the child-agent protocol always comes from the same build as the viewer.
    for name in ["cua-agent.exe", "cua.exe"] {
        let candidate = sibling.join(name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn ps_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "''"))
}

fn task_script(
    exe_path: &std::path::Path,
    arguments: &str,
    working_dir: &std::path::Path,
    session_id: u32,
) -> String {
    let exe = ps_quote(&exe_path.display().to_string());
    let args = ps_quote(arguments);
    let cwd = ps_quote(&working_dir.display().to_string());
    format!(
        r#"
$ErrorActionPreference = 'Stop'
$svc = New-Object -ComObject Schedule.Service
$svc.Connect()
$root = $svc.GetFolder('\')
$name = 'cua-child-agent-' + [guid]::NewGuid().ToString('N')
$user = $env:USERDOMAIN + '\' + $env:USERNAME
$def = $svc.NewTask(0)
$def.RegistrationInfo.Author = 'cua'
$def.Settings.Enabled = $true
$def.Settings.Hidden = $true
$def.Settings.AllowDemandStart = $true
$def.Settings.StartWhenAvailable = $true
$def.Settings.DisallowStartIfOnBatteries = $false
$def.Settings.StopIfGoingOnBatteries = $false
$def.Settings.ExecutionTimeLimit = 'PT0S'
$def.Principal.UserId = $user
$def.Principal.LogonType = 3
$def.Principal.RunLevel = 0
$action = $def.Actions.Create(0)
$action.Path = {exe}
$action.Arguments = {args}
$action.WorkingDirectory = {cwd}
$null = $root.RegisterTaskDefinition($name, $def, 2, $user, $null, 3, $null)
try {{
    $task = $root.GetTask($name)
    $null = $task.RunEx($null, 4, {session_id}, $null)
}} finally {{
    try {{ $root.DeleteTask($name, 0) }} catch {{ }}
}}
"#
    )
}

fn query(_pipe: &str, frame_width: u16, frame_height: u16) -> Result<Option<FocusRect>> {
    let value = agent_call(&json!({ "op": "foreground" }))?;
    if !value.get("ok").and_then(|v| v.as_bool()).unwrap_or(false) {
        return Ok(None);
    }
    let rect = value
        .get("rect")
        .and_then(|v| v.as_array())
        .context("foreground response has no rect")?;
    if rect.len() != 4 {
        bail!("foreground rect must have four values");
    }
    let values: Vec<i64> = rect
        .iter()
        .filter_map(|v| v.as_i64())
        .collect();
    if values.len() != 4 {
        bail!("foreground rect has non-numeric values");
    }
    let left = values[0];
    let top = values[1];
    let width = values[2];
    let height = values[3];
    if width < 64 || height < 64 || left < 0 || top < 0 {
        return Ok(None);
    }

    let desktop = value
        .get("desktop")
        .and_then(|v| v.as_array())
        .map(|values| {
            let width = values.first().and_then(|v| v.as_i64()).unwrap_or(0);
            let height = values.get(1).and_then(|v| v.as_i64()).unwrap_or(0);
            (width, height)
        })
        .unwrap_or((i64::from(frame_width), i64::from(frame_height)));
    let scale_x = if desktop.0 > 0 {
        f64::from(frame_width) / desktop.0 as f64
    } else {
        1.0
    };
    let scale_y = if desktop.1 > 0 {
        f64::from(frame_height) / desktop.1 as f64
    } else {
        1.0
    };

    // DWM's extended frame includes a transparent resize border; trim it so the
    // viewer never shows a strip of desktop around the captured application.
    let trim_top = (10.0 * scale_y).round() as i64;
    let trim_side = (2.0 * scale_x).round() as i64;
    let left = (left as f64 * scale_x).round() as i64 + trim_side;
    let top = (top as f64 * scale_y).round() as i64 + trim_top;
    let width = ((width as f64 * scale_x).round() as i64 - trim_side * 2).max(1);
    let height = ((height as f64 * scale_y).round() as i64 - trim_top - trim_side).max(1);
    if width < 64 || height < 64 {
        return Ok(None);
    }

    Ok(Some(FocusRect {
        hwnd: value.get("hwnd").and_then(Value::as_i64).unwrap_or(0) as isize,
        left: left.clamp(0, i64::from(frame_width.saturating_sub(32))) as u16,
        top: top.clamp(0, i64::from(frame_height.saturating_sub(32))) as u16,
        width: width
            .min(i64::from(frame_width.saturating_sub(left.max(0) as u16)))
            .max(1) as u16,
        height: height
            .min(i64::from(frame_height.saturating_sub(top.max(0) as u16)))
            .max(1) as u16,
        title: value
            .get("title")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_owned(),
        process: value
            .get("process")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_owned(),
    }))
}
