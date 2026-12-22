//! Host-pipe compatibility for the native viewer.
//!
//! The .NET host used to own `session.json` and a named pipe, which is what
//! `cua session status/view/hide/takeover/release/stop` talk to. The native
//! viewer keeps that contract: it serves the same JSON requests, publishes the
//! same state file, and forwards the handful of UI operations through a
//! channel to the window thread.

use std::ffi::c_void;
use std::fs::File;
use std::io::{Read, Write};
use std::os::windows::io::{AsRawHandle, FromRawHandle, RawHandle};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread;

use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::Storage::FileSystem::PIPE_ACCESS_DUPLEX;
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_MESSAGE,
    PIPE_TYPE_MESSAGE, PIPE_WAIT,
};
use windows::core::PCWSTR;

pub struct HostRequest {
    pub command: HostCommand,
    pub deadline: std::time::Instant,
    pub applied: std::sync::mpsc::Sender<()>,
}

#[derive(Debug, Clone)]
pub enum HostCommand {
    View { view_only: bool },
    Hide,
    Takeover,
    Release,
    VncChild,
    Stop,
}

pub struct HostPipeHandle {
    name: String,
    state_path: PathBuf,
    snapshot: Arc<Mutex<Value>>,
}

impl HostPipeHandle {
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Merge a patch into the published state. Existing fields written by the
    /// legacy host (most importantly `child_owned`) are preserved.
    pub fn update(&self, patch: Value) {
        let mut snapshot = self.snapshot.lock().unwrap_or_else(|p| p.into_inner());
        merge_object(&mut snapshot, &patch);
        if let Err(error) = write_state(&self.state_path, &snapshot) {
            tracing::debug!(?error, "write session state");
        }
    }

    pub fn snapshot(&self) -> Value {
        self.snapshot
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }
}

fn merge_object(target: &mut Value, patch: &Value) {
    let (Some(target), Some(patch)) = (target.as_object_mut(), patch.as_object()) else {
        *target = patch.clone();
        return;
    };
    for (key, value) in patch {
        target.insert(key.clone(), value.clone());
    }
}

fn write_state(path: &Path, state: &Value) -> Result<()> {
    let text = serde_json::to_string_pretty(state)?;
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, text).context("write session state temp")?;
    std::fs::rename(&tmp, path).context("replace session state")?;
    Ok(())
}

fn read_existing(path: &Path) -> Value {
    std::fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .unwrap_or_else(|| json!({}))
}

/// Start the host-pipe server. The returned handle is cheap to clone and can be
/// used from the UI thread to update `session.json`.
pub fn start(
    name: String,
    data_dir: PathBuf,
    initial: Value,
    commands: std::sync::mpsc::Sender<HostRequest>,
) -> Result<HostPipeHandle> {
    let state_path = data_dir.join("session.json");
    let existing = read_existing(&state_path);
    let mut snapshot = existing;
    merge_object(&mut snapshot, &initial);

    let snapshot = Arc::new(Mutex::new(snapshot));
    let server_snapshot = Arc::clone(&snapshot);
    let server_name = name.clone();
    thread::Builder::new()
        .name("cua-host-pipe".to_owned())
        .spawn(move || pipe_loop(&server_name, server_snapshot, commands))
        .context("spawn host pipe server")?;

    let handle = HostPipeHandle {
        name,
        state_path,
        snapshot,
    };
    handle.update(json!({ "schema": "cua-session-v1" }));
    Ok(handle)
}

fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(std::iter::once(0)).collect()
}

fn pipe_loop(name: &str, snapshot: Arc<Mutex<Value>>, commands: std::sync::mpsc::Sender<HostRequest>) {
    let full = format!(r"\\.\pipe\{name}");
    let wide_name = wide(&full);
    let handle = unsafe {
        CreateNamedPipeW(
            PCWSTR::from_raw(wide_name.as_ptr()),
            PIPE_ACCESS_DUPLEX,
            PIPE_TYPE_MESSAGE | PIPE_READMODE_MESSAGE | PIPE_WAIT,
            1,
            256 * 1024,
            256 * 1024,
            0,
            None,
        )
    };
    if handle.is_invalid() {
        tracing::warn!(name, "create host pipe failed");
        return;
    }
    let mut file = unsafe { File::from_raw_handle(handle.0 as RawHandle) };
    loop {
        if let Err(error) = unsafe { ConnectNamedPipe(HANDLE(file.as_raw_handle()), None) } {
            // ERROR_PIPE_CONNECTED means a client arrived between
            // CreateNamedPipe and ConnectNamedPipe; it is already connected.
            if error.code().0 as u32 == 535 {
                // fall through and serve this client
            } else {
                tracing::debug!(?error, "host pipe connect");
                thread::sleep(std::time::Duration::from_millis(120));
                continue;
            }
        }
        let response = read_request(&mut file)
            .map(|body| handle_request(&body, &snapshot, &commands))
            .unwrap_or_else(|error| {
                json!({
                    "ok": false,
                    "schema": "cua-session-status-v1",
                    "error": format!("{error:#}")
                })
                .to_string()
            });
        let _ = file.write_all(response.as_bytes());
        let _ = file.write_all(b"\n");
        let _ = file.flush();
        let _ = unsafe { DisconnectNamedPipe(HANDLE(file.as_raw_handle())) };
    }
}

fn read_request(file: &mut File) -> Result<String> {
    let mut bytes = Vec::with_capacity(8192);
    let mut chunk = [0u8; 4096];
    loop {
        let read = file.read(&mut chunk).context("read host pipe request")?;
        if read == 0 {
            break;
        }
        bytes.extend_from_slice(&chunk[..read]);
        if bytes.contains(&b'\n') || bytes.len() > 8 * 1024 * 1024 {
            break;
        }
    }
    if bytes.is_empty() {
        bail!("empty host request");
    }
    String::from_utf8(bytes).map_err(|error| anyhow!("host request is not UTF-8: {error}"))
}

fn handle_request(
    body: &str,
    snapshot: &Arc<Mutex<Value>>,
    commands: &std::sync::mpsc::Sender<HostRequest>,
) -> String {
    let failure = |error: &str| json!({
        "ok": false, "schema": "cua-session-status-v1", "error": error
    }).to_string();
    let Ok(request) = serde_json::from_str::<Value>(body.trim()) else {
        return failure("invalid request");
    };
    let Some(op) = request.get("op").and_then(Value::as_str) else {
        return failure("missing op");
    };
    let mut command = None;
    match op {
        "ping" | "status" => {}
        "view" => {
            let view_only = request
                .get("view_only")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            command = Some(HostCommand::View { view_only });
        }
        "hide" => command = Some(HostCommand::Hide),
        "takeover" => command = Some(HostCommand::Takeover),
        "release" => command = Some(HostCommand::Release),
        "vnc.child" => command = Some(HostCommand::VncChild),
        "stop" => command = Some(HostCommand::Stop),
        _ => return failure("unknown op"),
    }
    if let Some(command) = command {
        // Enqueued is not applied. Wait for the window thread to publish
        // its new state, never holding the snapshot lock while it does so.
        let (applied, ack) = std::sync::mpsc::channel();
        let timeout = std::time::Duration::from_secs(2);
        let deadline = std::time::Instant::now() + timeout;
        if commands.send(HostRequest { command, deadline, applied }).is_err() {
            return failure("viewer unavailable");
        }
        if ack.recv_timeout(timeout).is_err() {
            return failure("viewer did not confirm the request; check session status");
        }
    }
    let mut status = snapshot.lock().unwrap_or_else(|p| p.into_inner()).clone();
    if let Some(object) = status.as_object_mut() {
        object.insert("ok".into(), json!(true));
        object.insert("schema".into(), json!("cua-session-status-v1"));
        object.insert("host_alive".into(), json!(true));
    }
    serde_json::to_string(&status).unwrap_or_else(|_| r#"{"ok":false}"#.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn view_defaults_to_observation_and_returns_published_state() {
        let snapshot = Arc::new(Mutex::new(json!({"view_only": false})));
        let state = snapshot.clone();
        let (tx, rx) = std::sync::mpsc::channel::<HostRequest>();
        let ui = thread::spawn(move || {
            for expected in [true, true, false] {
                let request = rx.recv().unwrap();
                let HostCommand::View { view_only } = request.command else { panic!() };
                state.lock().unwrap()["view_only"] = json!(view_only);
                request.applied.send(()).unwrap();
                assert_eq!(view_only, expected);
            }
        });
        for (body, expected) in [
            (r#"{"op":"view"}"#, true),
            (r#"{"op":"view","view_only":"false"}"#, true),
            (r#"{"op":"view","view_only":false}"#, false),
        ] {
            let response = handle_request(body, &snapshot, &tx);
            let status: Value = serde_json::from_str(&response).unwrap();
            assert_eq!(status["schema"], "cua-session-status-v1");
            assert_eq!(status["ok"], true);
            assert_eq!(status["view_only"], expected);
        }
        ui.join().unwrap();
    }

    #[test]
    fn malformed_requests_and_closed_viewer_never_report_success() {
        let state = Arc::new(Mutex::new(json!({})));
        let (tx, rx) = std::sync::mpsc::channel();
        drop(rx);
        for body in ["{", "{}", r#"{"op":"typo"}"#, r#"{"op":"takeover"}"#] {
            let result: Value = serde_json::from_str(&handle_request(body, &state, &tx)).unwrap();
            assert_eq!(result["ok"], false);
        }
    }
}
