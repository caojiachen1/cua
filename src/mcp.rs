// mcp.rs — desktop MCP server.
//
// `cua mcp` speaks newline-delimited JSON-RPC 2.0 on stdin/stdout and exposes a
// small, stable tool surface. Every tool runs the real CLI as a child process
// with `--brief`, so the MCP world and the CLI world cannot drift: a tool call
// produces exactly the receipt/observation a shell user would see, and the
// subprocess boundary keeps stdout clean for the protocol.
//
// Tools are intentionally fewer than the CLI: the agent-facing core loop
// (apps/state/act/verify) plus batch, python, recording and doctor.
use serde_json::{json, Value};
use std::io::{BufRead, Write as _};
use std::process::Command;

const PROTOCOL: &str = "2025-06-18";

pub fn serve_stdio() -> ! {
    eprintln!("[cua-mcp] cua {} stdio server started", env!("CARGO_PKG_VERSION"));
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        let msg: Value = match serde_json::from_str(&line) {
            Ok(v) => v,
            Err(e) => {
                eprintln!("[cua-mcp] dropped unparseable line: {e}");
                continue;
            }
        };
        let id = msg.get("id").cloned().unwrap_or(Value::Null);
        if id.is_null() {
            continue; // notification
        }
        let method = msg
            .get("method")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let params = msg.get("params").cloned().unwrap_or(json!({}));
        let reply = match dispatch(&method, &params) {
            Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
            Err((code, message)) => json!({
                "jsonrpc": "2.0", "id": id,
                "error": {"code": code, "message": message, "data": Value::Null},
            }),
        };
        let _ = writeln!(out, "{reply}");
        let _ = out.flush();
    }
    eprintln!("[cua-mcp] stdin closed; exiting");
    std::process::exit(0);
}

type RpcError = (i64, String);

fn dispatch(method: &str, params: &Value) -> Result<Value, RpcError> {
    match method {
        "initialize" => Ok(json!({
            "protocolVersion": params.get("protocolVersion").cloned().unwrap_or(json!(PROTOCOL)),
            "capabilities": {"tools": {"listChanged": false}},
            "serverInfo": {"name": "cua", "version": env!("CARGO_PKG_VERSION")},
            "instructions": "Drive the local Windows desktop. Observe with cua_state, act with cua_click/cua_type/cua_key, confirm with cua_verify. Prefer element indices over coordinates; pass the observation's revision back as `revision` on the next action.",
        })),
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({"tools": catalog()})),
        "tools/call" => tools_call(params),
        _ => Err((-32601, format!("method \"{method}\" not found"))),
    }
}

pub(crate) fn catalog() -> Vec<Value> {
    vec![
        tool(
            "cua_apps",
            "List top-level windows (or Start-menu launchable apps).",
            json!({
                "type": "object",
                "properties": {
                    "all": {"type": "boolean", "description": "include every HWND, not just visible named windows"},
                    "launchable": {"type": "boolean", "description": "list Start-menu apps (name + AUMID) instead of windows"}
                },
                "additionalProperties": false
            }),
        ),
        tool(
            "cua_state",
            "Observe one window: accessibility tree + screenshot + revision. Use `since` to ask for no_change/diff instead of a full tree.",
            json!({
                "type": "object",
                "properties": {
                    "window": {"type": "string", "description": "title substring, title:Exact, process:name.exe, class:X, pid:N, or hwnd"},
                    "depth": {"type": "integer", "minimum": 1, "maximum": 40},
                    "no_shot": {"type": "boolean"},
                    "since": {"type": "string", "description": "revision returned by an earlier cua_state; a matching tree returns no_change"},
                    "diff": {"type": "boolean", "description": "include a diff against the previous state"},
                    "patterns": {"type": "boolean"},
                    "raw": {"type": "boolean"}
                },
                "required": ["window"],
                "additionalProperties": false
            }),
        ),
        tool(
            "cua_click",
            "Click a UIA element by index, or screen coordinates from a fresh observation.",
            json!({
                "type": "object",
                "properties": {
                    "window": {"type": "string"},
                    "index": {"type": "integer", "minimum": 0},
                    "x": {"type": "integer"},
                    "y": {"type": "integer"},
                    "x_pct": {"type": "integer", "minimum": 0, "maximum": 1000},
                    "y_pct": {"type": "integer", "minimum": 0, "maximum": 1000},
                    "shot_id": {"type": "string", "description": "state_id from the observation the coordinates came from"},
                    "right": {"type": "boolean"},
                    "middle": {"type": "boolean"},
                    "double": {"type": "boolean"},
                    "background": {"type": "boolean"},
                    "delivery": {"type": "string", "enum": ["auto", "background", "foreground"]},
                    "revision": {"type": "string", "description": "refuse before delivery if the window tree changed since this revision"}
                },
                "additionalProperties": false
            }),
        ),
        tool(
            "cua_type",
            "Type text into the focused window, a target window, or one indexed field.",
            json!({
                "type": "object",
                "properties": {
                    "text": {"type": "string"},
                    "window": {"type": "string"},
                    "index": {"type": "integer", "minimum": 0},
                    "background": {"type": "boolean"},
                    "replace": {"type": "boolean"},
                    "submit": {"type": "boolean"},
                    "paste": {"type": "boolean"},
                    "verify": {"type": "boolean"},
                    "revision": {"type": "string"}
                },
                "required": ["text"],
                "additionalProperties": false
            }),
        ),
        tool(
            "cua_key",
            "Press a key combo such as ctrl+s or alt+F4.",
            json!({
                "type": "object",
                "properties": {
                    "keys": {"type": "string"},
                    "window": {"type": "string"},
                    "background": {"type": "boolean"},
                    "confirm": {"type": "boolean"},
                    "revision": {"type": "string"}
                },
                "required": ["keys"],
                "additionalProperties": false
            }),
        ),
        tool(
            "cua_set_value",
            "Set a field through ValuePattern/RangeValue/LegacyIAccessible.",
            json!({
                "type": "object",
                "properties": {
                    "window": {"type": "string"},
                    "index": {"type": "integer", "minimum": 0},
                    "value": {"type": "string"},
                    "revision": {"type": "string"}
                },
                "required": ["window", "index", "value"],
                "additionalProperties": false
            }),
        ),
        tool(
            "cua_scroll",
            "Scroll a window by wheel notches, optionally background.",
            json!({
                "type": "object",
                "properties": {
                    "window": {"type": "string"},
                    "dx": {"type": "integer"},
                    "dy": {"type": "integer"},
                    "x": {"type": "integer"},
                    "y": {"type": "integer"},
                    "shot_id": {"type": "string"},
                    "background": {"type": "boolean"},
                    "revision": {"type": "string"}
                },
                "additionalProperties": false
            }),
        ),
        tool(
            "cua_drag_path",
            "Drag along explicit screen points from a fresh observation.",
            json!({
                "type": "object",
                "properties": {
                    "points": {"type": "array", "items": {"type": "array", "items": {"type": "integer"}, "minItems": 2, "maxItems": 2}, "minItems": 2},
                    "shot_id": {"type": "string"}
                },
                "required": ["points", "shot_id"],
                "additionalProperties": false
            }),
        ),
        tool(
            "cua_launch",
            "Launch an executable or Start-menu app in the background.",
            json!({
                "type": "object",
                "properties": {
                    "exe": {"type": "string"},
                    "aumid": {"type": "string"},
                    "args": {"type": "string"},
                    "cwd": {"type": "string"},
                    "foreground": {"type": "boolean"},
                    "minimized": {"type": "boolean"}
                },
                "additionalProperties": false
            }),
        ),
        tool(
            "cua_activate",
            "Bring a window to the foreground.",
            json!({
                "type": "object",
                "properties": {"window": {"type": "string"}},
                "required": ["window"],
                "additionalProperties": false
            }),
        ),
        tool(
            "cua_wait",
            "Wait for a window to exist/disappear or an element condition to hold.",
            json!({
                "type": "object",
                "properties": {
                    "window": {"type": "string"},
                    "gone": {"type": "boolean"},
                    "foreground": {"type": "boolean"},
                    "index": {"type": "integer", "minimum": 0},
                    "value": {"type": "string"},
                    "toggle": {"type": "string", "enum": ["on", "off", "indeterminate"]},
                    "selected": {"type": "boolean"},
                    "expanded": {"type": "string", "enum": ["expanded", "collapsed"]},
                    "enabled": {"type": "boolean"},
                    "timeout_ms": {"type": "integer", "minimum": 1},
                    "interval_ms": {"type": "integer", "minimum": 1}
                },
                "required": ["window"],
                "additionalProperties": false
            }),
        ),
        tool(
            "cua_verify",
            "Evaluate typed window/element predicates until they hold or the timeout expires. Returns verified/failed/unknown with a reason.",
            json!({
                "type": "object",
                "properties": {
                    "window": {"type": "string"},
                    "json": {"type": "string", "description": "predicate object, e.g. {\"all\":[{\"element\":{\"index\":6},\"property\":\"value\",\"equals\":\"Ready\"}]}"},
                    "timeout_ms": {"type": "integer", "minimum": 1},
                    "interval_ms": {"type": "integer", "minimum": 1}
                },
                "required": ["window", "json"],
                "additionalProperties": false
            }),
        ),
        tool(
            "cua_settle",
            "Wait until the window's accessibility tree stops changing; returns the stable revision.",
            json!({
                "type": "object",
                "properties": {
                    "window": {"type": "string"},
                    "idle_ms": {"type": "integer", "minimum": 30},
                    "timeout_ms": {"type": "integer", "minimum": 100}
                },
                "required": ["window"],
                "additionalProperties": false
            }),
        ),
        tool(
            "cua_batch",
            "Run a sequence of CLI steps in one call; stops at the first failure unless continue_on_error.",
            json!({
                "type": "object",
                "properties": {
                    "steps": {"type": "array", "items": {"type": "array", "items": {"type": "string"}}, "description": "each step is an argv array, e.g. [\"click\",\"--window\",\"Notepad\",\"--index\",\"4\"]"},
                    "continue_on_error": {"type": "boolean"}
                },
                "required": ["steps"],
                "additionalProperties": false
            }),
        ),
        tool(
            "cua_python",
            "Run one Python cell against the persistent interpreter and control host.",
            json!({
                "type": "object",
                "properties": {
                    "code": {"type": "string"},
                    "timeout_ms": {"type": "integer", "minimum": 1},
                    "fresh": {"type": "boolean"}
                },
                "required": ["code"],
                "additionalProperties": false
            }),
        ),
        tool(
            "cua_rec",
            "Control screen recording: start, stop, cancel, or status.",
            json!({
                "type": "object",
                "properties": {
                    "action": {"type": "string", "enum": ["start", "stop", "cancel", "status"]},
                    "window": {"type": "string"},
                    "fps": {"type": "integer", "minimum": 1, "maximum": 30},
                    "out": {"type": "string"},
                    "max_seconds": {"type": "integer", "minimum": 1}
                },
                "required": ["action"],
                "additionalProperties": false
            }),
        ),
        tool(
            "cua_doctor",
            "One-call health report with canonical checks (binary, UIA, capture, lease, browser, child session, skills).",
            json!({"type": "object", "properties": {}, "additionalProperties": false}),
        ),
    ]
}

fn tool(name: &str, description: &str, mut input_schema: Value) -> Value {
    if let Some(props) = input_schema
        .get_mut("properties")
        .and_then(|p| p.as_object_mut())
    {
        props.insert(
            "full".into(),
            json!({
                "type": "boolean",
                "description": "return the full receipt/observation instead of the compact --brief view"
            }),
        );
    }
    json!({"name": name, "description": description, "inputSchema": input_schema})
}

/// Register this executable in a client's MCP config. `path` overrides the
/// default location, which also makes the merge testable without touching the
/// user's real client files.
pub fn install_client(client: &str, path: Option<&str>) -> Result<Value, String> {
    let exe = std::env::current_exe()
        .map_err(|e| format!("current_exe: {e}"))?
        .to_string_lossy()
        .to_string();
    let target = match path {
        Some(p) if !p.trim().is_empty() => std::path::PathBuf::from(p),
        _ => default_client_path(client)?,
    };
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("create {}: {e}", parent.display()))?;
    }
    let replaced = match client {
        "desktop" | "json" => {
            let mut root = if target.exists() {
                let text = std::fs::read_to_string(&target)
                    .map_err(|e| format!("read {}: {e}", target.display()))?;
                serde_json::from_str::<Value>(&text)
                    .map_err(|e| format!("{} is not valid JSON: {e}", target.display()))?
            } else {
                json!({})
            };
            let obj = root
                .as_object_mut()
                .ok_or_else(|| format!("{} must contain a JSON object", target.display()))?;
            let servers = obj.entry("mcpServers").or_insert_with(|| json!({}));
            let servers = servers
                .as_object_mut()
                .ok_or_else(|| "mcpServers must be a JSON object".to_string())?;
            let replaced = servers.contains_key("cua");
            servers.insert(
                "cua".into(),
                json!({"command": exe, "args": ["mcp"]}),
            );
            let text = serde_json::to_string_pretty(&root).map_err(|e| e.to_string())?;
            write_with_backup(&target, &format!("{text}\n"))?;
            replaced
        }
        "agent" | "toml" => {
            let text = if target.exists() {
                std::fs::read_to_string(&target)
                    .map_err(|e| format!("read {}: {e}", target.display()))?
            } else {
                String::new()
            };
            if text.contains("[mcp_servers.cua]") {
                return Ok(json!({
                    "schema": "cua-mcp-install-v1",
                    "client": client,
                    "path": target.to_string_lossy(),
                    "installed": false,
                    "replaced": false,
                    "detail": "already configured; edit the existing [mcp_servers.cua] block if the path changed",
                }));
            }
            let quoted = serde_json::to_string(&exe).map_err(|e| e.to_string())?;
            let block = format!("[mcp_servers.cua]\ncommand = {quoted}\nargs = [\"mcp\"]\n");
            let mut next = text;
            if !next.is_empty() {
                if !next.ends_with('\n') {
                    next.push('\n');
                }
                next.push('\n');
            }
            next.push_str(&block);
            write_with_backup(&target, &next)?;
            false
        }
        other => {
            return Err(format!(
                "unknown client profile \"{other}\"; use desktop or agent (or pass --path)"
            ))
        }
    };
    Ok(json!({
        "schema": "cua-mcp-install-v1",
        "client": client,
        "path": target.to_string_lossy(),
        "installed": true,
        "replaced": replaced,
    }))
}

fn default_client_path(client: &str) -> Result<std::path::PathBuf, String> {
    let home = std::env::var("USERPROFILE")
        .or_else(|_| std::env::var("HOME"))
        .map_err(|_| "cannot resolve home directory".to_string())?;
    let home = std::path::PathBuf::from(home);
    match client {
        "desktop" | "json" => Ok(home.join(".cua").join("mcp.json")),
        "agent" | "toml" => Ok(home.join(".cua").join("mcp.toml")),
        "cursor" => Ok(home.join(".cursor").join("mcp.json")),
        other => Err(format!(
            "unknown client profile \"{other}\"; use desktop or agent (or pass --path)"
        )),
    }
}

fn write_with_backup(path: &std::path::Path, text: &str) -> Result<(), String> {
    if path.exists() {
        let backup = std::path::PathBuf::from(format!("{}.cua-bak", path.display()));
        if !backup.exists() {
            std::fs::copy(path, &backup)
                .map_err(|e| format!("backup {}: {e}", backup.display()))?;
        }
    }
    std::fs::write(path, text).map_err(|e| format!("write {}: {e}", path.display()))
}


fn tools_call(params: &Value) -> Result<Value, RpcError> {
    let name = params
        .get("name")
        .and_then(|v| v.as_str())
        .ok_or((-32602, "tools/call requires name".to_string()))?;
    let args = params.get("arguments").cloned().unwrap_or(json!({}));
    let argv = build_argv(name, &args).map_err(|e| (-32602, e))?;
    let run = run_cua(&argv).map_err(|e| (-32000, e))?;
    let text = if run.stdout.trim().is_empty() {
        run.stderr.clone()
    } else {
        run.stdout.clone()
    };
    let parsed = serde_json::from_str::<Value>(run.stdout.trim()).unwrap_or(Value::Null);
    let mut content = vec![json!({"type": "text", "text": text})];
    if !run.stderr.trim().is_empty() {
        content.push(json!({"type": "text", "text": run.stderr}));
    }
    Ok(json!({
        "content": content,
        "structuredContent": if parsed.is_null() { json!({"stdout": run.stdout, "stderr": run.stderr}) } else { parsed },
        "isError": run.code != 0,
    }))
}

fn run_cua(argv: &[String]) -> Result<Run, String> {
    let exe = std::env::current_exe().map_err(|e| format!("current_exe: {e}"))?;
    let mut cmd = Command::new(exe);
    cmd.env("CUA_MCP", "1");
    cmd.args(argv);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let out = cmd.output().map_err(|e| format!("spawn cua: {e}"))?;
    Ok(Run {
        code: out.status.code().unwrap_or(1),
        stdout: String::from_utf8_lossy(&out.stdout).to_string(),
        stderr: String::from_utf8_lossy(&out.stderr).to_string(),
    })
}

struct Run {
    code: i32,
    stdout: String,
    stderr: String,
}

fn s(v: &Value, key: &str) -> Option<String> {
    v.get(key).and_then(|x| x.as_str()).map(str::to_string)
}

fn i(v: &Value, key: &str) -> Option<i64> {
    v.get(key).and_then(|x| x.as_i64())
}

fn b(v: &Value, key: &str) -> bool {
    v.get(key).and_then(|x| x.as_bool()).unwrap_or(false)
}

fn push_flag(argv: &mut Vec<String>, v: &Value, key: &str, flag: &str) {
    if b(v, key) {
        argv.push(flag.into());
    }
}

fn push_opt(argv: &mut Vec<String>, v: &Value, key: &str, flag: &str) {
    if let Some(x) = s(v, key) {
        argv.push(flag.into());
        argv.push(x);
    }
}

fn push_num(argv: &mut Vec<String>, v: &Value, key: &str, flag: &str) {
    if let Some(x) = i(v, key) {
        argv.push(flag.into());
        argv.push(x.to_string());
    }
}

fn build_argv(name: &str, a: &Value) -> Result<Vec<String>, String> {
    let mut out: Vec<String> = if b(a, "full") {
        Vec::new()
    } else {
        vec!["--brief".into()]
    };
    if let Some(rev) = s(a, "revision") {
        out.push("--revision".into());
        out.push(rev);
    }
    match name {
        "cua_apps" => {
            out.push("apps".into());
            push_flag(&mut out, a, "all", "--all");
            push_flag(&mut out, a, "launchable", "--launchable");
        }
        "cua_state" => {
            out.push("state".into());
            push_opt(&mut out, a, "window", "--window");
            push_num(&mut out, a, "depth", "--depth");
            push_flag(&mut out, a, "no_shot", "--no-shot");
            push_opt(&mut out, a, "since", "--since");
            push_flag(&mut out, a, "diff", "--diff");
            push_flag(&mut out, a, "patterns", "--patterns");
            push_flag(&mut out, a, "raw", "--raw");
        }
        "cua_click" => {
            out.push("click".into());
            push_opt(&mut out, a, "window", "--window");
            push_num(&mut out, a, "index", "--index");
            push_num(&mut out, a, "x", "--x");
            push_num(&mut out, a, "y", "--y");
            push_num(&mut out, a, "x_pct", "--x-pct");
            push_num(&mut out, a, "y_pct", "--y-pct");
            push_opt(&mut out, a, "shot_id", "--shot-id");
            push_opt(&mut out, a, "delivery", "--delivery");
            push_flag(&mut out, a, "right", "--right");
            push_flag(&mut out, a, "middle", "--middle");
            push_flag(&mut out, a, "double", "--double");
            push_flag(&mut out, a, "background", "--background");
        }
        "cua_type" => {
            out.push("type".into());
            if let Some(t) = s(a, "text") {
                out.push("--text".into());
                out.push(t);
            }
            push_opt(&mut out, a, "window", "--window");
            push_num(&mut out, a, "index", "--index");
            push_flag(&mut out, a, "background", "--background");
            push_flag(&mut out, a, "replace", "--replace");
            push_flag(&mut out, a, "submit", "--submit");
            push_flag(&mut out, a, "paste", "--paste");
            push_flag(&mut out, a, "verify", "--verify");
        }
        "cua_key" => {
            out.push("key".into());
            if let Some(k) = s(a, "keys") {
                out.push("--keys".into());
                out.push(k);
            }
            push_opt(&mut out, a, "window", "--window");
            push_flag(&mut out, a, "background", "--background");
            push_flag(&mut out, a, "confirm", "--confirm");
        }
        "cua_set_value" => {
            out.push("set-value".into());
            push_opt(&mut out, a, "window", "--window");
            push_num(&mut out, a, "index", "--index");
            if let Some(v) = s(a, "value") {
                out.push("--value".into());
                out.push(v);
            }
        }
        "cua_scroll" => {
            out.push("scroll".into());
            push_opt(&mut out, a, "window", "--window");
            push_num(&mut out, a, "dx", "--dx");
            push_num(&mut out, a, "dy", "--dy");
            push_num(&mut out, a, "x", "--x");
            push_num(&mut out, a, "y", "--y");
            push_opt(&mut out, a, "shot_id", "--shot-id");
            push_flag(&mut out, a, "background", "--background");
        }
        "cua_drag_path" => {
            out.push("drag-path".into());
            let points = a
                .get("points")
                .cloned()
                .ok_or("drag_path requires points")?;
            out.push("--points".into());
            out.push(serde_json::to_string(&points).map_err(|e| e.to_string())?);
            push_opt(&mut out, a, "shot_id", "--shot-id");
        }
        "cua_launch" => {
            out.push("launch".into());
            match (s(a, "exe"), s(a, "aumid")) {
                (Some(exe), None) => {
                    out.push("--exe".into());
                    out.push(exe);
                }
                (None, Some(id)) => {
                    out.push("--aumid".into());
                    out.push(id);
                }
                _ => return Err("pass exactly one of exe or aumid".into()),
            }
            push_opt(&mut out, a, "args", "--args");
            push_opt(&mut out, a, "cwd", "--cwd");
            push_flag(&mut out, a, "foreground", "--foreground");
            push_flag(&mut out, a, "minimized", "--minimized");
        }
        "cua_activate" => {
            out.push("activate".into());
            push_opt(&mut out, a, "window", "--window");
        }
        "cua_wait" => {
            out.push("wait".into());
            push_opt(&mut out, a, "window", "--window");
            push_flag(&mut out, a, "gone", "--gone");
            push_flag(&mut out, a, "foreground", "--foreground");
            push_num(&mut out, a, "index", "--index");
            push_opt(&mut out, a, "value", "--value");
            push_opt(&mut out, a, "toggle", "--toggle");
            if let Some(v) = a.get("selected").and_then(|x| x.as_bool()) {
                out.push("--selected".into());
                out.push(v.to_string());
            }
            push_opt(&mut out, a, "expanded", "--expanded");
            push_flag(&mut out, a, "enabled", "--enabled");
            push_num(&mut out, a, "timeout_ms", "--timeout-ms");
            push_num(&mut out, a, "interval_ms", "--interval-ms");
        }
        "cua_verify" => {
            out = vec!["verify".into()];
            push_opt(&mut out, a, "window", "--window");
            push_opt(&mut out, a, "json", "--json");
            push_num(&mut out, a, "timeout_ms", "--timeout-ms");
            push_num(&mut out, a, "interval_ms", "--interval-ms");
        }
        "cua_settle" => {
            out = vec!["settle".into()];
            push_opt(&mut out, a, "window", "--window");
            push_num(&mut out, a, "idle_ms", "--idle-ms");
            push_num(&mut out, a, "timeout_ms", "--timeout-ms");
        }
        "cua_batch" => {
            out.push("batch".into());
            let steps = a.get("steps").cloned().ok_or("batch requires steps")?;
            let path = std::env::temp_dir().join(format!(
                "cua-mcp-batch-{}-{}.json",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_millis())
                    .unwrap_or(0)
            ));
            let doc = if let Some(text) = steps.as_str() {
                text.as_bytes().to_vec()
            } else {
                serde_json::to_vec(&json!({"steps": steps})).map_err(|e| e.to_string())?
            };
            std::fs::write(&path, doc).map_err(|e| format!("write batch file: {e}"))?;
            out.push("--file".into());
            out.push(path.to_string_lossy().to_string());
            push_flag(&mut out, a, "continue_on_error", "--continue-on-error");
        }
        "cua_python" => {
            out.push("python".into());
            if let Some(code) = s(a, "code") {
                out.push("-c".into());
                out.push(code);
            }
            push_num(&mut out, a, "timeout_ms", "--timeout-ms");
            push_flag(&mut out, a, "fresh", "--fresh");
        }
        "cua_rec" => {
            out.push("rec".into());
            let action = s(a, "action").unwrap_or_else(|| "status".into());
            out.push(action.clone());
            if action == "start" {
                push_opt(&mut out, a, "window", "--window");
                push_num(&mut out, a, "fps", "--fps");
                push_opt(&mut out, a, "out", "--out");
                push_num(&mut out, a, "max_seconds", "--max-seconds");
            }
        }
        "cua_doctor" => {
            out.push("doctor".into());
            out.push("--json".into());
        }
        other => return Err(format!("unknown tool \"{other}\"")),
    }
    Ok(out)
}
