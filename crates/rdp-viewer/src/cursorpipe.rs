//! Cursor telemetry from the child agent.
//!
//! `cua` writes `{"op":"cursor","x":..,"y":..,"click":true|false}` to
//! `\\.\pipe\cua-cursor-<session>` whenever automation moves or clicks. The
//! native viewer consumes the same stream and paints the pointer/ripple itself
//! instead of spawning the old always-on-top layered overlay windows.

use std::fs::File;
use std::io::Read;
use std::os::windows::io::{AsRawHandle, FromRawHandle, RawHandle};
use std::sync::mpsc::Sender;
use std::thread;

use anyhow::{Context, Result};
use serde_json::Value;
use windows::Win32::Foundation::HANDLE;
use windows::Win32::Storage::FileSystem::PIPE_ACCESS_DUPLEX;
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_MESSAGE,
    PIPE_TYPE_MESSAGE, PIPE_WAIT,
};
use windows::core::PCWSTR;

use crate::rdp::RdpEvent;

pub struct CursorPipeHandle {
    name: String,
}

impl CursorPipeHandle {
    pub fn name(&self) -> &str {
        &self.name
    }
}

pub fn start(session_id: u32, events: Sender<RdpEvent>) -> Result<CursorPipeHandle> {
    let name = format!("cua-cursor-{session_id}");
    let server_name = name.clone();
    thread::Builder::new()
        .name("cua-cursor-pipe".to_owned())
        .spawn(move || pipe_loop(&server_name, events))
        .context("spawn cursor pipe")?;
    Ok(CursorPipeHandle { name })
}

fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(std::iter::once(0)).collect()
}

fn pipe_loop(name: &str, events: Sender<RdpEvent>) {
    let full = format!(r"\\.\pipe\{name}");
    let wide_name = wide(&full);
    let handle = unsafe {
        CreateNamedPipeW(
            PCWSTR::from_raw(wide_name.as_ptr()),
            PIPE_ACCESS_DUPLEX,
            PIPE_TYPE_MESSAGE | PIPE_READMODE_MESSAGE | PIPE_WAIT,
            1,
            64 * 1024,
            64 * 1024,
            0,
            None,
        )
    };
    if handle.is_invalid() {
        tracing::warn!(name, "create cursor pipe failed");
        return;
    }
    let mut file = unsafe { File::from_raw_handle(handle.0 as RawHandle) };
    loop {
        let connected = unsafe { ConnectNamedPipe(HANDLE(file.as_raw_handle()), None) };
        if let Err(error) = connected {
            // ERROR_PIPE_CONNECTED means a client won the race; that is success.
            if error.code().0 as u32 != 535 {
                tracing::debug!(?error, "cursor pipe connect");
                thread::sleep(std::time::Duration::from_millis(150));
                continue;
            }
        }
        let mut bytes = Vec::new();
        let mut chunk = [0u8; 4096];
        while let Ok(read) = file.read(&mut chunk) {
            if read == 0 {
                break;
            }
            bytes.extend_from_slice(&chunk[..read]);
            if bytes.contains(&b'\n') {
                break;
            }
        }
        if let Ok(value) = serde_json::from_slice::<Value>(&bytes) {
            let op = value.get("op").and_then(Value::as_str).unwrap_or("cursor");
            if op == "cursor" {
                let x = value.get("x").and_then(Value::as_i64).unwrap_or(0) as i32;
                let y = value.get("y").and_then(Value::as_i64).unwrap_or(0) as i32;
                let click = value
                    .get("click")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
                    || value.get("down").and_then(Value::as_bool).unwrap_or(false);
                let _ = events.send(RdpEvent::AgentCursor { x, y, click });
            }
        }
        let _ = unsafe { DisconnectNamedPipe(HANDLE(file.as_raw_handle())) };
    }
}
