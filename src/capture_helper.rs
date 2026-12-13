// capture_helper.rs — keep WGC/PrintWindow capture in a reusable child process.
// A crashing GPU/WGC provider then takes down the helper, not the CLI or daemon;
// the next capture restarts it. Protocol is one JSON line each way.
use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::os::windows::process::CommandExt;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;

use crate::capture::Shot;

static RESTARTS: AtomicU64 = AtomicU64::new(0);
static LAST_USED_HELPER: AtomicBool = AtomicBool::new(false);
static HELPER: Mutex<Option<Helper>> = Mutex::new(None);

struct Helper {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

pub fn enabled() -> bool {
    !crate::util::env_truthy("CUA_CAPTURE_INPROC")
}

fn encode_b64(bytes: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for c in bytes.chunks(3) {
        let n = (c[0] as u32) << 16
            | (*c.get(1).unwrap_or(&0) as u32) << 8
            | *c.get(2).unwrap_or(&0) as u32;
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        out.push(if c.len() > 1 { T[(n >> 6) as usize & 63] as char } else { '=' });
        out.push(if c.len() > 2 { T[n as usize & 63] as char } else { '=' });
    }
    out
}

fn decode_b64(s: &str) -> Result<Vec<u8>> {
    let mut map = [255u8; 256];
    for (i, b) in b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/"
        .iter()
        .enumerate()
    {
        map[*b as usize] = i as u8;
    }
    let clean: Vec<u8> = s.bytes().filter(|b| *b != b'\n' && *b != b'\r').collect();
    let mut out = Vec::with_capacity(clean.len() / 4 * 3);
    for c in clean.chunks(4) {
        if c.len() < 4 {
            break;
        }
        let mut n = 0u32;
        let mut pad = 0;
        for (i, b) in c.iter().enumerate() {
            if *b == b'=' {
                pad += 1;
                n <<= 6;
            } else {
                let v = map[*b as usize];
                if v == 255 {
                    bail!("invalid base64 from capture helper");
                }
                n = (n << 6) | v as u32;
            }
            let _ = i;
        }
        out.push((n >> 16) as u8);
        if pad < 2 {
            out.push((n >> 8) as u8);
        }
        if pad < 1 {
            out.push(n as u8);
        }
    }
    Ok(out)
}

fn spawn() -> Result<Helper> {
    let exe = std::env::current_exe()?;
    let mut child = Command::new(exe)
        .arg("__capture-helper")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(0x0800_0000)
        .spawn()
        .context("spawn capture helper")?;
    // A helper that outlives its parent would keep a capture session and a GPU
    // resource alive with nobody reading it. The job makes the kernel clean up.
    let _ = crate::job::adopt(&child);
    let stdin = child.stdin.take().ok_or_else(|| anyhow!("helper stdin"))?;
    let stdout = BufReader::new(child.stdout.take().ok_or_else(|| anyhow!("helper stdout"))?);
    RESTARTS.fetch_add(1, Ordering::Relaxed);
    Ok(Helper { child, stdin, stdout })
}

fn map_status(s: &str) -> &'static str {
    match s {
        "captured" => "captured",
        "suspected_black" => "suspected_black",
        "no_pixels" => "no_pixels",
        _ => "capture_failed",
    }
}

fn map_source(s: &str) -> &'static str {
    match s {
        "wgc" => "wgc",
        "gdi" => "gdi",
        _ => "printwindow",
    }
}

fn call(hwnd: isize, client_only: bool) -> Result<Shot> {
    let mut guard = HELPER.lock().map_err(|_| anyhow!("capture helper mutex poisoned"))?;
    if guard.is_none() {
        *guard = Some(spawn()?);
    }
    let req = json!({"op": "shot", "hwnd": hwnd, "client_only": client_only});
    let mut retry = true;
    loop {
        let h = guard.as_mut().unwrap();
        let write = h
            .stdin
            .write_all(format!("{req}\n").as_bytes())
            .and_then(|_| h.stdin.flush());
        if let Err(e) = write {
            if retry {
                retry = false;
                let _ = h.child.kill();
                *guard = Some(spawn()?);
                continue;
            }
            return Err(anyhow!("capture helper write: {e}"));
        }
        let mut line = String::new();
        match h.stdout.read_line(&mut line) {
            Ok(0) => {
                if retry {
                    retry = false;
                    let _ = h.child.kill();
                    *guard = Some(spawn()?);
                    continue;
                }
                return Err(anyhow!("capture helper exited"));
            }
            Ok(_) => {}
            Err(e) => {
                if retry {
                    retry = false;
                    let _ = h.child.kill();
                    *guard = Some(spawn()?);
                    continue;
                }
                return Err(anyhow!("capture helper read: {e}"));
            }
        }
        let v: Value = serde_json::from_str(line.trim()).context("helper response")?;
        if v["ok"].as_bool() != Some(true) {
            bail!(
                "{}",
                v["error"].as_str().unwrap_or("capture helper failed")
            );
        }
        let rgba = decode_b64(v["rgba"].as_str().unwrap_or(""))?;
        return Ok(Shot {
            width: v["width"].as_u64().unwrap_or(0) as u32,
            height: v["height"].as_u64().unwrap_or(0) as u32,
            rgba,
            rendered: v["rendered"].as_bool().unwrap_or(false),
            status: map_status(v["status"].as_str().unwrap_or("capture_failed")),
            source: map_source(v["source"].as_str().unwrap_or("printwindow")),
        });
    }
}

/// Try the isolated helper; a helper failure falls back to in-process capture
/// so screenshots keep working when a policy blocks child processes.
pub fn shot_window(hwnd: windows::Win32::Foundation::HWND, client_only: bool) -> Result<Shot> {
    if enabled() {
        match call(hwnd.0 as isize, client_only) {
            Ok(shot) => {
                LAST_USED_HELPER.store(true, Ordering::Relaxed);
                return Ok(shot);
            }
            Err(e) => {
                LAST_USED_HELPER.store(false, Ordering::Relaxed);
                eprintln!("warning: isolated capture helper failed ({e}); using in-process capture");
            }
        }
    }
    LAST_USED_HELPER.store(false, Ordering::Relaxed);
    crate::capture::shot_window_direct(hwnd, client_only)
}

pub fn last_used_helper() -> bool {
    LAST_USED_HELPER.load(Ordering::Relaxed)
}

pub fn health() -> Value {
    let mut guard = HELPER.lock().ok();
    let alive = guard
        .as_mut()
        .and_then(|g| g.as_mut())
        .map(|h| h.child.try_wait().ok().flatten().is_none())
        .unwrap_or(false);
    json!({
        "enabled": enabled(),
        "running": alive,
        "starts": RESTARTS.load(Ordering::Relaxed),
        "last_capture_used_helper": LAST_USED_HELPER.load(Ordering::Relaxed),
    })
}

pub fn shutdown() {
    if let Ok(mut guard) = HELPER.lock() {
        if let Some(mut h) = guard.take() {
            let _ = h.stdin.write_all(b"{\"op\":\"quit\"}\n");
            let _ = h.child.kill();
            let _ = h.child.wait();
        }
    }
}

/// Helper process entry point. Reads one request per line and reports either a
/// captured frame or a structured error. Never recursion: direct capture only.
pub fn serve() -> Result<i32> {
    use std::io::BufRead;
    let stdin = std::io::stdin();
    let mut out = std::io::stdout();
    for line in stdin.lock().lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let req: Value = match serde_json::from_str(&line) {
            Ok(v) => v,
            Err(e) => {
                let _ = writeln!(out, "{}", json!({"ok": false, "error": format!("bad JSON: {e}")}));
                let _ = out.flush();
                continue;
            }
        };
        if req["op"].as_str() == Some("quit") {
            break;
        }
        let hwnd = req["hwnd"].as_i64().unwrap_or(0) as isize;
        let client_only = req["client_only"].as_bool().unwrap_or(false);
        let h = windows::Win32::Foundation::HWND(hwnd as *mut _);
        match crate::capture::shot_window_direct(h, client_only) {
            Ok(shot) => {
                let resp = json!({
                    "ok": true,
                    "width": shot.width,
                    "height": shot.height,
                    "rendered": shot.rendered,
                    "status": shot.status,
                    "source": shot.source,
                    "rgba": encode_b64(&shot.rgba),
                });
                let _ = writeln!(out, "{resp}");
            }
            Err(e) => {
                let _ = writeln!(out, "{}", json!({"ok": false, "error": format!("{e:#}")}));
            }
        }
        let _ = out.flush();
    }
    Ok(0)
}
