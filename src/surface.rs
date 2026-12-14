//! Agent-facing CLI surface: one command registry, grouped help, and argv rewrite.
//!
//! The parser stays flat (`cua state ...` keeps working), but agents see nine
//! groups and a compact JSON table instead of 84 top-level commands. `intercept`
//! runs before clap, so it can answer `--help`, `help --json` and group spellings
//! without touching the dispatch enum.

use serde_json::{json, Value};
use std::io::Read;

pub struct Group {
    pub name: &'static str,
    pub about: &'static str,
}

pub struct Cmd {
    pub name: &'static str,
    pub group: &'static str,
    pub about: &'static str,
}

pub const GROUPS: &[Group] = &[
    Group { name: "see", about: "Observe: state, screenshots, OCR, grounding, cursor" },
    Group { name: "do", about: "Act: click, type, key, value/pattern ops, drag, clipboard" },
    Group { name: "win", about: "Window-scoped: wait, verify, settle, locator" },
    Group { name: "app", about: "Apps: list, launch, open, process, activate, close, resize" },
    Group { name: "run", about: "Multi-step: batch, plan, replay, python, traj, bench" },
    Group { name: "env", about: "Environments: session, sandbox, edge, browser, stream" },
    Group { name: "rec", about: "Screen recording" },
    Group { name: "sys", about: "Health, policy, settings, skill/MCP, schema" },
    Group { name: "help", about: "Grouped help, one command, or the JSON table" },
];

pub const COMMANDS: &[Cmd] = &[
    // see
    Cmd { name: "state", group: "see", about: "UIA tree + screenshot + state_id for one window" },
    Cmd { name: "shot", group: "see", about: "Screenshot a window, the screen, or a region" },
    Cmd { name: "app-view", group: "see", about: "Composite PNG of every visible window for one app" },
    Cmd { name: "ocr", group: "see", about: "Local OCR over a window, the screen, or an image" },
    Cmd { name: "perception", group: "see", about: "PaddleOCR, icon detection, captions, lookup" },
    Cmd { name: "grounding", group: "see", about: "Resolve a text query to element indices and points" },
    Cmd { name: "find", group: "see", about: "Filtered elements, one compact line each" },
    Cmd { name: "find-text", group: "see", about: "OCR text search on screen, optionally clicking it" },
    Cmd { name: "advise", group: "see", about: "Classify a window and print how to drive it" },
    Cmd { name: "element-at", group: "see", about: "UIA element at a screen coordinate (passive)" },
    Cmd { name: "cursor", group: "see", about: "Pointer position and the window under it" },
    Cmd { name: "msaa", group: "see", about: "Native MSAA/oleacc tree for legacy controls" },
    // do
    Cmd { name: "click", group: "do", about: "Click a UIA element by index or screen coordinates" },
    Cmd { name: "type", group: "do", about: "Type Unicode text into the focused or target window" },
    Cmd { name: "key", group: "do", about: "Press a key combo such as ctrl+s (Win key refused)" },
    Cmd { name: "hover", group: "do", about: "Move the pointer to an element or coordinate" },
    Cmd { name: "scroll", group: "do", about: "Scroll by wheel notches" },
    Cmd { name: "drag", group: "do", about: "Drag from (x1,y1) to (x2,y2)" },
    Cmd { name: "drag-path", group: "do", about: "Drag along an explicit multi-point path" },
    Cmd { name: "set-value", group: "do", about: "Set an element value via ValuePattern" },
    Cmd { name: "set-text", group: "do", about: "Replace a control's text via WM_SETTEXT (no focus)" },
    Cmd { name: "get-value", group: "do", about: "Read an element value via ValuePattern" },
    Cmd { name: "toggle", group: "do", about: "Toggle a checkbox or radio via TogglePattern" },
    Cmd { name: "select", group: "do", about: "Select a list/tab/tree item" },
    Cmd { name: "select-add", group: "do", about: "Add an item to a multi-select container" },
    Cmd { name: "select-remove", group: "do", about: "Remove an item from a multi-select container" },
    Cmd { name: "expand", group: "do", about: "Expand a combo box, menu or tree item" },
    Cmd { name: "collapse", group: "do", about: "Collapse a combo box, menu or tree item" },
    Cmd { name: "actions", group: "do", about: "List exact UIA pattern actions for one element" },
    Cmd { name: "action-schema", group: "do", about: "Print the JSON Schema for one UIA action" },
    Cmd { name: "action", group: "do", about: "Perform one generic UIA pattern action with JSON argument" },
    Cmd { name: "select-text", group: "do", about: "Select one literal text occurrence through TextPattern" },
    Cmd { name: "set-range", group: "do", about: "Set a slider or spinner value" },
    Cmd { name: "get-range", group: "do", about: "Read a slider or spinner value" },
    Cmd { name: "grid", group: "do", about: "Read a UIA Grid/Table as a matrix, or act on a cell" },
    Cmd { name: "table", group: "do", about: "Read UIA Table headers and major order" },
    Cmd { name: "find-item", group: "do", about: "Find an item through an ItemContainer provider" },
    Cmd { name: "text", group: "do", about: "Read an element's TextPattern document range" },
    Cmd { name: "scroll-item", group: "do", about: "Scroll an item into view" },
    Cmd { name: "transform", group: "do", about: "Report or apply UIA TransformPattern move/resize" },
    Cmd { name: "realize", group: "do", about: "Materialize a virtualized UIA item" },
    Cmd { name: "clipboard", group: "do", about: "Clipboard read and write" },
    // win
    Cmd { name: "wait", group: "win", about: "Wait for a window or element condition" },
    Cmd { name: "verify", group: "win", about: "Poll typed predicates until true or timeout" },
    Cmd { name: "settle", group: "win", about: "Wait until the UIA tree stops changing" },
    Cmd { name: "locator", group: "win", about: "Save and resolve stable element locators" },
    // app
    Cmd { name: "apps", group: "app", about: "List top-level windows or launchable apps" },
    Cmd { name: "get", group: "app", about: "Mint or reuse a persistent app handle" },
    Cmd { name: "window", group: "app", about: "Mint or reuse a persistent window handle" },
    Cmd { name: "windows", group: "app", about: "List windows for an app handle" },
    Cmd { name: "handles", group: "app", about: "List, release or clear persistent handles" },
    Cmd { name: "launch", group: "app", about: "Launch an executable or a Start-menu app" },
    Cmd { name: "open", group: "app", about: "Open a registered app or URL by name" },
    Cmd { name: "process", group: "app", about: "Process inventory and confirmed kill" },
    Cmd { name: "activate", group: "app", about: "Bring a window to the foreground" },
    Cmd { name: "close", group: "app", about: "Close a window (requires --confirm)" },
    Cmd { name: "minimize", group: "app", about: "Minimize a window" },
    Cmd { name: "maximize", group: "app", about: "Maximize a window" },
    Cmd { name: "restore", group: "app", about: "Restore a minimized or maximized window" },
    Cmd { name: "resize", group: "app", about: "Move/resize a window without changing focus" },
    // run
    Cmd { name: "batch", group: "run", about: "Run a sequence of CLI steps from a JSON file" },
    Cmd { name: "plan", group: "run", about: "Run a declarative plan with assertions and retries" },
    Cmd { name: "replay", group: "run", about: "Replay a recording; --verify checks fingerprints" },
    Cmd { name: "python", group: "run", about: "Run Python cells against a persistent interpreter" },
    Cmd { name: "traj", group: "run", about: "Record each step's JSON output and screenshot" },
    Cmd { name: "bench", group: "run", about: "Task-level benchmark harness" },
    Cmd { name: "form-plan", group: "run", about: "Plan which form field each value belongs to" },
    // env
    Cmd { name: "session", group: "env", about: "Windows child session: a second real session" },
    Cmd { name: "viewer", group: "env", about: "Native child-session viewer" },
    Cmd { name: "sandbox", group: "env", about: "Hidden-desktop executor with real input" },
    Cmd { name: "edge", group: "env", about: "Independent Edge profile for this session" },
    Cmd { name: "browser", group: "env", about: "Control the user's logged-in Edge/Chrome" },
    Cmd { name: "stream", group: "env", about: "Watch-only MJPEG stream of one window" },
    Cmd { name: "preview", group: "env", about: "Pointer preview overlay host" },
    Cmd { name: "host", group: "env", about: "Persistent control host for the Python runtime" },
    Cmd { name: "daemon", group: "env", about: "Resident executor for ordinary CLI commands" },
    // rec
    Cmd { name: "rec", group: "rec", about: "Screen recording to mp4 or an HTML player" },
    // sys
    Cmd { name: "check", group: "sys", about: "Health and permission probe" },
    Cmd { name: "doctor", group: "sys", about: "One-shot health report across every subsystem" },
    Cmd { name: "capabilities", group: "sys", about: "What this build can do now, with remedies" },
    Cmd { name: "perm", group: "sys", about: "Explain automation permissions and elevation" },
    Cmd { name: "mode", group: "sys", about: "Show or switch the automation policy mode" },
    Cmd { name: "policy", group: "sys", about: "Persistent input delivery default" },
    Cmd { name: "aliases", group: "sys", about: "App alias registry and Start-menu names" },
    Cmd { name: "volume", group: "sys", about: "Default playback volume: status, set, mute" },
    Cmd { name: "settings", group: "sys", about: "Open the settings window" },
    Cmd { name: "skill", group: "sys", about: "Install/sync the bundled SKILL.md" },
    Cmd { name: "mcp", group: "sys", about: "MCP stdio server; --config, --install, --verify" },
    Cmd { name: "schema", group: "sys", about: "Emit JSON Schemas for receipts and observations" },
    Cmd { name: "self-update", group: "sys", about: "Verify a release archive and replace binaries" },
    Cmd { name: "consent", group: "sys", about: "Per-app automation consent: status, allow, deny, mode" },
    Cmd { name: "held", group: "sys", about: "Inputs a crashed process left pressed: status, release" },
    Cmd { name: "help", group: "help", about: "Grouped help, one command, or the JSON table" },
];

pub fn group(name: &str) -> Option<&'static Group> {
    GROUPS.iter().find(|g| g.name == name)
}

pub fn command(name: &str) -> Option<&'static Cmd> {
    COMMANDS.iter().find(|c| c.name == name)
}

pub fn about(name: &str) -> Option<&'static str> {
    command(name).map(|c| c.about)
}

/// Commands in registry order, used by tests and by the MCP reachability gate.
#[allow(dead_code)]
pub fn names() -> impl Iterator<Item = &'static str> {
    COMMANDS.iter().map(|c| c.name)
}

pub fn root_help() -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "cua {} — Windows computer-use CLI\n\n",
        env!("CARGO_PKG_VERSION")
    ));
    out.push_str("Usage:\n");
    out.push_str("  cua <group> <command> [options]   grouped form (documented)\n");
    out.push_str("  cua <command> [options]           legacy flat form (still works)\n");
    out.push_str("  cua help <command> | --json | --all\n\n");
    out.push_str("Groups:\n");
    for g in GROUPS {
        out.push_str(&format!("  {:<5} {}\n", g.name, g.about));
    }
    out.push_str(
        "\nStart:\n\
         \x20 cua see state --window Notepad\n\
         \x20 cua do click --window Notepad --index 4\n\
         \x20 cua help --json                     machine-readable command index\n\
         \nGlobal flags: --brief  --revision <REV>  --observation-id <ID>  --guard <MODE>\n\
         \x20             --rid <42/267024/4/9> (resolve a UIA runtime id; indexed actions)\n\
         \x20             --args-json '<object>' | -  (expand scalar keys into flags)\n",
    );
    out
}

pub fn group_help(name: &str) -> Option<String> {
    let g = group(name)?;
    if name == "help" {
        return Some(
            "cua help — grouped help, one command, or the JSON table\n\n\
             Usage:\n\
             \x20 cua help                 this overview\n\
             \x20 cua help <group>         commands in a group\n\
             \x20 cua help <command>       flags for one command\n\
             \x20 cua help --json         machine-readable command index\n\
             \x20 cua help --all          every command with descriptions\n"
                .to_string(),
        );
    }
    let mut out = format!("cua {name} — {}\n\n", g.about);
    for c in COMMANDS.iter().filter(|c| c.group == name) {
        out.push_str(&format!("  {:<14} {}\n", c.name, c.about));
    }
    out.push_str("\n  cua help <command>   flags for one command\n");
    out.push_str("  cua help --json      command index\n");
    Some(out)
}

pub fn all_help() -> String {
    let mut out = String::new();
    for g in GROUPS {
        out.push_str(&format!("{} — {}\n", g.name, g.about));
        for c in COMMANDS.iter().filter(|c| c.group == g.name) {
            out.push_str(&format!("  {:<14} {}\n", c.name, c.about));
        }
        out.push('\n');
    }
    out
}

pub fn help_json() -> Value {
    // An index, not a manual: group -> command names. Flags for one command come
    // from `cua help <command>`, which keeps this table small enough to read on
    // every session.
    let groups: Vec<Value> = GROUPS
        .iter()
        .map(|g| {
            let commands: Vec<&str> = COMMANDS
                .iter()
                .filter(|c| c.group == g.name)
                .map(|c| c.name)
                .collect();
            json!({"name": g.name, "about": g.about, "commands": commands})
        })
        .collect();
    json!({"schema": "cua-help-v1", "version": env!("CARGO_PKG_VERSION"), "groups": groups})
}

fn edit_distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut cur = vec![0usize; b.len() + 1];
    for i in 1..=a.len() {
        cur[0] = i;
        for j in 1..=b.len() {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            cur[j] = (prev[j] + 1).min(cur[j - 1] + 1).min(prev[j - 1] + cost);
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    prev[b.len()]
}

fn suggest(input: &str) -> Option<&'static str> {
    COMMANDS
        .iter()
        .map(|c| (edit_distance(input, c.name), c.name))
        .filter(|(d, _)| *d <= 3)
        .min_by_key(|(d, _)| *d)
        .map(|(_, n)| n)
}

/// Rewrite `cua <group> <command> ...` into the flat legacy spelling.
/// Returns true when argv changed.
pub fn rewrite_group(raw: &mut Vec<String>) -> bool {
    if raw.len() < 3 {
        return false;
    }
    let Some(g) = group(&raw[1]) else { return false };
    if g.name == "help" || g.name == "rec" {
        return false;
    }
    let Some(c) = command(&raw[2]) else { return false };
    if c.group != g.name {
        return false;
    }
    let cmd = raw[2].clone();
    let tail: Vec<String> = raw.drain(3..).collect();
    raw.truncate(1);
    raw.push(cmd);
    raw.extend(tail);
    true
}

/// Read `--name value` or `--name=value` without removing it.
fn flag_value(args: &[String], name: &str) -> Option<String> {
    for (i, a) in args.iter().enumerate() {
        if a == name {
            return args.get(i + 1).cloned();
        }
        if let Some(v) = a.strip_prefix(&format!("{name}=")) {
            return Some(v.to_string());
        }
    }
    None
}

/// Remove `--name value` or `--name=value`; error on a missing value or a repeat.
fn take_flag(raw: &mut Vec<String>, name: &str) -> Result<Option<String>, String> {
    let mut found: Option<String> = None;
    let mut i = 0;
    while i < raw.len() {
        if raw[i] == name {
            if i + 1 >= raw.len() {
                return Err(format!("{name} requires a value"));
            }
            if found.is_some() {
                return Err(format!("{name} given more than once"));
            }
            found = Some(raw[i + 1].clone());
            raw.drain(i..i + 2);
            continue;
        }
        if let Some(v) = raw[i].strip_prefix(&format!("{name}=")) {
            if found.is_some() {
                return Err(format!("{name} given more than once"));
            }
            found = Some(v.to_string());
            raw.remove(i);
            continue;
        }
        i += 1;
    }
    Ok(found)
}

fn parse_rid(s: &str) -> Option<Vec<i32>> {
    let mut t = s.trim().trim_matches('"');
    if t.starts_with('[') && t.ends_with(']') {
        t = &t[1..t.len() - 1];
    }
    let parts: Vec<i32> = t
        .split(|c| c == '/' || c == ',' || c == '.' || c == '\\')
        .filter(|p| !p.trim().is_empty())
        .filter_map(|p| p.trim().parse::<i32>().ok())
        .collect();
    if parts.is_empty() {
        None
    } else {
        Some(parts)
    }
}

fn node_index_for_rid(nodes: &Value, want: &[i32]) -> Option<usize> {
    nodes.as_array()?.iter().find_map(|n| {
        let rid = n.get("rid")?.as_array()?;
        let got: Vec<i32> = rid.iter().filter_map(|v| v.as_i64()).map(|v| v as i32).collect();
        if got == want {
            n.get("i").and_then(Value::as_u64).map(|i| i as usize)
        } else {
            None
        }
    })
}

/// `--args-json '<object>'` (or `-` for stdin) expands scalar keys into flags.
/// This keeps Chinese text, brackets and ellipses out of PowerShell quoting.
fn expand_args_json(raw: &mut Vec<String>) -> Result<(), String> {
    let Some(text) = take_flag(raw, "--args-json")? else {
        return Ok(());
    };
    let text = if text == "-" {
        let mut s = String::new();
        std::io::stdin()
            .read_to_string(&mut s)
            .map_err(|e| format!("read --args-json from stdin: {e}"))?;
        s
    } else {
        text
    };
    let value: Value =
        serde_json::from_str(&text).map_err(|e| format!("--args-json is not valid JSON: {e}"))?;
    let Value::Object(map) = value else {
        return Err("--args-json must be a JSON object, e.g. {\"window\":\"Notepad\",\"index\":3}".into());
    };
    let mut expanded = Vec::new();
    for (k, v) in map {
        if k.is_empty() || k.starts_with('_') || k.starts_with('-') {
            return Err(format!("--args-json key '{k}' is not a CLI flag"));
        }
        match v {
            Value::Null | Value::Bool(false) => {}
            Value::Bool(true) => expanded.push(format!("--{k}")),
            Value::String(s) => expanded.push(format!("--{k}={s}")),
            Value::Number(n) => expanded.push(format!("--{k}={n}")),
            Value::Array(_) | Value::Object(_) => {
                return Err(format!("--args-json key '{k}' must be a scalar (string/number/bool)"))
            }
        }
    }
    raw.extend(expanded);
    Ok(())
}

/// Resolve a UIA runtime id from the latest (or pinned) observation into the
/// snapshot index that every indexed action already understands.
fn rewrite_rid(raw: &mut Vec<String>) -> Result<(), String> {
    let Some(v) = take_flag(raw, "--rid")? else {
        return Ok(());
    };
    let want = parse_rid(&v).ok_or_else(|| format!("invalid --rid '{v}' (use 42/267024/4/9)"))?;
    if flag_value(raw, "--index").is_some() {
        return Err("use --rid or --index, not both".into());
    }
    for flag in ["--x", "--y", "--x-pct", "--y-pct"] {
        if flag_value(raw, flag).is_some() {
            return Err(format!("--rid targets an element; do not combine it with {flag}"));
        }
    }
    let args: Vec<String> = raw.iter().skip(1).cloned().collect();
    let hwnd = if let Some(sel) = flag_value(&args, "--window") {
        crate::resolve_target(&sel)
            .map_err(|e| format!("--rid cannot resolve --window '{sel}': {e:#}"))?
            .info
            .hwnd
    } else {
        let h = crate::win::foreground_hwnd();
        if h.0.is_null() {
            return Err("--rid needs --window or a foreground window".into());
        }
        h.0 as isize
    };
    let nodes = if let Some(id) = flag_value(&args, "--observation-id") {
        crate::util::load_observation_any_nodes_by_id(&id, hwnd)
    } else {
        crate::util::load_observation_any_nodes(hwnd)
    }
    .ok_or_else(|| {
        format!(
            "no observation for hwnd {hwnd}: run `cua see state --window {}` first",
            flag_value(&args, "--window").unwrap_or_else(|| format!("hwnd:{hwnd}"))
        )
    })?;
    let index = node_index_for_rid(&nodes, &want).ok_or_else(|| {
        format!(
            "--rid {v} is not in the current observation; re-observe and use a fresh rid"
        )
    })?;
    raw.push(format!("--index={index}"));
    Ok(())
}

/// Handle the agent-facing entry points before clap. `Some(code)` means argv was
/// fully answered (help or error); `None` means parse and dispatch as usual,
/// possibly after a group rewrite.
pub fn intercept(raw: &mut Vec<String>) -> Option<i32> {
    if raw.get(1).map(String::as_str) == Some("__agent") {
        return None;
    }
    if raw.get(1).map(String::as_str) != Some("help") {
        if let Err(e) = expand_args_json(raw) {
            eprintln!("cua: {e}");
            return Some(2);
        }
        if let Err(e) = rewrite_rid(raw) {
            eprintln!("cua: {e}");
            return Some(2);
        }
    }
    let args: Vec<String> = raw.iter().skip(1).cloned().collect();
    let Some(first) = args.first().map(String::as_str) else {
        return None;
    };
    match first {
        // Hidden child-session transport: must reach clap untouched, or the
        // child agent can never start (`cua-agent.exe __agent` died here).
        "__agent" => None,
        "-h" | "--help" if args.len() == 1 => {
            print!("{}", root_help());
            Some(0)
        }
        "help" => match args.get(1).map(String::as_str) {
            None => {
                print!("{}", root_help());
                Some(0)
            }
            Some("-h") | Some("--help") => {
                print!("{}", group_help("help").unwrap_or_default());
                Some(0)
            }
            Some("--json") => {
                match serde_json::to_string(&help_json()) {
                    Ok(s) => println!("{s}"),
                    Err(e) => {
                        eprintln!("cua: {e}");
                        return Some(1);
                    }
                }
                Some(0)
            }
            Some("--all") => {
                print!("{}", all_help());
                Some(0)
            }
            Some("help") => {
                print!("{}", group_help("help").unwrap_or_default());
                Some(0)
            }
            Some(name) if command(name).is_some() => {
                let tail: Vec<String> = raw.drain(2..).collect();
                raw.truncate(1);
                raw.push(name.to_string());
                raw.push("--help".into());
                raw.extend(tail);
                None
            }
            Some(name) if group(name).is_some() => {
                print!("{}", group_help(name).unwrap_or_default());
                Some(0)
            }
            Some(name) => {
                eprintln!("cua: unknown command or group '{name}'");
                if let Some(s) = suggest(name) {
                    eprintln!("did you mean: cua {s} --help");
                }
                eprintln!("run `cua help --json` for the full table");
                Some(2)
            }
        },
        g if group(g).is_some() && g != "rec" && g != "help" => {
            match args.get(1).map(String::as_str) {
                None => {
                    print!("{}", group_help(g).unwrap_or_default());
                    Some(0)
                }
                Some("-h") | Some("--help") => {
                    print!("{}", group_help(g).unwrap_or_default());
                    Some(0)
                }
                // Historical docs spelled this `see apps`; accept it and
                // rewrite to the real `app apps` command.
                Some("apps") if g == "see" => {
                    raw[1] = "app".into();
                    if !rewrite_group(raw) {
                        eprintln!("cua: could not rewrite `see apps` to `app apps`");
                        return Some(2);
                    }
                    None
                }
                Some(name) if command(name).is_some() => {
                    if !rewrite_group(raw) {
                        let actual = command(name).map(|c| c.group).unwrap_or("");
                        eprintln!(
                            "cua: '{name}' belongs to group '{actual}', not '{g}' — use `cua {actual} {name} ...`"
                        );
                        return Some(2);
                    }
                    None
                }
                Some(name) => {
                    eprintln!("cua: unknown command '{name}' in group '{g}'");
                    if let Some(s) = suggest(name) {
                        eprintln!("did you mean: cua {g} {s} ...");
                    }
                    eprintln!("run `cua {g}` to list the group");
                    Some(2)
                }
            }
        }
        _ => {
            if command(first).is_some() {
                return None; // legacy flat spelling: let clap parse and run it
            }
            if !first.starts_with('-') {
                eprintln!("cua: unknown command '{first}'");
                if let Some(s) = suggest(first) {
                    eprintln!("did you mean: cua {s} --help");
                }
                eprintln!("run `cua help --json` for the full table");
                return Some(2);
            }
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_is_complete_and_grouped() {
        assert_eq!(COMMANDS.len(), 93);
        let mut seen = std::collections::HashSet::new();
        for c in COMMANDS {
            assert!(seen.insert(c.name), "duplicate command {}", c.name);
            assert!(group(c.group).is_some(), "unknown group {} for {}", c.group, c.name);
        }
        for g in GROUPS {
            if g.name == "help" {
                continue;
            }
            assert!(
                COMMANDS.iter().any(|c| c.group == g.name),
                "empty group {}",
                g.name
            );
        }
    }

    #[test]
    fn help_json_is_compact() {
        let s = serde_json::to_string(&help_json()).unwrap();
        assert!(s.len() < 8192, "help --json is {} bytes", s.len());
    }

    #[test]
    fn every_command_has_an_about_line() {
        for c in COMMANDS {
            assert!(!c.about.is_empty(), "{} has no about", c.name);
            assert!(c.about.len() <= 72, "{} about is too long", c.name);
        }
    }

    #[test]
    fn every_group_rewrites_to_its_flat_command() {
        for c in COMMANDS {
            if c.group == "help" || c.name == c.group {
                continue;
            }
            let mut raw = vec![
                "cua".to_string(),
                c.group.to_string(),
                c.name.to_string(),
                "--window".to_string(),
                "W".to_string(),
                "--index".to_string(),
                "3".to_string(),
            ];
            assert!(rewrite_group(&mut raw), "{} did not rewrite", c.name);
            assert_eq!(
                raw,
                vec![
                    "cua".to_string(),
                    c.name.to_string(),
                    "--window".to_string(),
                    "W".to_string(),
                    "--index".to_string(),
                    "3".to_string()
                ],
                "{} lost or reordered its tail",
                c.name
            );
        }
    }

    #[test]
    fn registry_matches_every_clap_subcommand() {
        // `Cli::command()` builds the whole 93-command clap tree and needs more
        // than the default test-thread stack. Keep the check in a dedicated
        // thread instead of requiring RUST_MIN_STACK for the suite.
        std::thread::Builder::new()
            .stack_size(32 * 1024 * 1024)
            .spawn(|| {
                use clap::CommandFactory;
                let clap: std::collections::BTreeSet<String> = crate::Cli::command()
                    .get_subcommands()
                    .map(|c| c.get_name().to_string())
                    .collect();
                let reg: std::collections::BTreeSet<String> =
                    COMMANDS.iter().map(|c| c.name.to_string()).collect();
                // `help` is answered by surface::intercept, not clap; `__agent`
                // is the hidden child-session transport and is deliberately not
                // an agent-facing command. Everything else must be registered.
                let mut expected = reg.clone();
                expected.remove("help");
                expected.insert("__agent".to_string());
                assert_eq!(clap, expected, "registry and clap tree drifted apart");
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn rid_parts_resolve_from_observation_nodes() {
        let nodes = serde_json::json!([
            {"i": 4, "rid": [42, 267024, 4, 9]},
            {"i": 7, "rid": [42, 267024, 11, 2]}
        ]);
        assert_eq!(
            node_index_for_rid(&nodes, &parse_rid("42/267024/4/9").unwrap()),
            Some(4)
        );
        assert_eq!(
            node_index_for_rid(&nodes, &parse_rid("[42,267024,11,2]").unwrap()),
            Some(7)
        );
        assert_eq!(node_index_for_rid(&nodes, &parse_rid("42/0/0/0").unwrap()), None);
    }

    #[test]
    fn args_json_expands_scalars_into_flags() {
        let mut raw = vec![
            "cua".to_string(),
            "click".to_string(),
            "--args-json".to_string(),
            r#"{"window":"Notepad","index":3,"background":true,"screen":false}"#.to_string(),
        ];
        expand_args_json(&mut raw).unwrap();
        assert_eq!(
            raw,
            vec![
                "cua".to_string(),
                "click".to_string(),
                "--window=Notepad".to_string(),
                "--index=3".to_string(),
                "--background".to_string(),
            ]
        );
    }

    #[test]
    fn see_apps_alias_rewrites_to_app_apps() {
        let mut raw = vec![
            "cua".to_string(),
            "see".to_string(),
            "apps".to_string(),
            "--all".to_string(),
        ];
        assert_eq!(intercept(&mut raw), None);
        assert_eq!(
            raw,
            vec![
                "cua".to_string(),
                "apps".to_string(),
                "--all".to_string()
            ]
        );
    }
}
