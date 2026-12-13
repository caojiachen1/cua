// advise.rs — classify one window and hand back a plan for driving it.
//
// Agents otherwise discover a window's nature by trying tools: a screenshot
// here, a background click there, a failed Invoke, then a coordinate click.
// Each attempt is a model round trip. The classification is cheap (one tree
// walk plus the window facts the caller already resolved) and turns that
// trial-and-error into a plan the first time.
use serde_json::{json, Value};

use crate::win::WinInfo;

/// Window classes that own their pixels: no UIA subtree, no message click.
const GAME_CLASSES: &[&str] = &[
    "UnityWndClass",
    "UnrealWindow",
    "SDL_app",
    "GLFW30",
    "Valve001",
    "Godot",
    "GameWindow",
    "CryENGINE",
    "RiotWindowClass",
    "LWJGL",
];

const BROWSERS: &[&str] = &["chrome.exe", "msedge.exe", "firefox.exe", "brave.exe", "opera.exe", "vivaldi.exe"];

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Kind {
    Accessible,
    SparseTree,
    NoTree,
    Tk,
    Game,
    Browser,
    Chromium,
    Elevated,
}

impl Kind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Kind::Accessible => "accessible_app",
            Kind::SparseTree => "sparse_tree",
            Kind::NoTree => "no_tree",
            Kind::Tk => "tk_app",
            Kind::Game => "game",
            Kind::Browser => "browser",
            Kind::Chromium => "chromium_app",
            Kind::Elevated => "elevated",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Advice {
    pub kind: Kind,
    pub plan: Vec<String>,
    pub signals: Value,
}

fn is_game_class(class: &str) -> bool {
    let c = class.to_ascii_lowercase();
    GAME_CLASSES.iter().any(|g| g.to_ascii_lowercase() == c)
        || c.contains("unity") && c.contains("wnd")
        || c.contains("unreal")
}

fn is_browser(process: &str) -> bool {
    BROWSERS.iter().any(|b| b.eq_ignore_ascii_case(process))
}

/// Chromium/Electron shells (ChatGPT, Slack, VS Code, ...): class-based because
/// the process name is the app, not the engine.
fn is_chromium(class: &str, framework: &str) -> bool {
    class.to_ascii_lowercase().contains("chrome_widgetwin")
        || framework.eq_ignore_ascii_case("chrome")
        || framework.eq_ignore_ascii_case("chromium")
}

fn is_tk(class: &str, framework: &str) -> bool {
    class.to_ascii_lowercase().starts_with("tk")
        || framework.eq_ignore_ascii_case("tk")
}

/// `blocked` is `perm::blocked_reason` when the caller could compute it.
pub fn classify(
    info: &WinInfo,
    framework: &str,
    elements: usize,
    named: usize,
    interactive: usize,
    blocked: Option<&str>,
    popups: usize,
) -> Advice {
    let (kind, mut plan) = if blocked == Some("target_elevated_cua_not")
        || blocked == Some("target_integrity_higher")
    {
        (
            Kind::Elevated,
            vec![
                "The target runs at a higher integrity level than this cua process: UIA and window messages will be blocked (UIPI).".to_string(),
                "Restart the executor elevated (`cua daemon elevate`, confirming the UAC prompt) or operate a non-elevated window.".to_string(),
                "Do not retry background clicks: they fail silently and look like a missing pattern.".to_string(),
            ],
        )
    } else if is_game_class(&info.class) {
        (
            Kind::Game,
            vec![
                "This window owns its pixels: the UIA tree is empty or decorative.".to_string(),
                "Use `cua shot --window W --max-size 1568`, then coordinate actions with `--x/--y` (or `--x-pct/--y-pct` on the shot).".to_string(),
                "SendInput is the only reliable path; drop `--background`, and keep key holds (50+ ms) for games that poll per frame.".to_string(),
                "Verify with a fresh shot, not with the UIA tree.".to_string(),
            ],
        )
    } else if is_tk(&info.class, framework) {
        (
            Kind::Tk,
            vec![
                "Tk draws on one canvas: background message clicks are dropped by the widget.".to_string(),
                "Use foreground clicks (`cua click --window W --x … --y …` without `--background`); UIA exposes little beyond the canvas.".to_string(),
                "Read values with `cua shot` + `cua ocr` when `cua text` returns nothing.".to_string(),
            ],
        )
    } else if is_browser(&info.process) {
        (
            Kind::Browser,
            vec![
                "A browser window: the accessibility tree is rich, but background message clicks often land on the render surface only.".to_string(),
                "Prefer `cua find --window W --name …` + `cua click --index N --background` (Invoke/MSAA path) and fall back to a foreground click when the receipt says the tree did not change.".to_string(),
                "For logged-in pages the `cua browser` bridge is cheaper and more stable than pixels.".to_string(),
            ],
        )
    } else if is_chromium(&info.class, framework) {
        (
            Kind::Chromium,
            vec![
                "A Chromium/Electron shell: the tree is real but shallow until the first client query warms it up.".to_string(),
                "Run `cua find --window W --name …` (it re-walks) and click by index; if the first read came back tiny, repeat once — the tree builds lazily.".to_string(),
                "Background clicks work through Invoke/MSAA; when a control has no pattern, use a foreground click, not repeated background retries.".to_string(),
            ],
        )
    } else if named <= 3 && interactive <= 1 {
        (
            Kind::NoTree,
            vec![
                "The provider publishes almost nothing: treat this as a picture.".to_string(),
                "`cua shot --window W --max-size 1568` then `cua perception --image …` or `cua ocr` to ground targets; click with `--x/--y`.".to_string(),
                "Re-run `cua state` once after the window is foregrounded: some providers only build their tree when visible.".to_string(),
            ],
        )
    } else if interactive < 3 || named < 8 {
        (
            Kind::SparseTree,
            vec![
                "A sparse tree: names exist but containers and some controls are missing.".to_string(),
                "`cua find --window W --name …` first; add `--all` when the element you want is an unnamed pane.".to_string(),
                "For input fields `cua set-text` (WM_SETTEXT) is instant; `set-value` (ValuePattern) is the next choice.".to_string(),
            ],
        )
    } else {
        (
            Kind::Accessible,
            vec![
                "A normal accessible window: text and indices are the cheap path.".to_string(),
                "`cua find --window W --name …` (one line per hit) → `cua click --index N`; read results with `cua text`, not screenshots.".to_string(),
                "Prefer `cua set-text` for whole-field replacement and `cua batch` for multi-step work.".to_string(),
            ],
        )
    };

    if popups > 0 {
        plan.push(format!(
            "{} owned popup(s) are open: resolve them first (`cua state` lists them), before acting on the main window.",
            popups
        ));
    }
    if elements == 0 {
        plan.push("The tree walk returned no nodes; start from a screenshot.".to_string());
    }

    Advice {
        kind,
        plan,
        signals: json!({
            "class": info.class,
            "process": info.process,
            "framework": framework,
            "elements": elements,
            "named": named,
            "interactive": interactive,
            "blocked": blocked,
            "popups": popups,
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(class: &str, process: &str) -> WinInfo {
        WinInfo {
            hwnd: 1,
            title: "t".into(),
            class: class.into(),
            pid: 2,
            process: process.into(),
            exe_path: String::new(),
            visible: true,
            minimized: false,
            maximized: false,
            foreground: false,
            rect: [0, 0, 100, 100],
            desktop_area: false,
            cloaked: false,
            hung: false,
            z_order: 0,
        }
    }

    #[test]
    fn games_and_browsers_are_recognised() {
        assert_eq!(classify(&info("UnityWndClass", "game.exe"), "", 0, 0, 0, None, 0).kind, Kind::Game);
        assert_eq!(classify(&info("Chrome_WidgetWin_1", "chrome.exe"), "Chrome", 500, 300, 100, None, 0).kind, Kind::Browser);
        assert_eq!(classify(&info("Chrome_WidgetWin_1", "ChatGPT.exe"), "Win32", 80, 40, 20, None, 0).kind, Kind::Chromium);
        assert_eq!(classify(&info("TkChild", "app.exe"), "", 20, 4, 2, None, 0).kind, Kind::Tk);
    }

    #[test]
    fn sparse_and_empty_trees_are_separated() {
        assert_eq!(classify(&info("X", "a.exe"), "Win32", 4, 2, 0, None, 0).kind, Kind::NoTree);
        assert_eq!(classify(&info("X", "a.exe"), "Win32", 40, 6, 2, None, 0).kind, Kind::SparseTree);
        assert_eq!(classify(&info("X", "a.exe"), "Win32", 400, 200, 60, None, 0).kind, Kind::Accessible);
    }

    #[test]
    fn elevation_beats_every_other_signal() {
        let a = classify(&info("Chrome_WidgetWin_1", "chrome.exe"), "Chrome", 500, 300, 100, Some("target_elevated_cua_not"), 0);
        assert_eq!(a.kind, Kind::Elevated);
        assert!(a.plan[0].contains("integrity"));
    }

    #[test]
    fn popups_append_a_plan_step() {
        let a = classify(&info("X", "a.exe"), "Win32", 400, 200, 60, None, 2);
        assert!(a.plan.last().unwrap().contains("2 owned popup"));
    }
}
