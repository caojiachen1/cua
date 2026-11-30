// doctor.rs — one-shot health report for the pieces that fail independently:
// resident executor, Python host, browser bridge, capture/UIA, skill version and
// elevation. Every check is best-effort and reported, never fatal.
use anyhow::Result;
use serde_json::{json, Value};
use std::path::Path;

fn pid_alive(pid: u32) -> bool {
    use windows::Win32::Foundation::{CloseHandle, STILL_ACTIVE};
    use windows::Win32::System::Threading::{
        GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    unsafe {
        let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return false;
        };
        let mut code = 0u32;
        let ok = GetExitCodeProcess(h, &mut code).is_ok();
        let _ = CloseHandle(h);
        ok && code == STILL_ACTIVE.0 as u32
    }
}

fn read_json(path: &Path) -> Option<Value> {
    let raw = std::fs::read(path).ok()?;
    serde_json::from_slice(&raw).ok()
}

pub fn run() -> Result<Value> {
    let mut problems = Vec::new();

    let daemon_meta = read_json(&crate::util::data_dir().join("cli-host.json"));
    let daemon = match &daemon_meta {
        Some(v) => {
            let pid = v["pid"].as_u64().unwrap_or(0) as u32;
            let alive = pid_alive(pid);
            if !alive {
                problems.push("resident executor metadata is stale (pid not running)".to_string());
            }
            json!({
                "running": alive,
                "pid": pid,
                "pipe": v["pipe"].clone(),
                "started": v["started"].clone(),
                "elevated": if alive { crate::perm::process(pid)["elevated"].clone() } else { Value::Null },
            })
        }
        None => json!({"running": false}),
    };

    let host = match crate::host::read_info() {
        Some(info) => json!({
            "running": crate::host::ping(&info),
            "pid": info.pid,
            "pipe": info.pipe,
        }),
        None => json!({"running": false}),
    };

    let browser = json!({
        "daemon": crate::browser::daemon_alive(),
        "port": crate::browser::port(),
        "extension": crate::browser::extension_dir().map(|p| p.to_string_lossy().to_string()),
    });

    let uia = crate::uia::automation().is_ok();
    if !uia {
        problems.push("UI Automation could not initialize".to_string());
    }

    let capture = {
        let fg = crate::win::foreground_hwnd();
        let has_window = crate::win::snapshot_window(fg).is_some();
        let result = if has_window {
            crate::capture::shot_window(fg, false)
        } else {
            crate::capture::shot_screen(false)
        };
        match result {
            Ok(shot) => json!({
                "ok": shot.status == "captured",
                "source": shot.source,
                "capture_route": if crate::capture_helper::last_used_helper() { "helper" } else { "inproc" },
                "status": shot.status,
                "width": shot.width,
                "height": shot.height,
            }),
            Err(e) => {
                problems.push(format!("capture failed: {e}"));
                json!({"ok": false, "error": e.to_string()})
            }
        }
    };
    let helper = crate::capture_helper::health();

    let skills = crate::skills::status();
    if skills["drift"].as_bool() == Some(true) {
        problems.push("installed skill version differs from this core; run `cua skill sync`".to_string());
    }

    let session = json!({
        "child_session_id": crate::session::child_session_id(),
    });

    let ok = uia && capture["ok"].as_bool() == Some(true);
    Ok(json!({
        "schema": "cua-doctor-v1",
        "ok": ok,
        "version": env!("CARGO_PKG_VERSION"),
        "exe": std::env::current_exe().map(|p| p.to_string_lossy().to_string()).unwrap_or_default(),
        "elevated": crate::win::is_elevated(),
        "data_dir": crate::util::data_dir().to_string_lossy(),
        "daemon": daemon,
        "host": host,
        "browser": browser,
        "uia": uia,
        "capture": capture,
        "capture_helper": helper,
        "permission": crate::perm::self_info(),
        "session": session,
        "skills": skills,
        "problems": problems,
    }))
}
