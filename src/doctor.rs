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

    // Canonical check list: stable ids, one status each, one actionable fix.
    // `ok` is the answer to "can this host drive a desktop at all"; individual
    // checks carry the degradations a caller may tolerate.
    let mut checks: Vec<Value> = Vec::new();
    let mut push = |id: &str, status: &str, detail: String, fix: &str| {
        let actionable = status != "ok";
        checks.push(json!({
            "id": id,
            "status": status,
            "detail": detail,
            "actionable": actionable,
            "remedy": if actionable && !fix.is_empty() { fix } else { "" },
            "fix": fix
        }));
    };
    push(
        "core",
        "ok",
        format!("cua {} on windows", env!("CARGO_PKG_VERSION")),
        "",
    );
    push(
        "daemon",
        if daemon["running"].as_bool() == Some(true) { "ok" } else { "degraded" },
        if daemon["running"].as_bool() == Some(true) {
            format!("resident executor pid {}", daemon["pid"])
        } else {
            "resident executor not running (commands fall back to one-shot)".into()
        },
        "cua host start",
    );
    push(
        "host",
        if host["running"].as_bool() == Some(true) { "ok" } else { "degraded" },
        if host["running"].as_bool() == Some(true) {
            "python host reachable".into()
        } else {
            "python host not running (`cua python` starts it on demand)".into()
        },
        "cua python status",
    );
    push(
        "uia",
        if uia { "ok" } else { "unavailable" },
        if uia { "UI Automation ready".into() } else { "UI Automation could not initialize".into() },
        "check that the process is running in an interactive session",
    );
    push(
        "capture",
        if capture["ok"].as_bool() == Some(true) { "ok" } else { "degraded" },
        if capture["ok"].as_bool() == Some(true) {
            format!("{} via {}", capture["source"].as_str().unwrap_or("?"), capture["capture_route"].as_str().unwrap_or("?"))
        } else {
            capture["error"].as_str().unwrap_or("capture failed").to_string()
        },
        "try `cua shot --screen`, then re-run doctor",
    );
    push(
        "browser_bridge",
        if browser["daemon"].as_bool() == Some(true) { "ok" } else { "degraded" },
        if browser["daemon"].as_bool() == Some(true) {
            format!("daemon on port {}", browser["port"])
        } else {
            "browser bridge daemon not running (only browser commands need it)".into()
        },
        "cua browser start",
    );
    let child = crate::session::child_session_id();
    push(
        "session",
        if child.is_some() { "ok" } else { "degraded" },
        match child {
            Some(id) => format!("running inside child session {id}"),
            None => "interactive session; desktop input is shared with the user".into(),
        },
        "use `cua child start` for isolated runs",
    );
    let lease_path = crate::lease::path();
    let lease_held = lease_path.is_file();
    push(
        "input_lease",
        if crate::lease::applies() && lease_held { "degraded" } else { "ok" },
        if !crate::lease::applies() {
            "disabled by CUA_NO_INPUT_LEASE".into()
        } else if lease_held {
            "another cua process holds the desktop input lease".into()
        } else {
            "free".into()
        },
        "wait for the other session or set CUA_NO_INPUT_LEASE=1",
    );
    let serve_up = crate::util::data_dir()
        .join("cache")
        .join("perception-serve.json")
        .is_file();
    push(
        "perception",
        if serve_up || crate::perception::serve::enabled() { "ok" } else { "degraded" },
        if serve_up {
            "resident perception service is up".into()
        } else if crate::perception::serve::enabled() {
            "perception runs in-process (service starts on first use)".into()
        } else {
            "perception service disabled by CUA_PERCEPTION_SERVE=0".into()
        },
        "cua perception serve",
    );
    push(
        "skills",
        if skills["drift"].as_bool() == Some(true) { "degraded" } else { "ok" },
        if skills["drift"].as_bool() == Some(true) {
            "installed skill version differs from this core".into()
        } else {
            "skill version matches".into()
        },
        "cua skill sync",
    );

    let ok = uia && capture["ok"].as_bool() == Some(true);
    let capabilities = crate::capabilities::snapshot();
    let actionable: Vec<Value> = capabilities
        .iter()
        .filter(|c| c["actionable"].as_bool() == Some(true))
        .map(|c| json!({"id": c["id"], "status": c["status"], "remedy": c["remedy"]}))
        .collect();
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
        "checks": checks,
        "capabilities": capabilities,
        "actionable": actionable,
        "problems": problems,
    }))
}

/// The stable subset for machine clients: `doctor --json` prints exactly this.
pub fn canonical(report: &Value) -> Value {
    json!({
        "schema": "cua-doctor-json-v1",
        "version": report["version"].clone(),
        "ok": report["ok"].clone(),
        "checks": report["checks"].clone(),
        "capabilities": report["capabilities"].clone(),
        "actionable": report["actionable"].clone(),
        "problems": report["problems"].clone(),
    })
}
