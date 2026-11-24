// cua_lite.rs — thin CLI launcher.
//
// The shipping `cua.exe` should stay small so every command does not pay the
// page-in cost of the ~100 MB tool binary. This launcher forwards ordinary
// short commands to the resident daemon over its named pipe, and falls back to
// the real `cua.exe` / `cua-core.exe` for cold start, interactive commands,
// and special argv modes (browser native host, session child, etc.).
//
// The daemon protocol and data-dir rules are intentionally duplicated here in
// a minimal form; the full implementation lives in src/cli_host.rs.

use serde_json::{json, Value};
use std::fs::OpenOptions;
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::Command;

const SCHEMA: &str = "cua-cli-host-v1";
const ACTIVE_ENV: &str = "CUA_CLI_HOST_ACTIVE";

const SHORT_COMMANDS: &[&str] = &[
    "check",
    "mode",
    "apps",
    "state",
    "shot",
    "grounding",
    "element-at",
    "cursor",
    "ocr",
    "perception",
    "hover",
    "click",
    "type",
    "key",
    "scroll",
    "drag",
    "set-value",
    "get-value",
    "toggle",
    "select",
    "select-add",
    "select-remove",
    "expand",
    "collapse",
    "set-range",
    "get-range",
    "grid",
    "transform",
    "realize",
    "table",
    "find-item",
    "text",
    "scroll-item",
    "clipboard",
    "launch",
    "open",
    "activate",
    "minimize",
    "maximize",
    "restore",
    "resize",
    "wait",
    "close",
    "batch",
    "python",
    "replay",
    "edge",
];

fn main() {
    std::process::exit(run());
}

fn run() -> i32 {
    let argv: Vec<String> = std::env::args().collect();
    if active() {
        return run_core(&argv);
    }
    if !should_proxy(&argv) {
        return run_core(&argv);
    }
    match forward(&argv) {
        Some(code) => code,
        None => run_core(&argv),
    }
}

fn active() -> bool {
    std::env::var(ACTIVE_ENV)
        .ok()
        .as_deref()
        == Some("1")
}

fn command_index(argv: &[String]) -> Option<usize> {
    let mut i = 1usize;
    while i < argv.len() {
        let arg = &argv[i];
        if arg == "--observation-id" {
            i = i.saturating_add(2);
            continue;
        }
        if arg.starts_with("--observation-id=") {
            i += 1;
            continue;
        }
        if arg == "--" {
            return (i + 1 < argv.len()).then_some(i + 1);
        }
        if arg.starts_with('-') {
            // Global help/version and unknown global options stay on the full
            // binary so clap can produce its normal output and errors.
            return None;
        }
        return Some(i);
    }
    None
}

fn should_proxy(argv: &[String]) -> bool {
    let Some(index) = command_index(argv) else {
        return false;
    };
    let command = argv[index].as_str();
    if !SHORT_COMMANDS.contains(&command) {
        return false;
    }
    if command == "python" && argv.iter().any(|arg| arg == "--repl") {
        return false;
    }
    if command == "perception" && argv[index + 1..].iter().any(|arg| arg == "serve") {
        return false;
    }
    true
}

fn data_dir() -> PathBuf {
    if let Ok(dir) = std::env::var("CUA_DATA_DIR") {
        if !dir.trim().is_empty() {
            return PathBuf::from(dir);
        }
    }
    let base = std::env::var("LOCALAPPDATA")
        .or_else(|_| std::env::var("USERPROFILE"))
        .unwrap_or_else(|_| ".".into());
    PathBuf::from(base).join("cua")
}

fn core_exe() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("CUA_CORE_EXE") {
        let path = PathBuf::from(path);
        if path.is_file() {
            return Some(path);
        }
    }
    let current = std::env::current_exe().ok()?;
    let dir = current.parent()?.to_path_buf();
    let stem = current
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or_default();
    let mut names: Vec<&str> = Vec::new();
    if stem.eq_ignore_ascii_case("cua") {
        names.push("cua-core.exe");
    } else {
        names.push("cua.exe");
        names.push("cua-core.exe");
    }
    for name in names {
        let candidate = dir.join(name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn run_core(argv: &[String]) -> i32 {
    let Some(core) = core_exe() else {
        eprintln!("cua: cannot find cua-core.exe next to {}", exe_name());
        return 1;
    };
    let mut cmd = Command::new(core);
    cmd.args(argv.iter().skip(1));
    // A one-shot fallback must not recurse into the daemon; the core's own
    // client forwarding would otherwise duplicate a command that just failed
    // to reach the resident host.
    cmd.env(ACTIVE_ENV, "1");
    match cmd.status() {
        Ok(status) => status.code().unwrap_or(1),
        Err(error) => {
            eprintln!("cua: failed to start cua-core.exe: {error}");
            1
        }
    }
}

fn exe_name() -> String {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().to_string()))
        .unwrap_or_else(|| "cua.exe".into())
}

fn forward(argv: &[String]) -> Option<i32> {
    let path = data_dir().join("cli-host.json");
    let bytes = std::fs::read(path).ok()?;
    let info: Value = serde_json::from_slice(&bytes).ok()?;
    if info.get("schema").and_then(Value::as_str) != Some(SCHEMA) {
        return None;
    }
    let pipe = info.get("pipe").and_then(Value::as_str)?;
    let token = info.get("token").and_then(Value::as_str)?;
    let pipe_path = format!(r"\\.\pipe\{pipe}");
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(&pipe_path)
        .ok()?;
    let request = json!({
        "kind": "run",
        "token": token,
        "argv": argv,
        "cwd": std::env::current_dir().ok().map(|p| p.to_string_lossy().to_string()),
        "env": env_snapshot(),
    });
    let body = serde_json::to_vec(&request).ok()?;
    let mut writer = file;
    if writer.write_all(&body).is_err() || writer.write_all(b"\n").is_err() || writer.flush().is_err() {
        return Some(1);
    }
    let mut reader = BufReader::new(writer);
    let mut line = String::new();
    if reader.read_line(&mut line).is_err() || line.is_empty() {
        eprintln!("cua: resident host closed the pipe without a response");
        return Some(1);
    }
    let response: Value = match serde_json::from_str(line.trim_end()) {
        Ok(value) => value,
        Err(error) => {
            eprintln!("cua: resident host returned invalid JSON: {error}");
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

fn env_snapshot() -> std::collections::HashMap<String, String> {
    std::env::vars()
        .filter(|(key, _)| key.starts_with("CUA_") && key != ACTIVE_ENV)
        .collect()
}
