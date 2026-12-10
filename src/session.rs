// session.rs — Windows Child Session backend.
//
// The child session itself is hosted by `cua-session-host.exe` (RDP ActiveX +
// ConnectToChildSession). This module owns the CLI side: setup/start/stop,
// viewer control, and the `cua child ...` proxy to the `cua __agent` process
// that runs inside the child session. The child agent executes the normal cua
// commands, so every existing command works with one extra prefix.
use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, ERROR_PIPE_BUSY, GetLastError, HANDLE};
use windows::Win32::System::Pipes::CallNamedPipeW;
use windows::Win32::System::Threading::{
    INFINITE, OpenProcess, PROCESS_TERMINATE, TerminateProcess, WaitForSingleObject,
};
use windows::Win32::UI::Shell::{SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

use crate::SessionOp;

const HOST_PIPE: &str = "cua-session-host";
const CREATE_NEW_PROCESS_GROUP: u32 = 0x00000200;
const ERROR_CANCELLED: u32 = 1223;

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct SessionState {
    #[serde(default)]
    pub host_pid: u32,
    #[serde(default)]
    pub host_pipe: String,
    #[serde(default)]
    pub child_session_id: u32,
    #[serde(default)]
    pub agent_pipe: String,
    #[serde(default)]
    pub agent_ready: bool,
    #[serde(default)]
    pub connected: bool,
    #[serde(default)]
    pub viewer_visible: bool,
    #[serde(default)]
    pub view_only: bool,
    #[serde(default)]
    pub cua_exe: String,
    #[serde(default)]
    pub data_dir: String,
    #[serde(default)]
    pub started: String,
    #[serde(default)]
    pub last_error: String,
}

#[link(name = "wtsapi32")]
extern "system" {
    fn WTSIsChildSessionsEnabled(enabled: *mut i32) -> i32;
}

fn state_path() -> PathBuf {
    crate::util::ensure_data_dir().join("session.json")
}

fn setup_path() -> PathBuf {
    crate::util::ensure_data_dir().join("session-setup.json")
}

fn error_path() -> PathBuf {
    crate::util::ensure_data_dir().join("session-error.json")
}

fn load_state() -> Option<SessionState> {
    std::fs::read(state_path())
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
}

/// Patch fields in `session.json` without dropping fields the Rust struct does
/// not model (`child_owned`, cursor/viewer geometry, etc.).
fn patch_state(patch: Value) {
    let path = state_path();
    let mut state = load_json(&path).unwrap_or_else(|| serde_json::json!({}));
    if let (Some(target), Some(patch)) = (state.as_object_mut(), patch.as_object()) {
        for (key, value) in patch {
            target.insert(key.clone(), value.clone());
        }
    }
    if let Ok(text) = serde_json::to_string_pretty(&state) {
        let _ = std::fs::write(path, text);
    }
}

/// Session id of the running child session, when one exists. Used to reject
/// `cua session edge --sign-in`/`--delete-profile` from inside that session.
pub fn child_session_id() -> Option<u32> {
    load_state()
        .map(|s| s.child_session_id)
        .filter(|id| *id > 0)
}

fn load_json(path: &Path) -> Option<Value> {
    std::fs::read(path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
}

fn host_exe() -> Result<PathBuf> {
    if let Ok(p) = std::env::var("CUA_SESSION_HOST") {
        let p = PathBuf::from(p);
        if p.is_file() {
            return Ok(p);
        }
    }
    let current = std::env::current_exe().context("current_exe")?;
    let dir = current.parent().ok_or_else(|| anyhow!("cua.exe has no parent directory"))?;
    let p = dir.join("cua-session-host.exe");
    if p.is_file() {
        return Ok(p);
    }
    bail!(
        "cua-session-host.exe not found next to cua.exe ({}). Re-run install.ps1.",
        p.display()
    )
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn wts_enabled() -> Result<bool> {
    let mut enabled = 0i32;
    let ok = unsafe { WTSIsChildSessionsEnabled(&mut enabled) };
    if ok == 0 {
        let err = unsafe { GetLastError() };
        bail!("WTSIsChildSessionsEnabled failed (0x{:08x})", err.0);
    }
    Ok(enabled != 0)
}

/// Clipboard bridge to a live child session. The native viewer replaced the
/// RDP ActiveX (and its clipboard redirection), so the two logon sessions have
/// independent clipboards; these helpers restore the documented
/// shared-clipboard semantics over the agent pipe.
fn clipboard_bridge_request(body: Value) -> Result<Value> {
    let st = load_state().ok_or_else(|| anyhow!("no child session; run `cua session start`"))?;
    if st.agent_pipe.is_empty() || (!st.agent_ready && st.child_session_id == 0) {
        bail!("child agent is not ready; run `cua session status`");
    }
    let text = call_pipe(&st.agent_pipe, &serde_json::to_string(&body)?, 10_000)
        .with_context(|| format!("child agent pipe '{}'", st.agent_pipe))?;
    let v: Value = serde_json::from_str(&text).with_context(|| format!("bad agent response: {text}"))?;
    if let Some(err) = v["error"].as_str() {
        bail!("{err}");
    }
    Ok(v)
}

pub fn child_clipboard_get() -> Result<String> {
    let v = clipboard_bridge_request(json!({ "op": "clipboard_get" }))?;
    Ok(v["text"].as_str().unwrap_or("").to_string())
}

/// Returns false when there is no live child session (the caller then treats
/// the mirror as a no-op rather than a failure).
pub fn child_clipboard_set(text: &str) -> Result<bool> {
    let st = load_state();
    let ready = match &st {
        Some(st) => !st.agent_pipe.is_empty() && (st.agent_ready || st.child_session_id != 0),
        None => false,
    };
    if !ready {
        return Ok(false);
    }
    clipboard_bridge_request(json!({ "op": "clipboard_set", "text": text }))?;
    Ok(true)
}

fn call_pipe(name: &str, body: &str, timeout_ms: u32) -> Result<String> {
    let name = wide(&format!("\\\\.\\pipe\\{name}"));
    let input = format!("{body}\n").into_bytes();
    let mut out = vec![0u8; 32 * 1024 * 1024];
    let mut read = 0u32;
    let ok = unsafe {
        CallNamedPipeW(
            PCWSTR(name.as_ptr()),
            Some(input.as_ptr() as *const _),
            input.len() as u32,
            Some(out.as_mut_ptr() as *mut _),
            out.len() as u32,
            &mut read,
            timeout_ms,
        )
    };
    if !ok.as_bool() {
        let err = unsafe { GetLastError() };
        if err == ERROR_PIPE_BUSY {
            bail!("pipe '{name:?}' is busy");
        }
        bail!("child session pipe unavailable (0x{:08x})", err.0);
    }
    out.truncate(read as usize);
    String::from_utf8(out).map_err(|e| anyhow!("pipe returned non-UTF-8: {e}"))
}

fn host_alive(state: &SessionState) -> bool {
    let pipe = if state.host_pipe.is_empty() { HOST_PIPE } else { &state.host_pipe };
    call_pipe(pipe, r#"{"op":"status"}"#, 3000)
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .and_then(|v| v["ok"].as_bool())
        .unwrap_or(false)
}

fn remove_stale_files() {
    let _ = std::fs::remove_file(state_path());
    let _ = std::fs::remove_file(error_path());
}

fn read_error() -> Option<String> {
    load_json(&error_path()).and_then(|v| {
        v["error"]
            .as_str()
            .map(|s| s.to_string())
            .or_else(|| Some(v.to_string()))
    })
}

fn runas_wait(exe: &Path, args: &str, cwd: &Path) -> Result<()> {
    let verb = wide("runas");
    let file: Vec<u16> = exe.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    let params = wide(args);
    let dir: Vec<u16> = cwd.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS,
        lpVerb: PCWSTR(verb.as_ptr()),
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: PCWSTR(params.as_ptr()),
        lpDirectory: PCWSTR(dir.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    unsafe {
        ShellExecuteExW(&mut info).map_err(|e| {
            if e.code().0 as u32 == 0x8007_04C7 || GetLastError().0 == ERROR_CANCELLED {
                anyhow!("administrator approval was cancelled")
            } else {
                anyhow!("ShellExecuteExW(runas) failed: {e}")
            }
        })?;
        if !info.hProcess.is_invalid() {
            let _ = WaitForSingleObject(info.hProcess, INFINITE);
            let _ = CloseHandle(info.hProcess);
        }
    }
    Ok(())
}

fn print_value(v: &Value) {
    crate::util::print_json(v);
}

fn host_call(state: &SessionState, op: &str, extra: Value) -> Result<Value> {
    let mut req = json!({ "op": op });
    if let Some(obj) = extra.as_object() {
        for (k, v) in obj {
            req[k] = v.clone();
        }
    }
    let body = serde_json::to_string(&req)?;
    let pipe = if state.host_pipe.is_empty() { HOST_PIPE } else { &state.host_pipe };
    let text = call_pipe(pipe, &body, 15_000)?;
    serde_json::from_str(&text).with_context(|| format!("bad host response: {text}"))
}

pub fn dispatch(op: SessionOp) -> Result<i32> {
    match op {
        SessionOp::Setup { enable_rdp } => cmd_setup(enable_rdp),
        SessionOp::Start { view, hide, interactive, keep_startup, headless, no_cursor, width, height } => {
            cmd_start(view, hide, interactive, keep_startup, headless, no_cursor, width, height)
        }
        SessionOp::Login => cmd_credentials(true),
        SessionOp::Logout => cmd_credentials(false),
        SessionOp::Stop => cmd_stop(),
        SessionOp::Cleanup { confirm } => cmd_cleanup(confirm),
        SessionOp::Status => cmd_status(),
        SessionOp::DismissPopups { confirm } => dismiss_popups(confirm),
        SessionOp::View { interactive } => cmd_view(interactive),
        SessionOp::Hide => cmd_simple("hide"),
        SessionOp::Takeover => cmd_simple("takeover"),
        SessionOp::Release => cmd_simple("release"),
        SessionOp::Edge {
            sign_in,
            status,
            delete_profile,
            confirm,
            urls,
            timeout_min,
            browser,
            import_passwords,
            no_import_passwords,
        } => crate::edge::cmd_session_edge(crate::edge::SessionEdgeOptions {
            sign_in,
            status,
            delete_profile,
            confirm,
            urls,
            timeout_min,
            browser,
            import_passwords: crate::edge::consent_flag(import_passwords, no_import_passwords),
        }),
    }
}

fn cmd_setup(enable_rdp: bool) -> Result<i32> {
    let host = host_exe()?;
    let dir = crate::util::ensure_data_dir();
    let _ = std::fs::remove_file(setup_path());
    let enabled = wts_enabled()?;

    // Always run the helper: even when Child Sessions are already enabled it
    // re-checks Remote Desktop, RDP Wrapper and the sign-in state. Only the
    // first enable needs elevation.
    if enabled && !enable_rdp {
        let status = Command::new(&host)
            .arg("--setup")
            .arg("--data-dir")
            .arg(&dir)
            .status()
            .with_context(|| format!("run {}", host.display()))?;
        if !status.success() && !setup_path().exists() {
            bail!("setup helper exited with {status}");
        }
    } else {
        let mut args = format!("--setup --data-dir \"{}\"", dir.display());
        if enable_rdp {
            args.push_str(" --enable-rdp");
        }
        if let Err(e) = runas_wait(&host, &args, &dir) {
            print_value(&json!({
                "ok": false,
                "schema": "cua-session-setup-v1",
                "error": e.to_string()
            }));
            return Ok(1);
        }
    }
    match load_json(&setup_path()) {
        Some(v) => {
            let ok = v["ok"].as_bool().unwrap_or(false);
            print_value(&v);
            Ok(if ok { 0 } else { 1 })
        }
        None => {
            print_value(&json!({
                "ok": false,
                "schema": "cua-session-setup-v1",
                "error": "setup helper produced no result; run cua session setup from an elevated terminal"
            }));
            Ok(1)
        }
    }
}

fn cmd_credentials(login: bool) -> Result<i32> {
    let host = host_exe()?;
    let dir = crate::util::ensure_data_dir();
    let mut cmd = Command::new(&host);
    cmd.arg(if login { "--login" } else { "--logout" })
        .arg("--data-dir")
        .arg(&dir);
    let status = cmd
        .status()
        .with_context(|| format!("run {}", host.display()))?;
    if !status.success() {
        print_value(&json!({
            "ok": false,
            "schema": "cua-session-credentials-v1",
            "error": if login { "credential save was cancelled or failed" } else { "credential deletion failed" }
        }));
        return Ok(1);
    }
    print_value(&json!({
        "ok": true,
        "schema": "cua-session-credentials-v1",
        "saved": login,
        "cleared": !login
    }));
    Ok(0)
}

/// `cua vnc [main]` — 默认：在主会话看子会话（子会话内 tvnserver 抓屏 +
/// 主会话 tvnviewer 显示）；`cua vnc main`：从子会话远程到主会话。
/// 全程不依赖子会话路由开关。
fn cmd_vnc(main_view: bool) -> Result<i32> {
    let mut ensured = false;
    if let Some(st) = load_state() {
        if host_alive(&st) {
            let op = if main_view { "vnc.main" } else { "vnc.child" };
            let v = host_call(&st, op, json!({}))?;
            ensured = v["ok"].as_bool().unwrap_or(false);
            if ensured {
                print_value(&json!({ "ok": true, "mode": if main_view { "main" } else { "child" } }));
                return Ok(0);
            }
        }
    }
    if !main_view {
        bail!("需要子会话：先运行 `cua session start`");
    }
    // 兜底：主会话直启 server（host 不在的场景）
    let vnc_dir = std::env::current_exe()?
        .parent()
        .map(|p| p.join("vnc"))
        .ok_or_else(|| anyhow::anyhow!("cua.exe has no parent directory"))?;
    let server = vnc_dir.join("tvnserver.exe");
    if !server.exists() {
        bail!("tvnserver.exe 未找到（{}）", server.display());
    }
    for (name, value) in [
        ("AllowLoopback", "1"),
        ("UseVncAuthentication", "0"),
        ("LoopbackOnly", "1"),
        ("PortNumber", "5900"),
    ] {
        let _ = Command::new("reg")
            .args(["add", r"HKCU\Software\TightVNC\Server", "/v", name, "/t", "REG_DWORD", "/d", value, "/f"])
            .creation_flags(CREATE_NO_WINDOW)
            .output();
    }
    Command::new(&server)
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .with_context(|| format!("start {}", server.display()))?;
    std::thread::sleep(Duration::from_millis(1200));
    print_value(&json!({ "ok": true, "mode": "local-fallback" }));
    Ok(0)
}

/// `cua vnc [main]` 前缀分发。
pub fn maybe_vnc(raw: &[String]) -> Option<i32> {
    let mut rest: Vec<String> = raw.iter().skip(1).cloned().collect();
    if rest.first().map(|s| s == "vnc").unwrap_or(false) {
        rest.remove(0);
    } else {
        return None;
    }
    let main_view = rest.first().map(|s| s == "main").unwrap_or(false);
    if main_view {
        rest.remove(0);
    }
    if rest.iter().any(|s| s.starts_with('-')) {
        eprintln!("usage: cua vnc [main]");
        return Some(1);
    }
    match cmd_vnc(main_view) {
        Ok(code) => Some(code),
        Err(e) => {
            eprintln!("error: {e:#}");
            Some(1)
        }
    }
}


fn cmd_start(
    view: bool,
    hide: bool,
    interactive: bool,
    keep_startup: bool,
    headless: bool,
    no_cursor: bool,
    width: Option<u32>,
    height: Option<u32>,
) -> Result<i32> {
    // 默认无感后台：观察窗隐藏（session_start_show_viewer 配置可改默认值）。
    // --view 强制显示；--hide 强制隐藏（兼容旧参数）。
    let cfg = crate::util::load_config_json();
    let cfg_show = cfg
        .get("session_start_show_viewer")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    // 设置应用的「后台电脑控制」：默认无头（创建后关闭子会话路由，远程软件
    // 回到主会话，子会话继续在后台跑），等价于 CLI 的 --headless。
    let cfg_headless = cfg
        .get("session_headless")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let show_viewer = if view {
        true
    } else if hide {
        false
    } else {
        cfg_show
    };
    // 无头模式：CLI 显式指定，或设置里的「后台电脑控制」，或托盘「自动关闭路由」。
    let headless = headless || cfg_headless || headless_auto_disable_setting();

    // A previous stop turns the system-wide child-sessions flag off (it steals
    // remote-desktop logons otherwise). Starting again must re-enable it, so
    // run the elevated setup helper here instead of failing later.
    if !wts_enabled().unwrap_or(true) {
        cmd_setup(false)?;
    }

    if let Some(st) = load_state() {
        if host_alive(&st) {
            if show_viewer || interactive {
                let v = host_call(&st, "view", json!({ "view_only": !interactive }))?;
                print_value(&v);
            } else {
                let v = host_call(&st, "status", json!({}))?;
                print_value(&v);
            }
            return Ok(0);
        }
        remove_stale_files();
    }

    if !wts_enabled()? {
        bail!(
            "Child Sessions are disabled. Run `cua session setup`, approve the administrator prompt, then sign out of Windows and sign back in."
        );
    }

    let dir = crate::util::ensure_data_dir();
    let _ = std::fs::remove_file(error_path());
    let _ = std::fs::remove_file(state_path());
    let cua = std::env::current_exe().context("current_exe")?;

    // 观察窗必须是自绘的原生 viewer，不能是 RDP ActiveX：mstscax 处理 RDP 的
    // 指针位置更新时会用 SetCursorPos 把控制台光标拽到会话指针上——屏蔽键鼠、
    // 禁用 Input Capture、窗口在托盘里都拦不住。原生 viewer 自己画帧和光标，
    // 从不碰宿主光标，所以观察窗和子会话的鼠标互不影响。ActiveX host 留作没有
    // 原生 viewer 时的兜底。
    let viewer = viewer_exe().ok();
    let exe: std::path::PathBuf;
    let mut cmd;
    if let Some(v) = &viewer {
        exe = v.clone();
        cmd = Command::new(&exe);
        cmd.arg("--data-dir").arg(&dir);
        if !interactive {
            cmd.arg("--read-only");
        }
        if !show_viewer && !interactive {
            cmd.arg("--start-hidden");
        }
        if keep_startup {
            cmd.arg("--keep-startup");
        }
    } else {
        exe = host_exe()?;
        cmd = Command::new(&exe);
        cmd.arg("--start")
            .arg("--cua-exe")
            .arg(&cua)
            .arg("--data-dir")
            .arg(&dir);
        if keep_startup {
            cmd.arg("--keep-startup");
        }
        if no_cursor {
            cmd.arg("--no-cursor");
        }
        if interactive {
            cmd.arg("--interactive");
        } else if show_viewer {
            cmd.arg("--view");
        }
    }
    if let Some(width) = width {
        cmd.arg("--width").arg(width.clamp(640, 8192).to_string());
    }
    if let Some(height) = height {
        cmd.arg("--height").arg(height.clamp(480, 8192).to_string());
    }
    cmd.creation_flags(CREATE_NEW_PROCESS_GROUP);
    cmd.spawn()
        .with_context(|| format!("start {}", exe.display()))?;

    let deadline = Instant::now() + Duration::from_secs(45);
    let mut latest = None;
    loop {
        if let Some(err) = read_error() {
            bail!("{err}");
        }
        if let Some(st) = load_state() {
            let ready = st.connected && st.child_session_id > 0;
            latest = Some(st.clone());
            if ready && st.agent_ready {
                let mut st_val = serde_json::to_value(&st)?;
                if !headless {
                    // 远程协助模式：路由开关保持开启，远程软件落在子会话；
                    // 观察窗（RDP 老样子）持续可用。
                    st_val["child_sessions"] = json!({ "ok": true, "kept_routable": true });
                } else {
                    // 默认：创建完成后立即关闭路由开关——远程软件接管主会话；
                    // 子会话转入无头模式（任务继续，无画面可看）。
                    let host = host_exe()?;
                    let dir = crate::util::ensure_data_dir();
                    let _ = std::fs::remove_file(setup_path());
                    let args = format!("--disable-child-sessions --keep-child-session --data-dir \"{}\"", dir.display());
                    st_val["child_sessions"] = match runas_wait(&host, &args, &dir) {
                        Ok(_) => load_json(&setup_path()).unwrap_or_else(|| {
                            serde_json::json!({ "ok": false, "error": "helper wrote no result" })
                        }),
                        Err(e) => serde_json::json!({
                            "ok": false,
                            "error": format!("elevation cancelled or failed: {e}"),
                            "hint": "remote logons keep landing in the child session"
                        }),
                    };
                }
                print_value(&st_val);
                return Ok(0);
            }
        }
        if Instant::now() > deadline {
            if let Some(st) = latest {
                print_value(&serde_json::to_value(&st)?);
                return Ok(if st.connected { 0 } else { 1 });
            }
            bail!(
                "child-session host did not become ready within 45s. Check `cua session status` and {}",
                error_path().display()
            );
        }
        std::thread::sleep(Duration::from_millis(150));
    }
}

/// 托盘设置「启动后自动关闭路由（无头模式）」的持久化值。
fn headless_auto_disable_setting() -> bool {
    let out = Command::new("reg")
        .args(["query", r"HKCU\Software\cua\Vnc", "/v", "HeadlessAutoDisable"])
        .creation_flags(CREATE_NO_WINDOW)
        .output();
    match out {
        Ok(o) => String::from_utf8_lossy(&o.stdout).contains("0x1"),
        Err(_) => false,
    }
}

fn decorate_status(mut v: Value) -> Value {
    let owned = v["child_owned"].as_bool().unwrap_or(false);
    let child_id = v["child_session_id"].as_u64().unwrap_or(0);
    let connected = v["connected"].as_bool().unwrap_or(false);
    let agent_ready = v["agent_ready"].as_bool().unwrap_or(false);
    v["owner"] = if owned {
        json!("cua")
    } else if child_id != 0 {
        json!("foreign")
    } else {
        Value::Null
    };
    v["foreign_active"] = json!(!owned && child_id != 0);
    let phase = if connected {
        "ready"
    } else if agent_ready {
        "starting"
    } else if child_id != 0 {
        "preparing"
    } else {
        "not_started"
    };
    v["preparing"] = json!({
        "phase": phase,
        "started_at": v["started"].clone(),
        "last_error": v["last_error"].clone(),
    });
    v["capabilities"] = json!({
        "child_session": child_id != 0,
        "agent": agent_ready,
        "viewer": v["viewer_visible"].as_bool().unwrap_or(false),
        "cursor": v["cursor"].as_bool().unwrap_or(false),
        "interactive": !v["view_only"].as_bool().unwrap_or(false),
        "actionable": owned && connected && agent_ready,
    });
    v
}

fn cmd_cleanup(confirm: bool) -> Result<i32> {
    if !confirm {
        bail!("ACTION_FAILED: cleanup requires --confirm");
    }
    let Some(st) = load_state() else {
        print_value(&json!({
            "schema": "cua-session-cleanup-v1", "ok": true,
            "cleaned": false, "detail": "no session state"
        }));
        return Ok(0);
    };
    match host_call(&st, "status", json!({})) {
        Ok(_) => bail!("ACTION_FAILED: child session is reachable; run `cua session stop` first"),
        Err(err) => {
            let path = state_path();
            let _ = std::fs::remove_file(&path);
            let _ = std::fs::remove_file(error_path());
            print_value(&json!({
                "schema": "cua-session-cleanup-v1", "ok": true, "cleaned": true,
                "state": path, "host_pid": st.host_pid,
                "detail": format!("host unreachable ({err}); removed stale session state"),
            }));
            Ok(0)
        }
    }
}

fn cmd_status() -> Result<i32> {
    let Some(st) = load_state() else {
        print_value(&json!({
            "ok": false,
            "schema": "cua-session-status-v1",
            "error": "no child session; run `cua session start`",
            "error_code": "CHILD_SESSION_DISABLED",
            "owner": Value::Null,
            "foreign_active": false,
            "preparing": {"phase": "not_started"},
            "capabilities": {
                "child_session": false, "agent": false, "viewer": false,
                "cursor": false, "interactive": false, "actionable": false
            }
        }));
        return Ok(1);
    };
    match host_call(&st, "status", json!({})) {
        Ok(v) => {
            let v = decorate_status(v);
            print_value(&v);
            Ok(if v["ok"].as_bool().unwrap_or(false) { 0 } else { 1 })
        }
        Err(e) => {
            print_value(&json!({
                "ok": false,
                "schema": "cua-session-status-v1",
                "host_alive": false,
                "child_session_id": st.child_session_id,
                "agent_pipe": st.agent_pipe,
                "error": e.to_string(),
                "error_code": "HOST_UNREACHABLE",
                "owner": Value::Null,
                "foreign_active": false,
                "preparing": {"phase": "preparing", "last_error": e.to_string()},
                "capabilities": {
                    "child_session": st.child_session_id != 0,
                    "agent": false, "viewer": false, "cursor": false,
                    "interactive": false, "actionable": false
                }
            }));
            Ok(1)
        }
    }
}

fn cmd_view(interactive: bool) -> Result<i32> {
    let Some(st) = load_state() else {
        bail!("no child session; run `cua session start --view`");
    };
    let v = host_call(&st, "view", json!({ "view_only": !interactive }))?;
    print_value(&v);
    Ok(0)
}

fn viewer_exe() -> Result<PathBuf> {
    if let Some(path) = std::env::var_os("CUA_VIEWER_EXE") {
        let path = PathBuf::from(path);
        if path.is_file() {
            return Ok(path);
        }
    }
    let current = std::env::current_exe().context("current_exe")?;
    let dir = current.parent().unwrap_or_else(|| Path::new("."));
    for candidate in [
        dir.join("cua-rdp-viewer.exe"),
        dir.join("target").join("release").join("cua-rdp-viewer.exe"),
        PathBuf::from(r"D:\Codebase\cua\target\release\cua-rdp-viewer.exe"),
    ] {
        if candidate.is_file() {
            return Ok(candidate);
        }
    }
    bail!("cua-rdp-viewer.exe was not found; build it with `cargo build --release -p cua-rdp-viewer`")
}

pub fn cmd_viewer_native(
    interactive: bool,
    width: Option<u16>,
    height: Option<u16>,
    pipe: Option<String>,
) -> Result<i32> {
    // The .NET host owns the ActiveX child-session transport. A native viewer
    // cannot create a second transport while that host is alive, but the child
    // session and its agent keep running after the host process exits. Detach
    // the legacy host so `cua viewer` is a standalone entry point.
    let mut detached_legacy_host = false;
    if pipe.is_none() {
        if let Some(state) = load_state() {
            // The pid in a leftover state file is only a hint: the host may
            // have died long ago and the pid been reused by anything at all.
            // Terminating on the number alone is how a stale session.json ends
            // up killing the user's explorer or another cua instance.
            let is_host = state.host_pid > 0
                && crate::win::process_name(state.host_pid)
                    .map(|name| name.eq_ignore_ascii_case("cua-session-host.exe"))
                    .unwrap_or(false);
            if is_host {
                let host = unsafe { OpenProcess(PROCESS_TERMINATE, false, state.host_pid) };
                if let Ok(handle) = host {
                    unsafe {
                        let _ = TerminateProcess(handle, 1);
                        let _ = CloseHandle(handle);
                    }
                    detached_legacy_host = true;
                    std::thread::sleep(Duration::from_millis(350));
                }
            }
        }
    }
    let exe = viewer_exe()?;
    let data_dir = crate::util::ensure_data_dir();
    let mut cmd = Command::new(&exe);
    if !interactive {
        cmd.arg("--read-only");
    }
    cmd.args(["--data-dir", &data_dir.display().to_string()]);
    if let Some(width) = width {
        cmd.args(["--width", &width.to_string()]);
    }
    if let Some(height) = height {
        cmd.args(["--height", &height.to_string()]);
    }
    if let Some(pipe) = pipe {
        cmd.args(["--pipe", &pipe]);
    }
    let child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .with_context(|| format!("start {}", exe.display()))?;
    let viewer_pid = child.id();
    let pipe_name = format!("cua-session-viewer-{viewer_pid}");
    patch_state(serde_json::json!({
        "host_pid": viewer_pid,
        "host_pipe": pipe_name,
        "host_alive": true,
        "view_only": !interactive,
        "viewer_visible": true,
        "viewer_shown": true
    }));
    print_value(&json!({
        "ok": true,
        "pid": viewer_pid,
        "viewer": exe.display().to_string(),
        "host_pipe": pipe_name,
        "interactive": interactive,
        "detached_legacy_host": detached_legacy_host
    }));
    Ok(0)
}

fn cmd_simple(op: &str) -> Result<i32> {
    let Some(st) = load_state() else {
        bail!("no child session; run `cua session start`");
    };
    let v = host_call(&st, op, json!({}))?;
    print_value(&v);
    Ok(if v["ok"].as_bool().unwrap_or(false) { 0 } else { 1 })
}

fn cmd_stop() -> Result<i32> {
    let mut receipt = serde_json::json!({});
    match load_state() {
        Some(st) => match host_call(&st, "stop", serde_json::json!({})) {
            Ok(v) => {
                receipt = serde_json::json!(v);
                let deadline = Instant::now() + Duration::from_secs(5);
                while state_path().exists() && Instant::now() < deadline {
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
            Err(e) => {
                receipt = serde_json::json!({
                    "ok": true,
                    "host_alive": false,
                    "message": format!("host was not reachable; stale state removed ({e})")
                });
            }
        },
        None => {
            receipt = serde_json::json!({ "ok": true, "message": "no child session" });
        }
    }
    let _ = std::fs::remove_file(state_path());

    // Child sessions steal incoming remote-desktop logons (ToDesk / UU / RDP
    // land in the child session instead of the console), so a stop must also
    // turn the system flag off and log off any stale child session. Both need
    // elevation, hence the same UAC helper the setup path uses.
    match wts_enabled() {
        Ok(true) => {
            let host = host_exe()?;
            let dir = crate::util::ensure_data_dir();
            let _ = std::fs::remove_file(setup_path());
            let args = format!("--disable-child-sessions --data-dir \"{}\"", dir.display());
            match runas_wait(&host, &args, &dir) {
                Ok(_) => {
                    receipt["child_sessions"] = load_json(&setup_path()).unwrap_or_else(|| {
                        serde_json::json!({ "ok": false, "error": "helper wrote no result" })
                    });
                }
                Err(e) => {
                    receipt["child_sessions"] = serde_json::json!({
                        "ok": false,
                        "error": format!("elevation cancelled or failed: {e}"),
                        "hint": "remote logons keep landing in the child session until disabled"
                    });
                }
            }
        }
        Ok(false) => {
            receipt["child_sessions"] = serde_json::json!({ "ok": true, "was_enabled": false });
        }
        Err(e) => {
            receipt["child_sessions"] = serde_json::json!({ "ok": false, "error": e.to_string() });
        }
    }
    print_value(&receipt);
    Ok(0)
}

pub fn maybe_child(raw: &[String]) -> Option<i32> {
    let mut rest: Vec<String> = raw.iter().skip(1).cloned().collect();
    let mut child = false;
    if rest.first().map(|s| s == "child").unwrap_or(false) {
        rest.remove(0);
        child = true;
    }
    if let Some(pos) = rest.iter().position(|s| s == "--child") {
        rest.remove(pos);
        child = true;
    }
    if !child {
        return None;
    }
    if rest.is_empty() {
        eprintln!("usage: cua child <cua command> [args...]");
        return Some(1);
    }
    match exec_remote(&rest) {
        Ok(code) => Some(code),
        Err(e) => {
            eprintln!("error: {e:#}");
            Some(1)
        }
    }
}



fn dismiss_popups(confirm: bool) -> Result<i32> {
    if !confirm {
        print_value(&json!({
            "schema": "cua-session-dismiss-popups-v1",
            "ok": false,
            "error": "requires --confirm",
        }));
        return Ok(2);
    }
    let st = load_state().ok_or_else(|| anyhow!("no child session; run `cua session start`"))?;
    if st.agent_pipe.is_empty() {
        bail!("child agent is not ready; run `cua session status`");
    }
    let req = json!({"op": "dismiss_popups"});
    let text = call_pipe(&st.agent_pipe, &serde_json::to_string(&req)?, 190_000)
        .with_context(|| format!("child agent pipe '{}'", st.agent_pipe))?;
    let v: Value = serde_json::from_str(&text).with_context(|| format!("bad agent response: {text}"))?;
    print_value(&v);
    Ok(if v["ok"].as_bool().unwrap_or(false) { 0 } else { 1 })
}

fn exec_remote(args: &[String]) -> Result<i32> {
    let st = load_state().ok_or_else(|| anyhow!("no child session; run `cua session start`"))?;
    if st.agent_pipe.is_empty() || (!st.agent_ready && st.child_session_id == 0) {
        bail!("child agent is not ready; run `cua session status`");
    }
    let cwd = std::env::current_dir()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_default();
    let req = json!({
        "op": "exec",
        "argv": args,
        "cwd": cwd,
        "timeout_ms": 180000
    });
    let text = call_pipe(&st.agent_pipe, &serde_json::to_string(&req)?, 190_000)
        .with_context(|| format!("child agent pipe '{}'", st.agent_pipe))?;
    let v: Value = serde_json::from_str(&text).with_context(|| format!("bad agent response: {text}"))?;
    if let Some(stdout) = v["stdout"].as_str() {
        print!("{stdout}");
    }
    if let Some(stderr) = v["stderr"].as_str() {
        eprint!("{stderr}");
    }
    if let Some(err) = v["error"].as_str() {
        eprintln!("error: {err}");
    }
    Ok(v["code"].as_i64().unwrap_or(1) as i32)
}
