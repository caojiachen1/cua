//! Agent-facing CLI surface: one command registry, grouped help, and argv rewrite.
//!
//! The parser stays flat (`cua state ...` keeps working), but agents see nine
//! groups and a compact JSON table instead of 84 top-level commands. `intercept`
//! runs before clap, so it can answer `--help`, `help --json` and group spellings
//! without touching the dispatch enum.

use serde_json::{json, Value};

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
    // meta    Cmd { name: "help", group: "help", about: "Grouped help, one command, or the JSON table" },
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
         \nGlobal flags: --brief  --revision <REV>  --observation-id <ID>  --guard <MODE>\n",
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

/// Handle the agent-facing entry points before clap. `Some(code)` means argv was
/// fully answered (help or error); `None` means parse and dispatch as usual,
/// possibly after a group rewrite.
pub fn intercept(raw: &mut Vec<String>) -> Option<i32> {
    let args: Vec<String> = raw.iter().skip(1).cloned().collect();
    let Some(first) = args.first().map(String::as_str) else {
        return None;
    };
    match first {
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
        assert_eq!(COMMANDS.len(), 84);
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
        // `Cli::command()` builds the whole 84-command clap tree and needs more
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
}
