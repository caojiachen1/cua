// mcp.rs — desktop MCP server.
//
// `cua mcp` speaks newline-delimited JSON-RPC 2.0 on stdin/stdout and exposes a
// small, stable tool surface. Typed tools run the real CLI as a child process
// with `--brief`, so the MCP world and the CLI world cannot drift: a tool call
// produces exactly the receipt/observation a shell user would see, and the
// subprocess boundary keeps stdout clean for the protocol.
//
// Tools are intentionally fewer than the CLI: the agent-facing core loop plus
// vision/perception/locator/window helpers. `cua_cli` is the escape hatch that
// runs any CLI command verbatim, so reachability is 84/84 without making every
// command a tool; it does not inject `--brief`.
use base64::Engine as _;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{BufRead, Write as _};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use crate::exec_worker::{
    call_worker, kill_worker, CallOutcome, CheckoutError, PooledWorker, WorkerPool,
};

const PROTOCOL: &str = "2025-06-18";
const SUPPORTED_PROTOCOLS: &[&str] = &["2025-06-18", "2025-03-26", "2024-11-05"];

/// Answer with the client's version when supported, otherwise with our latest.
/// The spec forbids silently echoing a version we do not implement.
fn negotiate_protocol(requested: Option<&str>) -> &'static str {
    requested
        .and_then(|v| SUPPORTED_PROTOCOLS.iter().find(|x| **x == v).copied())
        .unwrap_or(PROTOCOL)
}

fn id_key(id: &Value) -> String {
    id.to_string()
}

fn mutating_tool(name: &str) -> bool {
    matches!(
        name,
        "cua_click"
            | "cua_type"
            | "cua_key"
            | "cua_set_value"
            | "cua_set_text"
            | "cua_scroll"
            | "cua_drag_path"
            | "cua_launch"
            | "cua_activate"
            | "cua_batch"
            | "cua_python"
            | "cua_rec"
            | "cua_cli"
            | "cua_window"
            | "cua_locator"
    )
}

/// The process that spawned this MCP server (the AI client). Child tool calls
/// inherit it as a protected PID so an agent cannot type into its own chat
/// window by accident. A launcher in between is skipped.
fn mcp_host_pid() -> u32 {
    static HOST: OnceLock<u32> = OnceLock::new();
    *HOST.get_or_init(|| {
        let me = std::process::id();
        let Some((mut ppid, mut name)) = crate::process::entry(me) else {
            return 0;
        };
        if name.eq_ignore_ascii_case("cua.exe") || name.eq_ignore_ascii_case("cua-core.exe") {
            if let Some((next_ppid, next_name)) = crate::process::entry(ppid) {
                ppid = next_ppid;
                name = next_name;
            }
        }
        if ppid == 0
            || name.eq_ignore_ascii_case("explorer.exe")
            || name.eq_ignore_ascii_case("svchost.exe")
        {
            return 0;
        }
        ppid
    })
}

pub fn serve_stdio() -> ! {
    eprintln!("[cua-mcp] cua {} stdio server started", env!("CARGO_PKG_VERSION"));
    let stdin = std::io::stdin();
    let out = Arc::new(Mutex::new(std::io::stdout()));
    // request id -> cancellation token, so `notifications/cancelled` can stop a
    // running tool instead of waiting for its deadline.
    let cancels: Arc<Mutex<HashMap<String, Arc<AtomicBool>>>> = Arc::new(Mutex::new(HashMap::new()));
    let mut workers: Vec<std::thread::JoinHandle<()>> = Vec::new();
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
        let method = msg
            .get("method")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let params = msg.get("params").cloned().unwrap_or(json!({}));
        if id.is_null() {
            if method == "notifications/cancelled" {
                if let Some(key) = params.get("requestId").map(id_key) {
                    if let Ok(map) = cancels.lock() {
                        if let Some(token) = map.get(&key) {
                            token.store(true, Ordering::SeqCst);
                        }
                    }
                }
            }
            continue; // other notifications need no answer
        }
        let key = id_key(&id);
        let token = Arc::new(AtomicBool::new(false));
        if let Ok(mut map) = cancels.lock() {
            map.insert(key.clone(), token.clone());
        }
        let out = Arc::clone(&out);
        let cancels = Arc::clone(&cancels);
        // One worker per request: the read loop must stay free to receive
        // cancellations while a long tool (state/batch/python) is running.
        // Finished workers are reaped here so a long-lived server does not
        // accumulate one handle per request forever.
        workers.retain(|worker| !worker.is_finished());
        workers.push(std::thread::spawn(move || {
            // A panic in a tool must still answer its id: without this, the
            // worker dies mid-dispatch and the client waits out its own
            // timeout with no error to show for it.
            let reply = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                dispatch(&method, &params, &token)
            })) {
                Ok(Ok(result)) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
                Ok(Err((code, message))) => json!({
                    "jsonrpc": "2.0", "id": id,
                    "error": {"code": code, "message": crate::util::scrub_diagnostic(&message), "data": Value::Null},
                }),
                Err(_) => json!({
                    "jsonrpc": "2.0", "id": id,
                    "error": {"code": -32603, "message": "internal error: the tool panicked; the action may have landed", "data": Value::Null},
                }),
            };
            if let Ok(mut map) = cancels.lock() {
                // A retried id installs a new token; the old worker must not
                // remove the entry the newer request depends on.
                let ours = map.get(&key).map(|t| Arc::ptr_eq(t, &token)).unwrap_or(false);
                if ours {
                    map.remove(&key);
                }
            }
            if let Ok(mut w) = out.lock() {
                let _ = writeln!(w, "{reply}");
                let _ = w.flush();
            }
        }));
    }
    // A piped client may close stdin right after its last request (the
    // `--verify` handshake does). Drain in-flight work so those replies are not
    // lost to process::exit.
    for worker in workers {
        let _ = worker.join();
    }
    eprintln!("[cua-mcp] stdin closed; exiting");
    std::process::exit(0);
}

type RpcError = (i64, String);

fn dispatch(method: &str, params: &Value, cancel: &Arc<AtomicBool>) -> Result<Value, RpcError> {
    match method {
        "initialize" => {
            let requested = params.get("protocolVersion").and_then(|v| v.as_str());
            // Warm the first tool worker while the client is still composing
            // its first call, so the first tools/call does not pay process
            // startup. Skipped under cfg(test): current_exe is the test harness.
            if !cfg!(test) {
                prewarm_workers();
            }
            Ok(json!({
                "protocolVersion": negotiate_protocol(requested),
                "capabilities": {"tools": {"listChanged": false}},
                "serverInfo": {"name": "cua", "version": env!("CARGO_PKG_VERSION")},
                "instructions": "Drive the local Windows desktop cheaply: prefer text over pixels. `cua_find` returns one line per element (index, role, name, rect) and its indices feed `cua_click`; `cua_text` reads a document/field without a screenshot; `cua_advise` says how a window wants to be driven before you try. `cua_batch` runs a whole step list in one call, which is the main token saver. Fall back to `cua_state` (view=image) only when the tree is empty, and pass `revision`/`shot_id` back on the next action.",
            }))
        }
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({"tools": catalog()})),
        "tools/call" => tools_call(params, cancel),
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
            "Observe one window: accessibility tree + revision, and by default no screenshot (token-lean). Pass view=image or view=both for a screenshot. Use `since` to ask for no_change/diff instead of a full tree.",
            json!({
                "type": "object",
                "properties": {
                    "window": {"type": "string", "description": "title substring, title:Exact, process:name.exe, class:X, pid:N, or hwnd"},
                    "depth": {"type": "integer", "minimum": 1, "maximum": 40},
                    "view": {"type": "string", "enum": ["controls", "image", "both"], "default": "controls", "description": "controls omits the screenshot; image/both capture it"},
                    "no_shot": {"type": "boolean", "description": "legacy alias for view=controls"},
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
                    "clipboard_restore": {"type": "boolean", "description": "with paste: restore the previous clipboard afterwards (default true)"},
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
            "Run a sequence of CLI steps in one call; all steps are pre-validated, and a physical mouse movement by the user aborts the rest.",
            json!({
                "type": "object",
                "properties": {
                    "steps": {"type": "array", "items": {"type": "array", "items": {"type": "string"}}, "description": "each step is an argv array, e.g. [\"click\",\"--window\",\"Notepad\",\"--index\",\"4\"]"},
                    "continue_on_error": {"type": "boolean"},
                    "preflight": {"type": "boolean", "description": "parse every static step before executing any (default true)"},
                    "abort_on_mouse_move": {"type": "boolean", "description": "stop the batch when the user moves the physical mouse (default true)"}
                },
                "required": ["steps"],
                "additionalProperties": false
            }),
        ),
        tool(
            "cua_text",
            "Read text from a window: the whole-window tail of Text/Edit/Document controls (deduped), or one element via TextPattern when index is given.",
            json!({
                "type": "object",
                "properties": {
                    "window": {"type": "string"},
                    "index": {"type": "integer", "minimum": 0, "description": "read this element via TextPattern instead of the window tail"},
                    "max_chars": {"type": "integer", "minimum": 1, "description": "maximum characters returned (default 4000)"},
                    "depth": {"type": "integer", "minimum": 1, "maximum": 40, "description": "tree depth for the whole-window tail (default 24)"}
                },
                "required": ["window"],
                "additionalProperties": false
            }),
        ),
        tool(
            "cua_find",
            "Find elements and return one compact line each: index, role, name, rect, and value/state when present. The cheap locator: use it before cua_state, then pass the returned index to cua_click.",
            json!({
                "type": "object",
                "properties": {
                    "window": {"type": "string", "description": "title substring, title:Exact, process:name.exe, class:X, pid:N, or hwnd"},
                    "name": {"type": "string", "description": "case-insensitive substring of the accessible name"},
                    "role": {"type": "string", "description": "control type or alias: button, edit, menu item, listitem, pane, ..."},
                    "aid": {"type": "string", "description": "case-insensitive substring of the automation id"},
                    "class": {"type": "string", "description": "case-insensitive substring of the window class"},
                    "text": {"type": "string", "description": "substring of the name or the value"},
                    "interactive": {"type": "boolean", "description": "only control types an agent can act on"},
                    "all": {"type": "boolean", "description": "keep unnamed Pane/Group/Custom nodes"},
                    "offscreen": {"type": "boolean", "description": "include offscreen elements"},
                    "limit": {"type": "integer", "minimum": 1, "maximum": 500, "default": 40},
                    "depth": {"type": "integer", "minimum": 1, "maximum": 40, "description": "tree depth (default 24)"}
                },
                "required": ["window"],
                "additionalProperties": false
            }),
        ),
        tool(
            "cua_advise",
            "Classify a window (accessible, sparse_tree, no_tree, tk_app, game, browser, elevated) and return the plan for driving it, plus owned popups.",
            json!({
                "type": "object",
                "properties": {"window": {"type": "string"}},
                "required": ["window"],
                "additionalProperties": false
            }),
        ),
        tool(
            "cua_set_text",
            "Replace a control's whole text with WM_SETTEXT: one call, no focus change, and it works for classic edits that expose no ValuePattern.",
            json!({
                "type": "object",
                "properties": {
                    "window": {"type": "string"},
                    "index": {"type": "integer", "minimum": 0, "description": "target this element's own field; omit for the first edit-like child"},
                    "text": {"type": "string"},
                    "verify": {"type": "boolean", "description": "read the text back and fail when it does not match"}
                },
                "required": ["window", "text"],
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
            "cua_shot",
            "Capture a window, the screen, or a region to a PNG/JPEG file and return it as image content.",
            json!({
                "type": "object",
                "properties": {
                    "window": {"type": "string"},
                    "screen": {"type": "boolean", "description": "capture the whole virtual screen instead of one window"},
                    "region": {"type": "string", "description": "crop as x,y,w,h in captured-image pixels"},
                    "max_size": {"type": "integer", "minimum": 0, "description": "downscale so the long edge is at most this many pixels (default 1568; 0 keeps native)"},
                    "max_pixels": {"type": "integer", "minimum": 0, "description": "downscale so the image has at most this many pixels"},
                    "jpeg": {"type": "boolean"},
                    "quality": {"type": "integer", "minimum": 1, "maximum": 100},
                    "out": {"type": "string", "description": "output path; a temp .png is used when omitted"}
                },
                "additionalProperties": false
            }),
        ),
        tool(
            "cua_ocr",
            "Run local OCR over a window, the screen, or an image file; returns lines with boxes.",
            json!({
                "type": "object",
                "properties": {
                    "window": {"type": "string"},
                    "screen": {"type": "boolean"},
                    "file": {"type": "string"},
                    "max_lines": {"type": "integer", "minimum": 1},
                    "regex": {"type": "string"},
                    "backend": {"type": "string", "enum": ["windows", "ppocr"]},
                    "min_confidence": {"type": "number", "minimum": 0, "maximum": 1}
                },
                "additionalProperties": false
            }),
        ),
        tool(
            "cua_ground",
            "Resolve a text query to UIA element indices and screen coordinates.",
            json!({
                "type": "object",
                "properties": {
                    "window": {"type": "string"},
                    "query": {"type": "string"}
                },
                "required": ["window", "query"],
                "additionalProperties": false
            }),
        ),
        tool(
            "cua_window",
            "Window lifecycle: close, resize, minimize, maximize or restore.",
            json!({
                "type": "object",
                "properties": {
                    "action": {"type": "string", "enum": ["close", "resize", "minimize", "maximize", "restore"]},
                    "window": {"type": "string"},
                    "width": {"type": "integer", "minimum": 50},
                    "height": {"type": "integer", "minimum": 50},
                    "x": {"type": "integer"},
                    "y": {"type": "integer"},
                    "confirm": {"type": "boolean", "description": "required for close (Always-Confirm level)"}
                },
                "required": ["action", "window"],
                "additionalProperties": false
            }),
        ),
        tool(
            "cua_locator",
            "Save, resolve, inspect or act through a stable element locator.",
            json!({
                "type": "object",
                "properties": {
                    "action": {"type": "string", "enum": ["save", "list", "show", "delete", "click", "set_value", "get_value", "toggle", "select", "expand"]},
                    "name": {"type": "string"},
                    "window": {"type": "string", "description": "save only"},
                    "index": {"type": "integer", "minimum": 0, "description": "save only"},
                    "value": {"type": "string", "description": "set_value only"},
                    "clear": {"type": "boolean", "description": "set_value only"},
                    "double": {"type": "boolean"},
                    "right": {"type": "boolean"},
                    "middle": {"type": "boolean"},
                    "background": {"type": "boolean"},
                    "on": {"type": "boolean", "description": "toggle only: force on"},
                    "off": {"type": "boolean", "description": "toggle only: force off"},
                    "collapse": {"type": "boolean", "description": "expand action only: collapse instead"}
                },
                "required": ["action"],
                "additionalProperties": false
            }),
        ),
        tool(
            "cua_cli",
            "Run any CUA CLI command and return its parsed receipt. Equivalent to invoking cua.exe directly; use `cua help --json` for the command table.",
            json!({
                "type": "object",
                "properties": {
                    "argv": {"type": "array", "items": {"type": "string"}, "minItems": 1, "description": "command and flags, e.g. [\"ocr\",\"--window\",\"Notepad\"]"},
                    "timeout_ms": {"type": "integer", "minimum": 1, "maximum": 300000},
                    "stdin": {"type": "string", "description": "optional text piped to the command's stdin"}
                },
                "required": ["argv"],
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

fn read_only_tool(name: &str) -> bool {
    matches!(
        name,
        "cua_apps"
            | "cua_state"
            | "cua_text"
            | "cua_doctor"
            | "cua_verify"
            | "cua_settle"
            | "cua_wait"
            | "cua_shot"
            | "cua_ocr"
            | "cua_ground"
    )
}

fn destructive_tool(name: &str) -> bool {
    matches!(
        name,
        "cua_key" | "cua_set_value" | "cua_launch" | "cua_window" | "cua_batch" | "cua_python" | "cua_cli"
    )
}

fn tool(name: &str, description: &str, mut input_schema: Value) -> Value {
    if let Some(props) = input_schema
        .get_mut("properties")
        .and_then(|p| p.as_object_mut())
    {
        if mutating_tool(name) {
            props.insert(
                "operation_id".into(),
                json!({
                    "type": "string",
                    "description": "idempotency key: replaying the same id with the same arguments returns the cached result instead of delivering input twice"
                }),
            );
        }
        props.insert(
            "full".into(),
            json!({
                "type": "boolean",
                "description": "return the full receipt/observation instead of the compact --brief view"
            }),
        );
    }
    let read_only = read_only_tool(name);
    let cmd = name.strip_prefix("cua_").unwrap_or(name);
    // The CLI's "window" command mints handles. The MCP tool instead
    // dispatches window lifecycle actions, including close.
    let title = if name == "cua_window" {
        description
    } else {
        crate::surface::about(cmd).unwrap_or(description)
    };
    json!({
        "name": name,
        "title": title,
        "description": description,
        "annotations": {
            "readOnlyHint": read_only,
            "destructiveHint": destructive_tool(name),
            "idempotentHint": read_only,
            "openWorldHint": matches!(name, "cua_cli" | "cua_launch" | "cua_batch" | "cua_python"),
        },
        "inputSchema": input_schema
    })
}

fn profile_kind(client: &str) -> Option<&'static str> {
    match client {
        "desktop" | "json" | "generic" | "claude" | "claude-code" | "cursor" | "antigravity"
        | "windsurf" => Some("json"),
        "agent" | "toml" | "codex" => Some("toml"),
        _ => None,
    }
}

fn unknown_client(client: &str) -> String {
    format!(
        "unknown client profile \"{client}\"; use desktop, agent, claude, codex, cursor, antigravity, windsurf or generic (or pass --path)"
    )
}

pub fn client_entry(client: &str, exe: &str) -> Value {
    let mut entry = json!({"command": exe, "args": ["mcp"]});
    if matches!(client, "claude" | "claude-code") {
        entry["type"] = json!("stdio");
    }
    entry
}

/// The config text a client needs, for `cua mcp --config`.
pub fn client_snippet(client: &str, exe: &str) -> Result<String, String> {
    let kind = profile_kind(client).ok_or_else(|| unknown_client(client))?;
    if kind == "toml" {
        let quoted = serde_json::to_string(exe).map_err(|e| e.to_string())?;
        Ok(format!(
            "[mcp_servers.cua]\ncommand = {quoted}\nargs = [\"mcp\"]\n"
        ))
    } else {
        let root = json!({"mcpServers": {"cua": client_entry(client, exe)}});
        serde_json::to_string_pretty(&root).map_err(|e| e.to_string())
    }
}

/// Register this executable in an MCP client config. `path` overrides the
/// default location, which also makes the merge testable without touching the
/// user's real client files.
pub fn install_client(client: &str, path: Option<&str>) -> Result<Value, String> {
    let exe = std::env::current_exe()
        .map_err(|e| format!("current_exe: {e}"))?
        .to_string_lossy()
        .to_string();
    let kind = profile_kind(client).ok_or_else(|| unknown_client(client))?;
    let target = match path {
        Some(p) if !p.trim().is_empty() => std::path::PathBuf::from(p),
        _ => default_client_path(client)?,
    };
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("create {}: {e}", parent.display()))?;
    }
    let entry = client_entry(client, &exe);
    let (installed, replaced, detail) = if kind == "json" {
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
        servers.insert("cua".into(), entry.clone());
        let text = serde_json::to_string_pretty(&root).map_err(|e| e.to_string())?;
        write_with_backup(&target, &format!("{text}\n"))?;
        let check = std::fs::read_to_string(&target)
            .ok()
            .and_then(|t| serde_json::from_str::<Value>(&t).ok())
            .and_then(|v| v["mcpServers"]["cua"]["command"].as_str().map(str::to_string));
        if check.as_deref() != Some(exe.as_str()) {
            return Err(format!(
                "wrote {} but the re-read entry does not point at {exe}",
                target.display()
            ));
        }
        (true, replaced, "installed")
    } else {
        let text = if target.exists() {
            std::fs::read_to_string(&target)
                .map_err(|e| format!("read {}: {e}", target.display()))?
        } else {
            String::new()
        };
        if text.contains("[mcp_servers.cua]") {
            (
                false,
                false,
                "already configured; edit the existing [mcp_servers.cua] block if the path changed",
            )
        } else {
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
            let check = std::fs::read_to_string(&target).unwrap_or_default();
            if !check.contains("[mcp_servers.cua]") {
                return Err(format!("wrote {} but the block is missing", target.display()));
            }
            (true, false, "appended")
        }
    };
    Ok(json!({
        "schema": "cua-mcp-install-v1",
        "client": client,
        "path": target.to_string_lossy(),
        "installed": installed,
        "replaced": replaced,
        "validated": true,
        "detail": detail,
        "entry": entry,
    }))
}

fn default_client_path(client: &str) -> Result<std::path::PathBuf, String> {
    let home = std::env::var("USERPROFILE")
        .or_else(|_| std::env::var("HOME"))
        .map_err(|_| "cannot resolve home directory".to_string())?;
    let home = std::path::PathBuf::from(home);
    match client {
        "desktop" | "json" | "generic" => Ok(home.join(".cua").join("mcp.json")),
        "agent" | "toml" => Ok(home.join(".cua").join("mcp.toml")),
        "codex" => Ok(home.join(".codex").join("config.toml")),
        "claude" | "claude-code" => Ok(home.join(".claude.json")),
        "cursor" => Ok(home.join(".cursor").join("mcp.json")),
        "antigravity" => Ok(home.join(".gemini").join("config").join("mcp_config.json")),
        "windsurf" => Ok(home.join(".codeium").join("windsurf").join("mcp_config.json")),
        other => Err(unknown_client(other)),
    }
}

fn command_exists(command: &str) -> bool {
    let p = std::path::Path::new(command);
    if p.is_file() {
        return true;
    }
    if command.contains('\\') || command.contains('/') {
        return false;
    }
    std::env::var_os("PATH")
        .map(|paths| {
            std::env::split_paths(&paths)
                .any(|dir| dir.join(command).is_file())
        })
        .unwrap_or(false)
}

fn toml_cua_entry(text: &str) -> Option<(String, Vec<String>)> {
    let mut in_section = false;
    let mut command: Option<String> = None;
    let mut args: Vec<String> = Vec::new();
    for line in text.lines() {
        let t = line.trim();
        if t.starts_with('[') {
            in_section = t == "[mcp_servers.cua]";
            continue;
        }
        if !in_section || t.starts_with('#') {
            continue;
        }
        if let Some(rest) = t.strip_prefix("command") {
            if let Some(eq) = rest.find('=') {
                command = Some(
                    rest[eq + 1..]
                        .trim()
                        .trim_matches('"')
                        .replace("\\\\", "\\"),
                );
            }
        } else if t.starts_with("args") && t.contains("\"mcp\"") {
            args = vec!["mcp".into()];
        }
    }
    command.map(|c| (c, args))
}

fn handshake(command: &str, args: &[String]) -> (bool, bool, usize, String) {
    let mut cmd = Command::new(command);
    cmd.args(args);
    cmd.env("CUA_MCP", "1");
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => return (false, false, 0, format!("spawn failed: {e}")),
    };
    let _ = crate::job::adopt(&child);
    let Some(mut stdin) = child.stdin.take() else {
        return (false, false, 0, "no stdin pipe".into());
    };
    let init = json!({
        "jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": {
            "protocolVersion": PROTOCOL,
            "capabilities": {},
            "clientInfo": {"name": "cua-verify", "version": env!("CARGO_PKG_VERSION")}
        }
    });
    let list = json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}});
    let _ = writeln!(stdin, "{init}");
    let _ = writeln!(stdin, "{list}");
    let _ = stdin.flush();
    drop(stdin);

    let Some(stdout) = child.stdout.take() else {
        return (false, false, 0, "no stdout pipe".into());
    };
    let (tx, rx) = std::sync::mpsc::channel::<String>();
    std::thread::spawn(move || {
        for line in std::io::BufReader::new(stdout).lines().map_while(Result::ok) {
            if tx.send(line).is_err() {
                break;
            }
        }
    });

    let mut init_ok = false;
    let mut tools_ok = false;
    let mut tool_count = 0usize;
    let mut detail = String::new();
    let mut got_init = false;
    let mut got_tools = false;
    for _ in 0..10 {
        if got_init && got_tools {
            break;
        }
        match rx.recv_timeout(std::time::Duration::from_secs(20)) {
            Ok(line) => {
                let Ok(v) = serde_json::from_str::<Value>(&line) else {
                    continue;
                };
                match v["id"].as_i64() {
                    Some(1) => {
                        got_init = true;
                        init_ok = v["result"]["serverInfo"]["name"].as_str() == Some("cua");
                    }
                    Some(2) => {
                        got_tools = true;
                        if let Some(names) = v["result"]["tools"]
                            .as_array()
                            .map(|a| {
                                a.iter()
                                    .filter_map(|t| t["name"].as_str().map(str::to_string))
                                    .collect::<Vec<_>>()
                            })
                        {
                            tool_count = names.len();
                            let required = [
                                "cua_state",
                                "cua_click",
                                "cua_type",
                                "cua_verify",
                                "cua_text",
                                "cua_cli",
                                "cua_shot",
                                "cua_ocr",
                                "cua_ground",
                                "cua_window",
                                "cua_locator",
                            ];
                            tools_ok = tool_count >= 24
                                && required.iter().all(|r| names.iter().any(|n| n == r));
                            if !tools_ok {
                                detail = format!(
                                    "tool surface incomplete: {tool_count} tools, missing {:?}",
                                    required
                                        .iter()
                                        .filter(|r| !names.iter().any(|n| n == *r))
                                        .collect::<Vec<_>>()
                                );
                            }
                        }
                    }
                    _ => {}
                }
            }
            Err(_) => {
                detail = "timed out waiting for MCP initialize/tools/list".into();
                break;
            }
        }
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break;
            }
        }
    }
    (init_ok, tools_ok, tool_count, detail)
}

/// Validate the installed entry and speak initialize + tools/list to it.
/// No tools/call is ever sent, so the check has no desktop side effects.
pub fn verify_client(client: &str, path: Option<&str>) -> Result<Value, String> {
    let kind = profile_kind(client).ok_or_else(|| unknown_client(client))?;
    let target = match path {
        Some(p) if !p.trim().is_empty() => std::path::PathBuf::from(p),
        _ => default_client_path(client)?,
    };
    let mut checks: Vec<Value> = Vec::new();
    let raw = match std::fs::read_to_string(&target) {
        Ok(t) => {
            checks.push(json!({"id": "config", "ok": true, "detail": target.to_string_lossy()}));
            t
        }
        Err(e) => {
            checks.push(json!({
                "id": "config", "ok": false,
                "detail": format!("cannot read {}: {e}", target.display())
            }));
            return Ok(json!({
                "schema": "cua-mcp-verify-v1", "client": client,
                "path": target.to_string_lossy(), "ok": false,
                "side_effects": "none (initialize + tools/list only; no tools/call)", "checks": checks,
            }));
        }
    };
    let entry = if kind == "json" {
        serde_json::from_str::<Value>(&raw)
            .ok()
            .and_then(|v| {
                let e = &v["mcpServers"]["cua"];
                let command = e["command"].as_str()?.to_string();
                let args = e["args"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(|x| x.as_str().map(str::to_string))
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                Some((command, args))
            })
    } else {
        toml_cua_entry(&raw)
    };
    let Some((command, args)) = entry else {
        checks.push(json!({"id": "entry", "ok": false, "detail": "mcpServers.cua / [mcp_servers.cua] not found"}));
        return Ok(json!({
            "schema": "cua-mcp-verify-v1", "client": client,
            "path": target.to_string_lossy(), "ok": false,
            "side_effects": "none (initialize + tools/list only; no tools/call)", "checks": checks,
        }));
    };
    checks.push(json!({"id": "entry", "ok": true, "detail": {"command": command, "args": args}}));
    let cmd_ok = command_exists(&command);
    checks.push(json!({
        "id": "command", "ok": cmd_ok,
        "detail": if cmd_ok { format!("{command} exists") } else { format!("{command} not found") }
    }));
    let args_ok = args.iter().any(|a| a == "mcp");
    checks.push(json!({
        "id": "args", "ok": args_ok,
        "detail": if args_ok { "args include mcp".to_string() } else { format!("args do not include mcp: {args:?}") }
    }));
    if cmd_ok && args_ok {
        let (init_ok, tools_ok, tool_count, detail) = handshake(&command, &args);
        checks.push(json!({
            "id": "initialize", "ok": init_ok,
            "detail": if init_ok { "serverInfo.name=cua".to_string() } else { "initialize failed or serverInfo.name != cua".to_string() }
        }));
        checks.push(json!({
            "id": "tools_list", "ok": tools_ok,
            "detail": if tools_ok { format!("{tool_count} tools") } else if detail.is_empty() { "tools/list failed".to_string() } else { detail }
        }));
    }
    let ok = checks.iter().all(|c| c["ok"].as_bool() == Some(true));
    Ok(json!({
        "schema": "cua-mcp-verify-v1",
        "client": client,
        "path": target.to_string_lossy(),
        "ok": ok,
        "side_effects": "none (initialize + tools/list only; no tools/call)",
        "checks": checks,
    }))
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


fn tools_call(params: &Value, cancel: &Arc<AtomicBool>) -> Result<Value, RpcError> {
    let name = params
        .get("name")
        .and_then(|v| v.as_str())
        .ok_or((-32602, "tools/call requires name".to_string()))?;
    let mut args = match params.get("arguments") {
        None | Some(Value::Null) => json!({}),
        Some(v) if v.is_object() => v.clone(),
        // Indexing a non-object (the default-`out` write below) panics, which
        // would lose the reply for this id; wrong-typed arguments is a
        // protocol error, not a crash.
        Some(_) => return Err((-32602, "arguments must be a JSON object".to_string())),
    };
    // A screenshot tool without `out` still needs a file to hand back as image
    // content; generate the path here so the receipt and the image agree.
    if name == "cua_shot" && s(&args, "out").is_none() {
        let path = std::env::temp_dir().join(format!(
            "cua-shot-{}-{}.png",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis())
                .unwrap_or(0)
        ));
        args["out"] = json!(path.to_string_lossy());
    }
    // Screenshots are billed as image tokens: default to a 1568-pixel long edge
    // so a 4K window does not cost 4x a useful one. Callers can opt out with
    // max_size=0 (native) or set their own budget.
    if name == "cua_shot" && args.get("max_size").is_none() && args.get("max_pixels").is_none() {
        args["max_size"] = json!(1568);
    }
    let operation_id = args
        .get("operation_id")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let cache = if operation_id.is_some() && mutating_tool(name) && crate::idempotency::OpCache::enabled() {
        Some(crate::idempotency::OpCache::open())
    } else {
        None
    };
    let fp = operation_id
        .as_ref()
        .map(|_| crate::idempotency::fingerprint(name, &args));
    if let (Some(cache), Some(id), Some(fp)) = (&cache, &operation_id, &fp) {
        if let Err(e) = crate::idempotency::valid_operation_id(id) {
            return Ok(tool_error(&format!("INVALID_OPERATION_ID: {e}")));
        }
        match cache.lookup(id, fp) {
            crate::idempotency::Lookup::Hit { result, age_ms } => {
                return Ok(dedup_result(result, id, age_ms));
            }
            crate::idempotency::Lookup::Conflict {
                existing_fingerprint,
                age_ms,
            } => {
                return Ok(tool_error(&format!(
                    "OPERATION_ID_CONFLICT: operation_id '{id}' was first used {age_ms} ms ago with different arguments (fingerprint {existing_fingerprint}); use a new id for a different action"
                )));
            }
            crate::idempotency::Lookup::Miss => {}
        }
    }

    let argv = build_argv(name, &args).map_err(|e| (-32602, e))?;
    let timeout_ms = tool_timeout_ms(name, &args);
    let stdin_text = s(&args, "stdin");
    let mut run = run_cua(
        &argv,
        timeout_ms,
        name == "cua_batch",
        stdin_text.as_deref(),
        cancel,
    )
    .map_err(|e| (-32000, e))?;
    run.stderr = crate::util::scrub_diagnostic(&run.stderr).into_owned();
    if run.code != 0 {
        // Scrub the object before producing either MCP representation or
        // caching the error. Avoid regex edits to JSON escape sequences.
        run.stdout = scrub_failure(&run.stdout);
    }
    if run.code == 124 || run.code == 130 {
        let (error, text) = if run.code == 124 {
            ("MCP_TOOL_TIMEOUT", run.stderr)
        } else {
            ("MCP_TOOL_CANCELLED", run.stderr)
        };
        let result = json!({
            "content": [{"type": "text", "text": text}],
            "structuredContent": {
                "error": error,
                "timeout_ms": timeout_ms,
                "dispatched": "unknown",
                "suggestion": "observe the target before retrying; a timed-out or cancelled action may have landed"
            },
            "isError": true,
        });
        // Cache the timeout/cancel too: retrying the same operation_id must not
        // deliver the action a second time when the first may have landed.
        if let (Some(cache), Some(id), Some(fp)) = (&cache, &operation_id, &fp) {
            if let Err(e) = cache.store(id, fp, &result) {
                eprintln!("[cua-mcp] operation cache write failed: {e}");
            }
        }
        return Ok(result);
    }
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
    if !parsed.is_null() {
        attach_images(&mut content, &parsed);
    }
    if name == "cua_shot" {
        if let Some(out) = s(&args, "out") {
            if !parsed["path"].as_str().map(|p| p == out).unwrap_or(false) {
                attach_image(&mut content, &out);
            }
        }
    }
    let result = json!({
        "content": content,
        "structuredContent": if parsed.is_null() { json!({"stdout": run.stdout, "stderr": run.stderr}) } else { parsed },
        "isError": run.code != 0,
    });
    if let (Some(cache), Some(id), Some(fp)) = (&cache, &operation_id, &fp) {
        // One operation_id names one logical action. Refusals (exit 2, nothing
        // delivered) stay retryable; anything else — success, partial, failed
        // after delivery — is cached so a retry cannot duplicate side effects.
        if run.code != 2 {
            if let Err(e) = cache.store(id, fp, &result) {
                eprintln!("[cua-mcp] operation cache write failed: {e}");
            }
        }
    }
    Ok(result)
}

/// Screenshots and other image artifacts become MCP image blocks, not base64
/// text. Finding them by convention means every tool (including cua_cli) can
/// hand back pixels without a bespoke branch.
fn attach_images(content: &mut Vec<Value>, value: &Value) {
    let mut seen = std::collections::HashSet::new();
    for ptr in ["/screenshot/path", "/path", "/image", "/png", "/out"] {
        if let Some(p) = value.pointer(ptr).and_then(Value::as_str) {
            if seen.insert(p.to_string()) {
                attach_image(content, p);
            }
        }
    }
    if let Some(items) = value.get("outputs").and_then(Value::as_array) {
        for item in items {
            if let Some(p) = item.as_str().or_else(|| item.get("path").and_then(Value::as_str)) {
                if seen.insert(p.to_string()) {
                    attach_image(content, p);
                }
            }
        }
    }
}

fn attach_image(content: &mut Vec<Value>, path: &str) {
    let lower = path.to_ascii_lowercase();
    if !(lower.ends_with(".png")
        || lower.ends_with(".jpg")
        || lower.ends_with(".jpeg")
        || lower.ends_with(".webp"))
    {
        return;
    }
    let Ok(meta) = std::fs::metadata(path) else { return };
    // Keep the payload bounded; a huge screenshot is still available by path.
    if meta.len() > 4_000_000 {
        content.push(json!({
            "type": "text",
            "text": format!("image omitted from content: {path} is {} bytes (limit 4000000)", meta.len())
        }));
        return;
    }
    let Ok(bytes) = std::fs::read(path) else { return };
    let mime = if bytes.starts_with(b"\x89PNG") {
        "image/png"
    } else if bytes.starts_with(b"\xff\xd8") {
        "image/jpeg"
    } else if bytes.len() > 12 && &bytes[8..12] == b"WEBP" {
        "image/webp"
    } else {
        return;
    };
    let data = base64::engine::general_purpose::STANDARD.encode(bytes);
    content.push(json!({"type": "image", "data": data, "mimeType": mime}));
}

fn scrub_failure(text: &str) -> String {
    if let Ok(mut value) = serde_json::from_str::<Value>(text) {
        crate::util::redact_diagnostics(&mut value, &[]);
        value.to_string()
    } else {
        crate::util::scrub_diagnostic(text).into_owned()
    }
}

fn tool_error(message: &str) -> Value {
    let message = crate::util::scrub_diagnostic(message);
    json!({
        "content": [{"type": "text", "text": message}],
        "structuredContent": {"error": message},
        "isError": true,
    })
}

fn dedup_result(mut result: Value, operation_id: &str, age_ms: u64) -> Value {
    let timed_out =
        result["structuredContent"]["error"].as_str() == Some("MCP_TOOL_TIMEOUT");
    let note = if timed_out {
        format!(
            "DEDUP operation_id={operation_id} (cached timeout from {age_ms} ms ago; the original call may have landed — observe the target before retrying)"
        )
    } else {
        format!(
            "DEDUP operation_id={operation_id} (cached result from {age_ms} ms ago; this retry delivered no input)"
        )
    };
    if let Some(arr) = result["content"].as_array_mut() {
        arr.insert(0, json!({"type": "text", "text": note}));
    }
    if result["structuredContent"].is_object() {
        result["structuredContent"]["dedup"] = json!(true);
        result["structuredContent"]["operation_id"] = json!(operation_id);
        result["structuredContent"]["cached_age_ms"] = json!(age_ms);
    }
    result
}

// ---- warm tool workers ----------------------------------------------------
//
// A fresh cua-core child costs ~80-150 ms of process startup before the
// command even starts. The pool keeps a few `__exec-worker` processes warm:
// same binary, same CLI, same captured-stdout receipt as a cold child, but
// started once and reused for many tool calls. A timed-out or cancelled call
// still kills its worker (the guarantee that used to force a cold child every
// time); the pool replaces it on demand, and concurrent calls get concurrent
// workers. Set CUA_MCP_WORKERS=0 to opt out and spawn one cold child per call.

const CANCELLED_MESSAGE: &str = "MCP_TOOL_CANCELLED: the client cancelled this call; \
                                 the action may have landed — observe the target before retrying.";

fn workers_enabled() -> bool {
    !matches!(
        std::env::var("CUA_MCP_WORKERS").ok().as_deref(),
        Some("0") | Some("off") | Some("false")
    )
}

fn worker_cap() -> usize {
    std::env::var("CUA_MCP_WORKERS")
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .unwrap_or(4)
        .clamp(1, 16)
}

fn pool() -> &'static Arc<WorkerPool> {
    static POOL: OnceLock<Arc<WorkerPool>> = OnceLock::new();
    POOL.get_or_init(|| {
        let mut extra = vec![
            ("CUA_MCP".to_string(), "1".to_string()),
            ("CUA_CLI_HOST_ACTIVE".to_string(), "1".to_string()),
        ];
        let host = mcp_host_pid();
        if host != 0 {
            extra.push(("CUA_MCP_HOST_PID".to_string(), host.to_string()));
        }
        Arc::new(WorkerPool::new(worker_cap(), extra))
    })
}

/// The CUA_* environment a tool call would have inherited as a one-shot
/// child, plus the markers that keep the command inside the worker instead of
/// forwarding to the resident executor.
fn worker_env() -> HashMap<String, String> {
    let mut env: HashMap<String, String> = std::env::vars()
        .filter(|(key, _)| key.starts_with("CUA_"))
        .collect();
    env.insert("CUA_MCP".into(), "1".into());
    env.insert("CUA_CLI_HOST_ACTIVE".into(), "1".into());
    let host = mcp_host_pid();
    if host != 0 {
        env.insert("CUA_MCP_HOST_PID".into(), host.to_string());
    }
    env
}

/// Start one warm worker as soon as the client finishes the MCP handshake,
/// so the first tool call does not pay process startup.
fn prewarm_workers() {
    if workers_enabled() {
        pool().prewarm(1);
    }
}

fn run_cua(
    argv: &[String],
    timeout_ms: u64,
    kill_tree: bool,
    stdin_text: Option<&str>,
    cancel: &Arc<AtomicBool>,
) -> Result<Run, String> {
    if workers_enabled() {
        return run_cua_warm(argv, timeout_ms, kill_tree, stdin_text, cancel);
    }
    run_cua_child(argv, timeout_ms, kill_tree, stdin_text, cancel)
}

fn run_cua_warm(
    argv: &[String],
    timeout_ms: u64,
    kill_tree: bool,
    stdin_text: Option<&str>,
    cancel: &Arc<AtomicBool>,
) -> Result<Run, String> {
    use std::time::{Duration, Instant};
    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    let pool = pool();
    let cwd = std::env::current_dir()
        .ok()
        .map(|p| p.to_string_lossy().to_string());
    let env = worker_env();
    // run_cli_argv parses argv the way main() does: slot 0 is the program
    // name. A cold child gets it from std::env::args(); a pooled request has
    // to carry it explicitly.
    let mut full = Vec::with_capacity(argv.len() + 1);
    full.push("cua".to_string());
    full.extend_from_slice(argv);

    let mut last_err = String::new();
    for _attempt in 0..2 {
        let mut worker = match pool.checkout(Some(deadline), Some(cancel)) {
            Ok(w) => w,
            Err(CheckoutError::Cancelled) => {
                return Ok(Run {
                    code: 130,
                    stdout: String::new(),
                    stderr: CANCELLED_MESSAGE.to_string(),
                })
            }
            Err(CheckoutError::TimedOut) => {
                return Ok(Run {
                    code: 124,
                    stdout: String::new(),
                    stderr: format!(
                        "MCP_TOOL_TIMEOUT: the tool did not start within {timeout_ms} ms because \
                         every warm worker was busy; no action was dispatched. Raise \
                         CUA_MCP_WORKERS or CUA_MCP_TOOL_TIMEOUT_MS."
                    ),
                })
            }
            Err(CheckoutError::Failed(e)) => return Err(e),
        };
        let outcome = call_worker(
            &mut worker,
            &full,
            cwd.as_deref(),
            &env,
            stdin_text,
            Some(deadline),
            Some(cancel),
        );
        if let CallOutcome::Lost(detail) = &outcome {
            if detail.starts_with("write request") {
                // The request never reached the worker, so nothing ran: a
                // single retry on a fresh worker is safe.
                last_err = detail.clone();
                kill_worker(&mut worker, false);
                pool.discard();
                continue;
            }
        }
        return finish_warm(pool, worker, outcome, timeout_ms, kill_tree);
    }
    Err(format!("warm worker: {last_err}"))
}

fn finish_warm(
    pool: &Arc<WorkerPool>,
    mut worker: PooledWorker,
    outcome: CallOutcome,
    timeout_ms: u64,
    kill_tree: bool,
) -> Result<Run, String> {
    match outcome {
        CallOutcome::Reply(v) => {
            if v.get("ok").and_then(Value::as_bool) == Some(true) {
                let code = v.get("exit").and_then(Value::as_i64).unwrap_or(1) as i32;
                let out = v
                    .get("stdout")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let err = v
                    .get("stderr")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                pool.release(worker);
                Ok(Run {
                    code,
                    stdout: out,
                    stderr: err,
                })
            } else {
                let msg = v
                    .get("error")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown error")
                    .to_string();
                pool.release(worker);
                Err(format!("warm worker rejected the request: {msg}"))
            }
        }
        CallOutcome::TimedOut => {
            kill_worker(&mut worker, kill_tree);
            pool.discard();
            Ok(Run {
                code: 124,
                stdout: String::new(),
                stderr: format!(
                    "MCP_TOOL_TIMEOUT: the tool did not return within {timeout_ms} ms; \
                     the action may have landed — observe the target before retrying. \
                     Raise CUA_MCP_TOOL_TIMEOUT_MS if this command is legitimately slow."
                ),
            })
        }
        CallOutcome::Cancelled => {
            kill_worker(&mut worker, kill_tree);
            pool.discard();
            Ok(Run {
                code: 130,
                stdout: String::new(),
                stderr: CANCELLED_MESSAGE.to_string(),
            })
        }
        CallOutcome::Lost(detail) => {
            kill_worker(&mut worker, kill_tree);
            pool.discard();
            Ok(Run {
                code: 1,
                stdout: String::new(),
                stderr: format!(
                    "MCP_WORKER_LOST: the warm tool worker exited before replying ({detail}); \
                     the action may have landed — observe the target before retrying."
                ),
            })
        }
    }
}

/// Cold path: one fresh cua-core child per tool call (CUA_MCP_WORKERS=0).
fn run_cua_child(
    argv: &[String],
    timeout_ms: u64,
    kill_tree: bool,
    stdin_text: Option<&str>,
    cancel: &Arc<AtomicBool>,
) -> Result<Run, String> {
    let exe = std::env::current_exe().map_err(|e| format!("current_exe: {e}"))?;
    let mut cmd = Command::new(exe);
    cmd.env("CUA_MCP", "1");
    // Run the tool in this child, not in the resident executor: a tool that
    // exceeds its deadline must be killable. Forwarding would leave the real
    // work running in the daemon after the child is killed.
    cmd.env("CUA_CLI_HOST_ACTIVE", "1");
    let host = mcp_host_pid();
    if host != 0 {
        cmd.env("CUA_MCP_HOST_PID", host.to_string());
    }
    cmd.args(argv);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    // Never inherit the MCP server's stdin: that pipe carries JSON-RPC, and a
    // tool that reads it would swallow the next request.
    cmd.stdin(if stdin_text.is_some() { Stdio::piped() } else { Stdio::null() });
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| format!("spawn cua: {e}"))?;
    // Tool children die with the server: a killed MCP host must not leave a
    // half-finished click sequence running against the desktop.
    let _ = crate::job::adopt(&child);
    if let Some(text) = stdin_text {
        if let Some(mut pipe) = child.stdin.take() {
            // Write from a detached thread: a child that never reads its stdin
            // must not wedge this worker before the timeout loop below starts.
            // The deadline/cancel paths kill the child; the pipe then breaks
            // and the writer ends on its own.
            let owned = text.to_string();
            std::thread::spawn(move || {
                let _ = pipe.write_all(owned.as_bytes());
                let _ = pipe.flush();
            });
        }
    }
    // Drain both pipes while waiting: a batch echoes step stdout to stderr, and
    // a full pipe would deadlock the child before it can exit.
    let mut child_out = child.stdout.take();
    let mut child_err = child.stderr.take();
    let out_thread = child_out.take().map(|mut s| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = std::io::Read::read_to_end(&mut s, &mut buf);
            buf
        })
    });
    let err_thread = child_err.take().map(|mut s| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = std::io::Read::read_to_end(&mut s, &mut buf);
            buf
        })
    });
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(timeout_ms);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if cancel.load(Ordering::SeqCst) {
                    if kill_tree {
                        crate::process::terminate_tree(child.id());
                    }
                    let _ = child.kill();
                    let _ = child.wait();
                    return Ok(Run {
                        code: 130,
                        stdout: String::new(),
                        stderr: "MCP_TOOL_CANCELLED: the client cancelled this call; \
                                 the action may have landed — observe the target before retrying."
                            .to_string(),
                    });
                }
                if std::time::Instant::now() >= deadline {
                    // A batch step is a grandchild; kill the tree so it cannot
                    // keep delivering input after the tool call timed out.
                    if kill_tree {
                        crate::process::terminate_tree(child.id());
                    }
                    let _ = child.kill();
                    let _ = child.wait();
                    // Do not join the reader threads: a grandchild (batch step)
                    // may still hold the pipes open. Returning on time matters
                    // more than draining output we are discarding anyway.
                    return Ok(Run {
                        code: 124,
                        stdout: String::new(),
                        stderr: format!(
                            "MCP_TOOL_TIMEOUT: the tool did not return within {timeout_ms} ms; \
                             the action may have landed — observe the target before retrying. \
                             Raise CUA_MCP_TOOL_TIMEOUT_MS if this command is legitimately slow."
                        ),
                    });
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("wait cua: {e}"));
            }
        }
    };
    let stdout = out_thread
        .and_then(|t| t.join().ok())
        .unwrap_or_default();
    let stderr = err_thread
        .and_then(|t| t.join().ok())
        .unwrap_or_default();
    Ok(Run {
        code: status.code().unwrap_or(1),
        stdout: String::from_utf8_lossy(&stdout).to_string(),
        stderr: String::from_utf8_lossy(&stderr).to_string(),
    })
}

/// Per-tool hard deadline. Actions are capped tightly; observation and batch
/// commands get more room; an explicit wait/timeout argument extends it.
fn tool_timeout_ms(name: &str, args: &Value) -> u64 {
    let base = match name {
        "cua_python" | "cua_cli" => args
            .get("timeout_ms")
            .and_then(|v| v.as_u64())
            .map(|v| v.saturating_add(15_000))
            .unwrap_or(120_000),
        "cua_wait" | "cua_verify" | "cua_settle" => args
            .get("timeout_ms")
            .and_then(|v| v.as_u64())
            .map(|v| v.saturating_add(15_000))
            .unwrap_or(30_000),
        "cua_state" => 180_000,
        "cua_batch" => 180_000,
        "cua_doctor" => 30_000,
        "cua_launch" | "cua_rec" | "cua_shot" | "cua_ocr" => 60_000,
        "cua_ground" | "cua_window" | "cua_locator" => 30_000,
        _ => 20_000,
    };
    std::env::var("CUA_MCP_TOOL_TIMEOUT_MS")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(base)
        .clamp(500, 600_000)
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

fn build_cli_argv(a: &Value) -> Result<Vec<String>, String> {
    let arr = a
        .get("argv")
        .and_then(Value::as_array)
        .ok_or("cua_cli requires argv")?;
    let mut argv = Vec::with_capacity(arr.len());
    for v in arr {
        argv.push(
            v.as_str()
                .ok_or("cua_cli argv entries must be strings")?
                .to_string(),
        );
    }
    let first = argv.first().ok_or("cua_cli argv is empty")?;
    if crate::surface::command(first).is_none()
        && crate::surface::group(first).is_none()
        && first != "child"
    {
        return Err(format!(
            "unknown command '{first}'; run `cua help --json` for the command table"
        ));
    }
    Ok(argv)
}

fn build_argv(name: &str, a: &Value) -> Result<Vec<String>, String> {
    // cua_cli is a verbatim CLI invocation: no --brief injection, no rewrite.
    if name == "cua_cli" {
        return build_cli_argv(a);
    }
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
            let no_shot = match s(a, "view").as_deref() {
                Some("controls") => true,
                Some("image") | Some("both") => false,
                _ => a
                    .get("no_shot")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(true),
            };
            if no_shot {
                out.push("--no-shot".into());
            }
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
            if a.get("clipboard_restore").and_then(|v| v.as_bool()) == Some(false) {
                out.push("--no-clipboard-restore".into());
            }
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
        "cua_find" => {
            out.push("find".into());
            push_opt(&mut out, a, "window", "--window");
            push_opt(&mut out, a, "name", "--name");
            push_opt(&mut out, a, "role", "--role");
            push_opt(&mut out, a, "aid", "--aid");
            push_opt(&mut out, a, "class", "--class");
            push_opt(&mut out, a, "text", "--text");
            push_flag(&mut out, a, "interactive", "--interactive");
            push_flag(&mut out, a, "all", "--all");
            push_flag(&mut out, a, "offscreen", "--offscreen");
            push_num(&mut out, a, "limit", "--limit");
            push_num(&mut out, a, "depth", "--depth");
        }
        "cua_advise" => {
            out.push("advise".into());
            push_opt(&mut out, a, "window", "--window");
        }
        "cua_set_text" => {
            out.push("set-text".into());
            push_opt(&mut out, a, "window", "--window");
            push_num(&mut out, a, "index", "--index");
            if let Some(t) = s(a, "text") {
                out.push("--text".into());
                out.push(t);
            }
            push_flag(&mut out, a, "verify", "--verify");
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
            if a.get("preflight").and_then(|v| v.as_bool()) == Some(false) {
                out.push("--no-preflight".into());
            }
            if a.get("abort_on_mouse_move").and_then(|v| v.as_bool()) == Some(false) {
                out.push("--no-abort-on-mouse".into());
            }
        }
        "cua_text" => {
            out.push("text".into());
            push_opt(&mut out, a, "window", "--window");
            push_num(&mut out, a, "index", "--index");
            push_num(&mut out, a, "max_chars", "--max-chars");
            push_num(&mut out, a, "depth", "--depth");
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
        "cua_shot" => {
            out.push("shot".into());
            push_opt(&mut out, a, "window", "--window");
            push_flag(&mut out, a, "screen", "--screen");
            push_opt(&mut out, a, "region", "--region");
            push_num(&mut out, a, "max_size", "--max-size");
            push_num(&mut out, a, "max_pixels", "--max-pixels");
            push_flag(&mut out, a, "jpeg", "--jpeg");
            push_num(&mut out, a, "quality", "--quality");
            let path = s(a, "out").ok_or("cua_shot requires out")?;
            out.push("--out".into());
            out.push(path);
        }
        "cua_ocr" => {
            out.push("ocr".into());
            push_opt(&mut out, a, "window", "--window");
            push_flag(&mut out, a, "screen", "--screen");
            push_opt(&mut out, a, "file", "--file");
            push_num(&mut out, a, "max_lines", "--max-lines");
            push_opt(&mut out, a, "regex", "--regex");
            push_opt(&mut out, a, "backend", "--backend");
            if let Some(v) = a.get("min_confidence").and_then(Value::as_f64) {
                out.push("--min-confidence".into());
                out.push(v.to_string());
            }
        }
        "cua_ground" => {
            out.push("grounding".into());
            push_opt(&mut out, a, "window", "--window");
            let query = s(a, "query").ok_or("cua_ground requires query")?;
            out.push("--query".into());
            out.push(query);
        }
        "cua_window" => {
            let action = s(a, "action").ok_or("cua_window requires action")?;
            match action.as_str() {
                "close" => {
                    out.push("close".into());
                    push_opt(&mut out, a, "window", "--window");
                    push_flag(&mut out, a, "confirm", "--confirm");
                }
                "resize" => {
                    out.push("resize".into());
                    push_opt(&mut out, a, "window", "--window");
                    push_num(&mut out, a, "width", "--width");
                    push_num(&mut out, a, "height", "--height");
                    push_num(&mut out, a, "x", "--x");
                    push_num(&mut out, a, "y", "--y");
                }
                "minimize" | "maximize" | "restore" => {
                    out.push(action);
                    push_opt(&mut out, a, "window", "--window");
                }
                other => return Err(format!("unknown cua_window action \"{other}\"")),
            }
        }
        "cua_locator" => {
            out.push("locator".into());
            let action = s(a, "action").ok_or("cua_locator requires action")?;
            let cli = match action.as_str() {
                "set_value" => "set-value",
                "get_value" => "get-value",
                other => other,
            };
            out.push(cli.into());
            match cli {
                "list" => {}
                "save" => {
                    push_opt(&mut out, a, "window", "--window");
                    push_num(&mut out, a, "index", "--index");
                    push_opt(&mut out, a, "name", "--name");
                }
                "click" => {
                    let name = s(a, "name").ok_or("locator click requires name")?;
                    out.push(name);
                    push_flag(&mut out, a, "double", "--double");
                    push_flag(&mut out, a, "right", "--right");
                    push_flag(&mut out, a, "middle", "--middle");
                    push_flag(&mut out, a, "background", "--background");
                }
                "set-value" => {
                    let name = s(a, "name").ok_or("locator set_value requires name")?;
                    out.push(name);
                    push_opt(&mut out, a, "value", "--value");
                    push_flag(&mut out, a, "clear", "--clear");
                }
                "toggle" => {
                    let name = s(a, "name").ok_or("locator toggle requires name")?;
                    out.push(name);
                    push_flag(&mut out, a, "on", "--on");
                    push_flag(&mut out, a, "off", "--off");
                }
                "expand" => {
                    let name = s(a, "name").ok_or("locator expand requires name")?;
                    out.push(name);
                    push_flag(&mut out, a, "collapse", "--collapse");
                }
                "show" | "delete" | "select" | "get-value" => {
                    let name = s(a, "name").ok_or_else(|| format!("locator {cli} requires name"))?;
                    out.push(name);
                }
                other => return Err(format!("unknown cua_locator action \"{other}\"")),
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

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_file(tag: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!(
            "cua-mcp-test-{tag}-{}-{}.json",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ))
    }

    #[test]
    fn catalog_exposes_text_and_operation_ids_on_mutating_tools() {
        let cat = catalog();
        let names: Vec<&str> = cat.iter().filter_map(|t| t["name"].as_str()).collect();
        assert!(names.contains(&"cua_text"));
        assert!(names.contains(&"cua_find"));
        assert!(names.contains(&"cua_advise"));
        assert_eq!(names.len(), 27);
        let by_name = |n: &str| cat.iter().find(|t| t["name"] == n).unwrap();
        assert!(by_name("cua_type")["inputSchema"]["properties"]["operation_id"].is_object());
        assert!(by_name("cua_click")["inputSchema"]["properties"]["operation_id"].is_object());
        assert!(by_name("cua_state")["inputSchema"]["properties"]["operation_id"].is_null());
        assert!(by_name("cua_text")["inputSchema"]["properties"]["operation_id"].is_null());
        assert_eq!(by_name("cua_state")["annotations"]["readOnlyHint"], true);
        assert_eq!(by_name("cua_set_value")["annotations"]["destructiveHint"], true);
        assert_eq!(by_name("cua_cli")["annotations"]["openWorldHint"], true);
        assert!(by_name("cua_state")["title"].as_str().unwrap().len() > 3);
    }

    #[test]
    fn cli_tool_accepts_any_registered_command_and_rejects_unknown() {
        let ok = build_argv("cua_cli", &json!({"argv": ["ocr", "--window", "X"]})).unwrap();
        assert_eq!(ok, vec!["ocr", "--window", "X"]);
        let grouped = build_argv("cua_cli", &json!({"argv": ["see", "state"]})).unwrap();
        assert_eq!(grouped, vec!["see", "state"]);
        assert!(build_argv("cua_cli", &json!({"argv": ["nope"]})).is_err());
        assert!(build_argv("cua_cli", &json!({"argv": []})).is_err());
    }

    #[test]
    fn protocol_negotiation_never_echoes_an_unknown_version() {
        assert_eq!(negotiate_protocol(Some("2024-11-05")), "2024-11-05");
        assert_eq!(negotiate_protocol(Some("2025-06-18")), "2025-06-18");
        assert_eq!(negotiate_protocol(Some("1999-01-01")), PROTOCOL);
        assert_eq!(negotiate_protocol(None), PROTOCOL);
    }

    #[test]
    fn state_view_controls_is_the_default_and_image_opts_out() {
        let controls = build_argv("cua_state", &json!({"window": "X"})).unwrap();
        assert!(controls.iter().any(|a| a == "--no-shot"));
        let both = build_argv("cua_state", &json!({"window": "X", "view": "both"})).unwrap();
        assert!(!both.iter().any(|a| a == "--no-shot"));
        let legacy = build_argv("cua_state", &json!({"window": "X", "no_shot": false})).unwrap();
        assert!(!legacy.iter().any(|a| a == "--no-shot"));
    }

    #[test]
    fn window_tool_title_describes_its_mutating_actions() {
        let window = catalog().into_iter().find(|tool| tool["name"] == "cua_window").unwrap();
        assert_eq!(window["title"], window["description"]);
        assert_eq!(window["annotations"]["readOnlyHint"], false);
    }

    #[test]
    fn find_advise_and_set_text_reach_the_cli() {
        let f = build_argv(
            "cua_find",
            &json!({"window": "X", "name": "Save", "role": "button", "interactive": true, "limit": 5}),
        )
        .unwrap();
        assert_eq!(
            f,
            vec![
                "--brief", "find", "--window", "X", "--name", "Save", "--role", "button", "--interactive",
                "--limit", "5"
            ]
        );
        let a = build_argv("cua_advise", &json!({"window": "X"})).unwrap();
        assert!(a.iter().any(|x| x == "advise"));
        let s = build_argv("cua_set_text", &json!({"window": "X", "text": "hi", "verify": true})).unwrap();
        assert!(s.iter().any(|x| x == "set-text"));
        assert!(s.iter().any(|x| x == "--verify"));
    }

    #[test]
    fn screenshot_pixel_budget_maps_to_the_cli() {
        let a = build_argv(
            "cua_shot",
            &json!({"window": "X", "out": "C:/t.png", "max_size": 1568, "max_pixels": 1150000}),
        )
        .unwrap();
        assert!(a.windows(2).any(|w| w[0] == "--max-size" && w[1] == "1568"));
        assert!(a.windows(2).any(|w| w[0] == "--max-pixels" && w[1] == "1150000"));
    }

    #[test]
    fn clipboard_restore_and_batch_switches_reach_the_cli() {        let t = build_argv(
            "cua_type",
            &json!({"text": "hi", "paste": true, "clipboard_restore": false}),
        )
        .unwrap();
        assert!(t.iter().any(|a| a == "--no-clipboard-restore"));
        let b = build_argv(
            "cua_batch",
            &json!({"steps": [["state", "--window", "X"]], "preflight": false, "abort_on_mouse_move": false}),
        )
        .unwrap();
        assert!(b.iter().any(|a| a == "--no-preflight"));
        assert!(b.iter().any(|a| a == "--no-abort-on-mouse"));
    }

    #[test]
    fn cli_runner_accepts_every_registry_command() {
        for name in crate::surface::names() {
            let argv = json!({"argv": [name, "--help"]});
            assert!(
                build_argv("cua_cli", &argv).is_ok(),
                "cua_cli rejected registered command {name}"
            );
        }
    }

    #[test]
    fn diagnostic_errors_scrub_json_and_plain_text() {
        let text = scrub_failure(r#"{"error":"Bearer demo.token","password":"a b"}"#);
        let parsed: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(parsed["password"], "[redacted]");
        assert_eq!(parsed["error"], "Bearer [redacted]");
        assert_eq!(scrub_failure("403 ?token=demo&v=2"), "403 ?token=[redacted]&v=2");
    }

    #[test]
    fn tools_call_rejects_non_object_arguments() {
        let cancel = Arc::new(AtomicBool::new(false));
        // A wrong-typed `arguments` used to panic in the cua_shot default-`out`
        // path (IndexMut on a non-object), which lost the reply for that id.
        let err = tools_call(&json!({"name": "cua_shot", "arguments": 42}), &cancel).unwrap_err();
        assert_eq!(err.0, -32602);
    }

    #[test]
    fn image_paths_become_mcp_image_blocks() {
        let path = temp_file("pixel").with_extension("png");
        // 1x1 transparent PNG.
        let bytes = base64::engine::general_purpose::STANDARD
            .decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==")
            .unwrap();
        std::fs::write(&path, bytes).unwrap();
        let mut content = Vec::new();
        attach_images(&mut content, &json!({"path": path.to_string_lossy()}));
        assert_eq!(content.len(), 1);
        assert_eq!(content[0]["type"], "image");
        assert_eq!(content[0]["mimeType"], "image/png");
        assert!(content[0]["data"].as_str().unwrap().len() > 20);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn json_install_preserves_siblings_and_validates() {
        let path = temp_file("json-install");
        std::fs::write(&path, r#"{"mcpServers":{"other":{"command":"x"}}}"#).unwrap();
        let report = install_client("desktop", Some(path.to_string_lossy().as_ref())).unwrap();
        assert_eq!(report["validated"], true);
        let v: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(v["mcpServers"]["other"]["command"], "x");
        assert_eq!(v["mcpServers"]["cua"]["args"][0], "mcp");
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(format!("{}.cua-bak", path.display()));
    }

    #[test]
    fn claude_profile_marks_stdio_and_toml_appends_once() {
        let json = temp_file("claude-install");
        let report = install_client("claude", Some(json.to_string_lossy().as_ref())).unwrap();
        assert_eq!(report["entry"]["type"], "stdio");
        let _ = std::fs::remove_file(&json);

        let toml = temp_file("codex-install").with_extension("toml");
        std::fs::write(&toml, "model = \"x\"\n").unwrap();
        let r1 = install_client("codex", Some(toml.to_string_lossy().as_ref())).unwrap();
        assert_eq!(r1["installed"], true);
        let r2 = install_client("codex", Some(toml.to_string_lossy().as_ref())).unwrap();
        assert_eq!(r2["installed"], false);
        let text = std::fs::read_to_string(&toml).unwrap();
        assert!(text.contains("[mcp_servers.cua]"));
        assert_eq!(text.matches("[mcp_servers.cua]").count(), 1);
        assert_eq!(
            toml_cua_entry(&text).map(|(c, a)| (c, a)),
            Some((
                std::env::current_exe().unwrap().to_string_lossy().to_string(),
                vec!["mcp".to_string()]
            ))
        );
        let _ = std::fs::remove_file(&toml);
        let _ = std::fs::remove_file(format!("{}.cua-bak", toml.display()));
    }

    #[test]
    fn explicit_wait_timeouts_extend_the_tool_deadline() {
        let wait = tool_timeout_ms("cua_wait", &json!({"timeout_ms": 60_000}));
        assert!(wait >= 75_000);
        assert!(tool_timeout_ms("cua_click", &json!({})) >= 500);
        assert!(tool_timeout_ms("cua_state", &json!({})) > tool_timeout_ms("cua_click", &json!({})));
    }

    #[test]
    fn verify_reports_a_missing_config_without_spawning() {
        let missing = temp_file("missing").with_extension("json");
        let report = verify_client("desktop", Some(missing.to_string_lossy().as_ref())).unwrap();
        assert_eq!(report["ok"], false);
        assert_eq!(report["side_effects"], "none (initialize + tools/list only; no tools/call)");
        assert_eq!(report["checks"][0]["id"], "config");
    }

    #[test]
    fn verify_rejects_a_config_whose_command_does_not_exist() {
        let path = temp_file("bad-command");
        std::fs::write(
            &path,
            r#"{"mcpServers":{"cua":{"command":"Z:\\does\\not\\exist\\cua.exe","args":["mcp"]}}}"#,
        )
        .unwrap();
        let report = verify_client("desktop", Some(path.to_string_lossy().as_ref())).unwrap();
        assert_eq!(report["ok"], false);
        let checks = report["checks"].as_array().unwrap();
        assert!(checks.iter().any(|c| c["id"] == "command" && c["ok"] == false));
        let _ = std::fs::remove_file(&path);
    }
}
