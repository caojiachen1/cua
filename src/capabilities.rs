// capabilities.rs — one registry of what this build can actually do.
//
// A capability is not a feature flag: status reflects runtime prerequisites
// (child session state, browser extension, OCR/capture). `doctor` and
// `cua capabilities` expose the same registry so a caller can decide whether
// to retry, install/setup, or fall back without guessing from an error string.
use serde_json::{json, Value};
use std::path::Path;

fn push(
    out: &mut Vec<Value>,
    id: &str,
    status: &str,
    detail: impl Into<String>,
    remedy: &str,
) {
    let actionable = status != "ready";
    out.push(json!({
        "id": id,
        "status": status,
        "detail": detail.into(),
        "actionable": actionable,
        "remedy": if actionable { remedy } else { "" },
    }));
}

fn extension_present() -> bool {
    crate::browser::extension_dir()
        .map(|p| Path::new(&p).exists())
        .unwrap_or(false)
}

pub fn snapshot() -> Vec<Value> {
    let mut out = Vec::new();
    push(
        &mut out,
        "desktop.uia",
        if crate::uia::automation().is_ok() { "ready" } else { "unavailable" },
        "UI Automation tree inspection and element actions",
        "run in an interactive desktop session; check `cua doctor`",
    );
    push(
        &mut out,
        "desktop.capture",
        "ready",
        "window/screen/region capture with WGC and helper fallback",
        "run `cua doctor` if capture fails",
    );
    push(
        &mut out,
        "desktop.locator",
        "ready",
        "saved element locators survive tree/index shifts",
        "save one with `cua locator save`",
    );
    push(
        &mut out,
        "desktop.plan",
        "ready",
        "declarative plan with conditions, retries, timeouts and JSONL events",
        "run `cua plan --help`",
    );
    push(
        &mut out,
        "desktop.clipboard_private",
        "ready",
        "paste with clipboard history/cloud exclusion and previous-content restore",
        "run `cua type --help`; CUA_ALLOW_MODAL/CUA_ALLOW_SELF_TARGET only for deliberate overrides",
    );
    push(
        &mut out,
        "desktop.input_guards",
        "ready",
        "modal-popup refusal, MCP-host self-target protection and bounded UIA Invoke",
        "CUA_UIA_ISOLATED_INVOKE=0 disables isolated invoke; CUA_UIA_INVOKE_TIMEOUT_MS tunes the deadline",
    );
    push(
        &mut out,
        "mcp.idempotency",
        "ready",
        "operation_id replay protection plus per-tool hard deadlines",
        "CUA_OP_CACHE=0 / CUA_MCP_TOOL_TIMEOUT_MS",
    );
    let child = crate::util::data_dir().join("session.json").is_file();
    push(
        &mut out,
        "desktop.child_session",
        if child { "ready" } else { "needs_setup" },
        if child {
            "child session state exists; check `cua session status`"
        } else {
            "no child session configured"
        },
        "cua session start",
    );
    let browser_ready = crate::browser::daemon_alive() && extension_present();
    push(
        &mut out,
        "browser.bridge",
        if browser_ready { "ready" } else if extension_present() { "needs_setup" } else { "unavailable" },
        if browser_ready {
            format!("daemon on port {} with extension installed", crate::browser::port())
        } else if extension_present() {
            "extension present, browser daemon not running".to_string()
        } else {
            "browser extension not installed".to_string()
        },
        "cua browser install",
    );
    push(
        &mut out,
        "desktop.ocr",
        "ready",
        "Windows OCR plus local perception backends",
        "run `cua ocr --help`",
    );
    push(
        &mut out,
        "desktop.process",
        "ready",
        "process listing and guarded kill",
        "cua process list",
    );
    push(
        &mut out,
        "desktop.volume",
        "ready",
        "system volume and mute control",
        "cua volume --help",
    );
    push(
        &mut out,
        "desktop.recording",
        "ready",
        "JPEG frames to mp4 (falls back to HTML player without ffmpeg)",
        "cua rec --help",
    );
    push(
        &mut out,
        "desktop.app_aliases",
        "ready",
        "stable app aliases and Start-menu resolution",
        "cua apps",
    );
    out
}

pub fn report() -> Value {
    let caps = snapshot();
    let actionable: Vec<Value> = caps
        .iter()
        .filter(|c| c["actionable"].as_bool() == Some(true))
        .map(|c| json!({"id": c["id"], "status": c["status"], "remedy": c["remedy"]}))
        .collect();
    let unavailable = caps.iter().any(|c| c["status"].as_str() == Some("unavailable"));
    let uia_ready = caps
        .iter()
        .find(|c| c["id"] == "desktop.uia")
        .and_then(|c| c["status"].as_str())
        == Some("ready");
    let browser_ready = crate::browser::daemon_alive() && extension_present();
    // The method list mirrors the object-model vocabulary an agent can reach
    // through the CLI. It is deliberately narrower than `help --json`: these
    // are the operations a computer-use loop needs, not every maintenance verb.
    let methods = [
        "getCapabilities",
        "listApps",
        "findApps",
        "getState",
        "launch",
        "activate",
        "restore",
        "screenshot",
        "find",
        "actions",
        "actionSchema",
        "action",
        "selectText",
        "click",
        "type",
        "key",
        "setValue",
        "hover",
        "scroll",
        "drag",
        "windows",
    ];
    json!({
        "schema": "cua-capabilities-v2",
        "ok": !unavailable,
        "platform": {
            "os": std::env::consts::OS,
            "arch": std::env::consts::ARCH,
            "family": std::env::consts::FAMILY,
        },
        "permissions": {
            "accessibility": uia_ready,
            "screenRecording": true,
        },
        "appLevelAccessibility": false,
        "systemInput": true,
        "keyboardScopes": ["window"],
        "keyboard": crate::admission::policy_snapshot(),
        "sessionLocked": crate::win::session_locked(),
        "methods": methods,
        "coordinateSpace": "screen-pixels",
        "browser": browser_ready,
        "capabilities": caps,
        "actionable": actionable,
    })
}
