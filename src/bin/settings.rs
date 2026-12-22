// cua-settings — the GPUI settings app for the cua CLI.
//
// Every optional cua setting lives in one flat JSON file
// (%LOCALAPPDATA%\cua\config.json) that the CLI reads lazily on each run:
// pointer_preview, session_start_show_viewer, the SafetyConfig fields
// (full_mode, require_shot_id_for_coords, deny_processes, deny_key_modifiers,
// levels) and a few browser keys. This window edits that file directly so the
// user can choose their own defaults instead of being asked mid-flight by the
// agent. The same file holds `data_root`, the movable root for cache,
// recordings, browser profiles and the default model directory; it stays in
// the fixed bootstrap directory so the CLI can find that root before reading
// anything else. Unknown keys are preserved on save (the merge mirrors
// util::set_full_mode), and a malformed config is never overwritten.

// GUI subsystem: launching the settings window must not flash a console.
#![windows_subsystem = "windows"]

use gpui::{
    div, prelude::*, px, rgb, rgba, size, App, Application, Bounds, Context, FontWeight,
    SharedString, Window, WindowBounds, WindowOptions,
};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

#[path = "shared/data_root.rs"]
mod data_root;

#[path = "../python_runtime.rs"]
mod python_runtime;
use python_runtime::PythonMode;

const KNOWN_DENY_PROCESSES: &[&str] = &[
    "cmd",
    "powershell",
    "pwsh",
    "windowsterminal",
    "conhost",
    "wt",
    "taskmgr",
    "regedit",
    "mmc",
    "control",
    "1password",
    "keepassxc",
    "keepass",
    "bitwarden",
    "dashlane",
    "lastpass",
    "ms-settings",
    "systemsettings",
];

const KNOWN_DENY_KEY_MODIFIERS: &[&str] = &["win", "meta", "logo"];

/// The deny lists util::SafetyConfig::default ships with — an absent
/// config.json must preview these, or one save would wipe the deny list.
const DEFAULT_DENY_PROCESSES: &[&str] = KNOWN_DENY_PROCESSES;
const DEFAULT_DENY_KEY_MODIFIERS: &[&str] = KNOWN_DENY_KEY_MODIFIERS;

fn data_dir() -> std::path::PathBuf {
    data_root::dir()
}

fn config_path() -> std::path::PathBuf {
    data_root::config_path()
}

fn load_config() -> Value {
    std::fs::read(config_path())
        .ok()
        .and_then(|b| {
            let b = b
                .strip_prefix(b"\xEF\xBB\xBF".as_slice())
                .unwrap_or(&b)
                .to_vec();
            serde_json::from_slice(&b).ok()
        })
        .unwrap_or_else(|| json!({}))
}

fn bool_of(v: &Value, key: &str, default: bool) -> bool {
    v.get(key).and_then(|x| x.as_bool()).unwrap_or(default)
}

fn strings_of(v: &Value, key: &str) -> Vec<String> {
    v.get(key)
        .and_then(|x| x.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|s| s.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default()
}

#[derive(Clone)]
struct Settings {
    pointer_preview: bool,
    session_start_show_viewer: bool,
    /// Run child-session automation without a visible viewer window by default
    /// (the "后台电脑控制" switch — maps to the same config key the CLI reads).
    session_headless: bool,
    /// Main-session control overlay switches (all opt-in; the CLI reads the
    /// same keys and the resident preview host draws the actual widgets).
    control_border: bool,
    control_center_tip: bool,
    control_click_interrupt: bool,
    full_mode: bool,
    require_shot_id_for_coords: bool,
    /// Recorder JPEG quality 1-100 (cua rec --quality default).
    rec_quality: u8,
    /// Recorder frames per second.
    rec_fps: u32,
    /// A brand-new browser profile may import the main profile's passwords and
    /// history (cua edge --import-passwords / --no-import-passwords default).
    browser_import_passwords: bool,
    /// Browser bridge daemon port (default 8765).
    browser_port: u16,
    /// Per browser tool-call timeout in ms (default 40000).
    browser_timeout_ms: u64,
    /// Use the visual layout detector (YOLO/OCR "OmniParser-style" grounding)
    /// in addition to the UIA tree. Maps to `perception_layout`.
    perception_layout: bool,
    /// On-screen inspector for the foreground window: UIA control rectangles,
    /// plus OCR/detector rectangles when `perception_layout` is on. Maps to
    /// `live_inspector` (default off).
    live_inspector: bool,
    /// Preferred inference device for the visual detector.
    /// Written to config as `det_backend`.
    det_backend: DetBackend,
    /// Movable data root (`data_root`): cache, recordings, sandbox/session
    /// state, browser profiles and the default model directory. Empty means
    /// the bootstrap directory `%LOCALAPPDATA%\cua`; `CUA_DATA_DIR` still wins.
    /// `config.json` itself stays in the bootstrap directory.
    data_root: String,
    /// Local model root (`model_dir`). Empty means `<data_root>\models`; `CUA_MODEL_DIR`
    /// still wins when set.
    model_dir: String,
    /// Which Python `cua python` uses when neither --python nor CUA_PYTHON
    /// overrides it. `Bundled` is the shipped embeddable runtime.
    python_mode: PythonMode,
    /// Directory chosen for `PythonMode::Custom`; it must contain python.exe.
    python_path: String,
    deny_processes: Vec<String>,
    deny_key_modifiers: Vec<String>,
}

/// Inference device for the visual detector. `Auto` lets the CLI choose
/// (CUDA if compiled in and available, then WGPU, then CPU).
#[derive(Clone, Copy, PartialEq, Eq)]
enum DetBackend {
    Auto,
    Cuda,
    Wgpu,
    Cpu,
}

impl DetBackend {
    fn as_str(self) -> &'static str {
        match self {
            DetBackend::Auto => "auto",
            DetBackend::Cuda => "cuda",
            DetBackend::Wgpu => "wgpu",
            DetBackend::Cpu => "cpu",
        }
    }
    fn from_str(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "cuda" => DetBackend::Cuda,
            "wgpu" => DetBackend::Wgpu,
            "cpu" | "flex" => DetBackend::Cpu,
            _ => DetBackend::Auto,
        }
    }
    fn label(self) -> &'static str {
        match self {
            DetBackend::Auto => "自动",
            DetBackend::Cuda => "CUDA",
            DetBackend::Wgpu => "WGPU",
            DetBackend::Cpu => "CPU",
        }
    }
    const ALL: [DetBackend; 4] = [
        DetBackend::Auto,
        DetBackend::Cuda,
        DetBackend::Wgpu,
        DetBackend::Cpu,
    ];
}

impl Settings {
    fn load() -> Self {
        let v = load_config();
        let exists = config_path().exists();
        // an absent config.json: the CLI would fall back to the shipped
        // deny lists (util::SafetyConfig::default) — mirror them here so the
        // first save does not wipe them
        let deny_processes = {
            let list = strings_of(&v, "deny_processes");
            if list.is_empty() && !exists {
                DEFAULT_DENY_PROCESSES
                    .iter()
                    .map(|s| s.to_string())
                    .collect()
            } else {
                list
            }
        };
        let deny_key_modifiers = {
            let list = strings_of(&v, "deny_key_modifiers");
            if list.is_empty() && !exists {
                DEFAULT_DENY_KEY_MODIFIERS
                    .iter()
                    .map(|s| s.to_string())
                    .collect()
            } else {
                list
            }
        };
        Settings {
            pointer_preview: bool_of(&v, "pointer_preview", true),
            session_start_show_viewer: bool_of(&v, "session_start_show_viewer", false),
            session_headless: bool_of(&v, "session_headless", false),
            control_border: bool_of(&v, "control_border", false),
            control_center_tip: bool_of(&v, "control_center_tip", false),
            control_click_interrupt: bool_of(&v, "control_click_interrupt", false),
            full_mode: bool_of(&v, "full_mode", false),
            require_shot_id_for_coords: bool_of(&v, "require_shot_id_for_coords", true),
            rec_quality: v
                .get("rec_quality")
                .and_then(|x| x.as_u64())
                .map(|q| q.clamp(1, 100) as u8)
                .unwrap_or(80),
            rec_fps: v
                .get("rec_fps")
                .and_then(|x| x.as_u64())
                .map(|f| f.clamp(1, 30) as u32)
                .unwrap_or(2),
            browser_import_passwords: bool_of(&v, "browser_import_passwords", true),
            browser_port: v
                .get("browser_port")
                .and_then(|x| x.as_u64())
                .map(|p| p.clamp(1, 65535) as u16)
                .unwrap_or(8765),
            browser_timeout_ms: v
                .get("browser_timeout_ms")
                .and_then(|x| x.as_u64())
                .map(|t| t.clamp(1000, 300_000))
                .unwrap_or(40_000),
            perception_layout: bool_of(&v, "perception_layout", false),
            live_inspector: bool_of(&v, "live_inspector", false),
            det_backend: v
                .get("det_backend")
                .and_then(|x| x.as_str())
                .map(DetBackend::from_str)
                .unwrap_or(DetBackend::Auto),
            data_root: v
                .get(data_root::KEY)
                .and_then(|x| x.as_str())
                .unwrap_or_default()
                .trim()
                .to_string(),
            model_dir: v
                .get("model_dir")
                .and_then(|x| x.as_str())
                .unwrap_or_default()
                .trim()
                .to_string(),
            python_mode: v
                .get(python_runtime::MODE_KEY)
                .and_then(|x| x.as_str())
                .map(PythonMode::from_str)
                .unwrap_or(PythonMode::Bundled),
            python_path: v
                .get(python_runtime::PATH_KEY)
                .and_then(|x| x.as_str())
                .unwrap_or_default()
                .trim()
                .to_string(),
            deny_processes,
            deny_key_modifiers,
        }
    }
}

/// Merge the edited keys into the existing config object (unknown keys —
/// browser_port, levels, whatever the CLI adds next — survive untouched).
/// A malformed or non-object config is never overwritten.
fn save_settings(s: &Settings) -> Result<(), String> {
    // A malformed (non-object) config must never be overwritten: read the RAW
    // file — load_config() would silently hand back an empty object for it.
    let existing = std::fs::read(config_path())
        .ok()
        .and_then(|b| {
            let b = b
                .strip_prefix(b"\xEF\xBB\xBF".as_slice())
                .unwrap_or(&b)
                .to_vec();
            serde_json::from_slice::<Value>(&b).ok()
        })
        .filter(|v| v.is_object());
    if config_path().exists() && existing.is_none() {
        return Err("config.json 不是合法的 JSON 对象，拒绝覆盖".into());
    }
    let mut v = existing.unwrap_or_else(|| json!({}));
    let obj = v.as_object_mut().unwrap();
    obj.insert("pointer_preview".into(), json!(s.pointer_preview));
    obj.insert(
        "session_start_show_viewer".into(),
        json!(s.session_start_show_viewer),
    );
    obj.insert("session_headless".into(), json!(s.session_headless));
    obj.insert("control_border".into(), json!(s.control_border));
    obj.insert("control_center_tip".into(), json!(s.control_center_tip));
    obj.insert(
        "control_click_interrupt".into(),
        json!(s.control_click_interrupt),
    );
    obj.insert("full_mode".into(), json!(s.full_mode));
    obj.insert(
        "require_shot_id_for_coords".into(),
        json!(s.require_shot_id_for_coords),
    );
    obj.insert("rec_quality".into(), json!(s.rec_quality));
    obj.insert("rec_fps".into(), json!(s.rec_fps));
    obj.insert(
        "browser_import_passwords".into(),
        json!(s.browser_import_passwords),
    );
    obj.insert("browser_port".into(), json!(s.browser_port));
    obj.insert("browser_timeout_ms".into(), json!(s.browser_timeout_ms));
    obj.insert("perception_layout".into(), json!(s.perception_layout));
    obj.insert("live_inspector".into(), json!(s.live_inspector));
    obj.insert("det_backend".into(), json!(s.det_backend.as_str()));
    obj.insert(data_root::KEY.into(), json!(s.data_root));
    obj.insert("model_dir".into(), json!(s.model_dir));
    obj.insert(
        python_runtime::MODE_KEY.into(),
        json!(s.python_mode.as_str()),
    );
    obj.insert(python_runtime::PATH_KEY.into(), json!(s.python_path));
    obj.insert("deny_processes".into(), json!(s.deny_processes));
    obj.insert("deny_key_modifiers".into(), json!(s.deny_key_modifiers));
    let pretty = serde_json::to_string_pretty(&v).map_err(|e| e.to_string())?;
    let path = config_path();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    std::fs::write(path, pretty).map_err(|e| e.to_string())
}

struct SettingsView {
    cfg: Settings,
    /// `data_root` / `model_dir` when this window opened. A change is the
    /// trigger for the corresponding "move existing files too?" prompt;
    /// unrelated saves must stay quiet.
    data_root_at_open: String,
    model_dir_at_open: String,
    /// Pending move, rendered as an in-window confirmation. Nothing is moved
    /// until the user picks the primary action. Further moves wait in
    /// `pending_moves` so a data-root change followed by a model change does
    /// not silently drop the second prompt.
    move_prompt: Option<MovePlan>,
    pending_moves: Vec<MovePlan>,
    status: Option<&'static str>,
    error: Option<String>,
    /// Read-only environment probes, refreshed on open and on demand. They
    /// never write anything — they only answer "is this feature usable here?".
    health: Vec<Probe>,
    probing: bool,
    python: Option<PythonPaths>,
    /// gpui only routes wheel events to an overflow_y_scroll element when a
    /// ScrollHandle is tracked on it.
    scroll: gpui::ScrollHandle,
}

/// One line in the 状态检测 section: what was checked and how it came out.
#[derive(Clone)]
struct Probe {
    label: &'static str,
    state: ProbeState,
    detail: String,
}

#[derive(Clone, Copy, PartialEq)]
enum ProbeState {
    Ok,
    Warn,
    Fail,
    Unknown,
}

impl ProbeState {
    fn glyph(self) -> &'static str {
        match self {
            ProbeState::Ok => "✓",
            ProbeState::Warn => "!",
            ProbeState::Fail => "✕",
            ProbeState::Unknown => "?",
        }
    }
    fn color(self) -> u32 {
        match self {
            ProbeState::Ok => 0xffffff,
            ProbeState::Warn => 0xc9c9c9,
            ProbeState::Fail => 0x8a8a8a,
            ProbeState::Unknown => 0x5a5a5a,
        }
    }
}

/// Where cua.exe / cua-session-host.exe live — the same lookup the CLI does
/// (CUA_SESSION_HOST override, else next to the running executable).
fn exe_dir() -> std::path::PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_else(|| std::path::PathBuf::from("."))
}

/// Source-tree `python/` for a dev build; installed builds rely on the copy
/// next to cua.exe. `env!` is evaluated at compile time.
fn source_python_dir() -> Option<PathBuf> {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("python");
    p.is_dir().then_some(p)
}

/// `CUA_PYTHON` beats the settings file in python_cell.rs; surface that here
/// so the window never promises a runtime the CLI will ignore.
fn env_python_override() -> Option<PathBuf> {
    std::env::var("CUA_PYTHON")
        .ok()
        .filter(|p| !p.trim().is_empty())
        .and_then(|p| python_runtime::normalize(Path::new(p.trim())))
}

#[derive(Default)]
struct PythonPaths {
    bundled: Option<PathBuf>,
    path: Option<PathBuf>,
    custom: Option<PathBuf>,
    env: Option<PathBuf>,
}

impl PythonPaths {
    fn detect(custom: &str) -> Self {
        Self {
            bundled: python_runtime::bundled(&exe_dir(), source_python_dir().as_deref()),
            path: python_runtime::find_on_path(),
            custom: python_runtime::normalize(Path::new(custom.trim())),
            env: env_python_override(),
        }
    }
}

fn session_host_path() -> std::path::PathBuf {
    if let Ok(p) = std::env::var("CUA_SESSION_HOST") {
        let p = std::path::PathBuf::from(p);
        if p.is_file() {
            return p;
        }
    }
    exe_dir().join("cua-session-host.exe")
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum MoveKind {
    Data,
    Model,
}

impl MoveKind {
    fn title(self) -> &'static str {
        match self {
            MoveKind::Data => "本地数据目录已修改",
            MoveKind::Model => "模型目录已修改",
        }
    }
    fn subtitle(self) -> &'static str {
        match self {
            MoveKind::Data => "确认是否迁移现有本地数据",
            MoveKind::Model => "确认是否同时搬运本地模型",
        }
    }
    fn question(self) -> &'static str {
        match self {
            MoveKind::Data => "是否把现有本地数据迁到新目录？",
            MoveKind::Model => "是否把现有模型搬到新目录？",
        }
    }
    fn accept(self) -> &'static str {
        match self {
            MoveKind::Data => "迁移数据",
            MoveKind::Model => "搬运模型",
        }
    }
    fn detail(self) -> &'static str {
        match self {
            MoveKind::Data => {
                "包含缓存、录制、沙盒/会话状态、浏览器 Profile 和默认模型；config.json 留在默认目录用于定位。"
            }
            MoveKind::Model => "后台移动文件；完成后原目录会清空。",
        }
    }
    fn keep(self) -> &'static str {
        match self {
            MoveKind::Data => "不迁：只保存新地址，旧数据留在原目录。",
            MoveKind::Model => "不搬：只保存新地址，不移动文件。",
        }
    }
}

#[derive(Clone)]
struct MovePlan {
    kind: MoveKind,
    from: PathBuf,
    to: PathBuf,
    target_nonempty: bool,
}

/// Resolve the same data root the runtime will use. `CUA_DATA_DIR` pins it.
fn effective_data_dir(raw: &str) -> PathBuf {
    data_root::effective(raw)
}

/// Resolve the same directory the runtime will use. An explicit
/// `CUA_MODEL_DIR` overrides the config, so changing the setting cannot move
/// models that are actually loaded from the environment path.
fn effective_model_dir(raw: &str) -> PathBuf {
    if let Ok(p) = std::env::var("CUA_MODEL_DIR") {
        let p = p.trim();
        if !p.is_empty() {
            return PathBuf::from(p);
        }
    }
    let raw = raw.trim();
    if !raw.is_empty() {
        return PathBuf::from(raw);
    }
    data_root::dir().join("models")
}

fn path_key(p: &Path) -> String {
    p.to_string_lossy()
        .replace('/', "\\")
        .trim_end_matches('\\')
        .to_ascii_lowercase()
}

fn dir_has_entries(p: &Path) -> bool {
    let Ok(rd) = std::fs::read_dir(p) else {
        return false;
    };
    rd.filter_map(Result::ok).next().is_some()
}

/// `config.json` is deliberately not part of the movable tree, so a bootstrap
/// directory holding only that file has nothing to migrate.
fn data_dir_has_payload(p: &Path) -> bool {
    let Ok(rd) = std::fs::read_dir(p) else {
        return false;
    };
    rd.filter_map(Result::ok).any(|e| {
        let name = e.file_name().to_string_lossy().to_ascii_lowercase();
        name != "config.json"
    })
}

fn model_move_plan(before: &str, after: &str) -> Option<MovePlan> {
    let from = effective_model_dir(before);
    let to = effective_model_dir(after);
    if path_key(&from) == path_key(&to) || !dir_has_entries(&from) {
        return None;
    }
    Some(MovePlan {
        kind: MoveKind::Model,
        target_nonempty: dir_has_entries(&to),
        from,
        to,
    })
}

fn data_move_plan(before: &str, after: &str) -> Option<MovePlan> {
    let from = effective_data_dir(before);
    let to = effective_data_dir(after);
    if path_key(&from) == path_key(&to)
        || data_root::nested(&from, &to)
        || !data_dir_has_payload(&from)
    {
        return None;
    }
    Some(MovePlan {
        kind: MoveKind::Data,
        target_nonempty: dir_has_entries(&to),
        from,
        to,
    })
}

/// Stop cua-owned background processes before moving their state files.
/// Browser windows themselves are not killed; the prompt tells the user to
/// close CuaEdge/CuaChrome because Chromium keeps profile databases locked.
fn stop_cua_services_for_move() {
    let exe = exe_dir().join("cua.exe");
    if !exe.is_file() {
        return;
    }
    for args in [
        &["daemon", "stop"][..],
        &["host", "stop"][..],
        &["preview", "stop"][..],
        &["browser", "stop"][..],
        &["perception", "serve", "--stop"][..],
    ] {
        let mut cmd = std::process::Command::new(&exe);
        cmd.args(args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        let _ = cmd.status();
    }
}

/// Start robocopy detached so the settings window stays responsive. Models and
/// browser profiles can be several GB; the move must outlive the settings
/// process. A data-root move keeps `config.json` in the bootstrap directory:
/// it is the pointer that lets every later CLI run find the new root.
fn spawn_move(plan: &MovePlan) -> Result<PathBuf, String> {
    let robocopy = std::env::var_os("SystemRoot")
        .map(|root| PathBuf::from(root).join("System32").join("robocopy.exe"))
        .unwrap_or_else(|| PathBuf::from("robocopy.exe"));
    if robocopy.is_absolute() && !robocopy.is_file() {
        return Err("找不到 robocopy.exe，无法搬运".into());
    }
    let log = if plan.kind == MoveKind::Data {
        stop_cua_services_for_move();
        std::env::temp_dir().join("cua-data-move.log")
    } else {
        data_root::base_dir().join("model-move.log")
    };
    if let Some(parent) = log.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let mut cmd = std::process::Command::new(&robocopy);
    cmd.arg(&plan.from).arg(&plan.to).args([
        "/E", "/MOVE", "/R:2", "/W:2", "/MT:8", "/NFL", "/NDL", "/NJH", "/NP",
    ]);
    if plan.kind == MoveKind::Data {
        // The bootstrap config must never be moved out of its fixed location.
        // Pass the full path so a browser profile's own config.json is copied.
        let bootstrap = plan.from.join("config.json");
        cmd.arg("/XF").arg(bootstrap.as_os_str());
    }
    cmd.arg(format!("/LOG+:{}", log.display()))
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd.spawn()
        .map(|_| log)
        .map_err(|e| format!("启动搬运失败：{e}"))
}

/// Start the resident preview host so the live inspector appears immediately
/// after saving. `cua preview serve` takes over from an older host itself; a
/// hidden console keeps the settings window clean. A missing cua.exe is not
/// fatal — the switch is still saved and the next CLI run creates the host.
fn ensure_preview_host() -> Result<(), String> {
    let exe = exe_dir().join("cua.exe");
    if !exe.is_file() {
        return Err("找不到 cua.exe，设置已保存；下次运行 cua 时会自动启动控件查看".into());
    }
    let mut cmd = std::process::Command::new(&exe);
    cmd.args(["preview", "serve"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd.spawn()
        .map(|_| ())
        .map_err(|e| format!("启动控件查看宿主失败：{e}"))
}

/// Child Sessions (WTS) — the hard prerequisite for `cua session start`.
/// Reads the same WTSIsChildSessionsEnabled the CLI gates on; a missing or
/// failing call is reported as unknown, never as a false "off".
fn probe_child_sessions() -> (ProbeState, String) {
    #[link(name = "wtsapi32")]
    extern "system" {
        fn WTSIsChildSessionsEnabled(enabled: *mut i32) -> i32;
    }
    let mut enabled = 0i32;
    let ok = unsafe { WTSIsChildSessionsEnabled(&mut enabled) };
    if ok == 0 {
        return (ProbeState::Unknown, "无法查询 WTS 子会话状态".into());
    }
    if enabled != 0 {
        (ProbeState::Ok, "已启用 · 可直接 cua session start".into())
    } else {
        (
            ProbeState::Fail,
            "未启用 · 运行 cua session setup（需管理员）后注销重登".into(),
        )
    }
}

fn probe_session_host() -> (ProbeState, String) {
    let p = session_host_path();
    let viewer = std::env::var_os("CUA_VIEWER_EXE").map(PathBuf::from)
        .filter(|path| path.is_file()).unwrap_or_else(|| exe_dir().join("cua-rdp-viewer.exe"));
    if !viewer.is_file() {
        return (ProbeState::Fail, format!("缺少 {} · 重跑 install.ps1", viewer.display()));
    }
    let agent = viewer.with_file_name("cua-agent.exe");
    if !agent.is_file() {
        return (ProbeState::Fail, format!("缺少 {} · 重跑 install.ps1", agent.display()));
    }
    if p.is_file() {
        (ProbeState::Ok, format!("原生观察窗 {} · 设置助手就绪", viewer.display()))
    } else {
        (
            ProbeState::Fail,
            format!("缺少 {} · 重跑 install.ps1", p.display()),
        )
    }
}

/// Is a child session already running? Reads the state file the CLI writes and
/// checks the recorded host pid is still alive.
fn probe_session_running() -> (ProbeState, String) {
    let path = data_dir().join("session.json");
    let Ok(bytes) = std::fs::read(&path) else {
        return (ProbeState::Warn, "无运行中的子会话".into());
    };
    let v: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    let pid = v.get("host_pid").and_then(|x| x.as_u64()).unwrap_or(0) as u32;
    let sid = v
        .get("child_session_id")
        .and_then(|x| x.as_u64())
        .unwrap_or(0);
    if pid == 0 {
        return (ProbeState::Warn, "无运行中的子会话".into());
    }
    if pid_alive(pid) {
        (
            ProbeState::Ok,
            format!("运行中 · 宿主 pid {pid} · 会话 {sid}"),
        )
    } else {
        (ProbeState::Warn, "状态文件残留，宿主已退出".into())
    }
}

/// A pid is alive iff OpenProcess + GetExitCodeProcess reports STILL_ACTIVE.
/// This bin cannot reach the CLI's crate::win helpers, so the probe is local.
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

/// Browser bridge daemon + extension. The daemon publishes /health on the
/// configured port; we do a raw TCP GET with a short deadline so the settings
/// window never hangs when nothing is listening.
fn probe_browser_bridge() -> (ProbeState, String) {
    let cfg = load_config();
    let port = cfg
        .get("browser_port")
        .and_then(|x| x.as_u64())
        .map(|p| p as u16)
        .unwrap_or(8765);
    let body = http_get_health(port);
    match body {
        Some(v) => {
            let ext = v
                .get("extension")
                .and_then(|x| x.as_bool())
                .unwrap_or(false);
            let build = v
                .get("extension_build")
                .and_then(|x| x.as_str())
                .unwrap_or("");
            if ext {
                (
                    ProbeState::Ok,
                    if build.is_empty() {
                        format!("端口 {port} · 扩展已连接")
                    } else {
                        format!("端口 {port} · 扩展已连接（{build}）")
                    },
                )
            } else {
                (
                    ProbeState::Warn,
                    format!("端口 {port} · 守护进程在跑，扩展未连接"),
                )
            }
        }
        None => (
            ProbeState::Warn,
            format!("端口 {port} 无响应 · cua browser status 可拉起"),
        ),
    }
}

fn http_get_health(port: u16) -> Option<Value> {
    use std::io::{Read, Write};
    use std::net::{SocketAddr, TcpStream};
    use std::time::Duration;
    let addr: SocketAddr = ([127, 0, 0, 1], port).into();
    let mut s = TcpStream::connect_timeout(&addr, Duration::from_millis(300)).ok()?;
    let deadline = std::time::Instant::now() + Duration::from_millis(900);
    let _ = s.set_write_timeout(Some(Duration::from_millis(600)));
    let req =
        format!("GET /health HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n");
    s.write_all(req.as_bytes()).ok()?;
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        let remaining = deadline.checked_duration_since(std::time::Instant::now())?;
        s.set_read_timeout(Some(remaining)).ok()?;
        match s.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                buf.extend_from_slice(&chunk[..n]);
                if buf.len() > 256 * 1024 {
                    break;
                }
            }
            Err(_) => break,
        }
    }
    let text = String::from_utf8_lossy(&buf);
    let body = text.split("\r\n\r\n").nth(1)?;
    serde_json::from_str(body.trim()).ok()
}

/// Pointer preview host: the overlay process is `cua preview serve`. A live
/// preview-<session>.json with a live pid means the bubble will show up.
fn probe_preview_host() -> (ProbeState, String) {
    let dir = data_dir();
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return (ProbeState::Warn, "未启动（首次动作时自动拉起）".into());
    };
    let mut alive = 0usize;
    for e in entries.flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        if !name.starts_with("preview-") || !name.ends_with(".json") {
            continue;
        }
        let Ok(bytes) = std::fs::read(e.path()) else {
            continue;
        };
        let v: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        let pid = v.get("pid").and_then(|x| x.as_u64()).unwrap_or(0) as u32;
        if pid != 0 && pid_alive(pid) {
            alive += 1;
        }
    }
    if alive > 0 {
        (ProbeState::Ok, format!("{alive} 个预览宿主在线"))
    } else {
        (ProbeState::Warn, "未启动（首次动作时自动拉起）".into())
    }
}

fn probe_rec_encoder() -> (ProbeState, String) {
    // Media Foundation H.264 is compiled in; only the ffmpeg fallback needs a
    // binary. Report the compiled path as usable, and whether ffmpeg is around.
    let cfg = load_config();
    let ff = cfg
        .get("ffmpeg_path")
        .and_then(|x| x.as_str())
        .map(|s| s.to_string())
        .filter(|s| !s.trim().is_empty());
    match ff {
        Some(p) if std::path::Path::new(&p).is_file() => {
            (ProbeState::Ok, format!("内置 H.264 + ffmpeg 回退（{p}）"))
        }
        Some(p) => (
            ProbeState::Warn,
            format!("内置 H.264 可用；ffmpeg_path 无效（{p}）"),
        ),
        None => (ProbeState::Ok, "内置 H.264（Media Foundation）".into()),
    }
}

/// Config file sanity: parseable, and not silently falling back to defaults.
fn probe_config() -> (ProbeState, String) {
    let p = config_path();
    let Ok(bytes) = std::fs::read(&p) else {
        return (ProbeState::Warn, "不存在 · 首次保存时创建".into());
    };
    let b = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&bytes);
    match serde_json::from_slice::<Value>(b) {
        Ok(v) if v.is_object() => (ProbeState::Ok, p.display().to_string()),
        Ok(_) => (
            ProbeState::Fail,
            "不是 JSON 对象 · CLI 会忽略它，且保存被拒".into(),
        ),
        Err(e) => (ProbeState::Fail, format!("JSON 解析失败：{e}")),
    }
}

fn probe_output(cmd: &mut std::process::Command, timeout: std::time::Duration) -> std::io::Result<String> {
    use std::os::windows::process::CommandExt;
    use std::process::Stdio;
    use std::time::{Duration, Instant};

    let mut child = cmd.creation_flags(0x0800_0000) // CREATE_NO_WINDOW
        .stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn()?;
    let deadline = Instant::now() + timeout;
    loop {
        let error = match child.try_wait() {
            Ok(Some(status)) if status.success() => {
                let output = child.wait_with_output()?;
                return Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned());
            }
            Ok(Some(_)) => return Err(std::io::Error::other("检测程序执行失败")),
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(20));
                continue;
            }
            Ok(None) => std::io::ErrorKind::TimedOut.into(),
            Err(e) => e,
        };
        let _ = child.kill();
        let _ = child.wait();
        return Err(error);
    }
}

/// Is an NVIDIA CUDA toolkit / driver present? Checks the three things that
/// actually matter for `cargo build --features cuda`: the toolkit directory,
/// nvcc on PATH, and a usable driver via nvidia-smi.
fn probe_cuda() -> (ProbeState, String) {
    let toolkit = std::env::var("CUDA_PATH")
        .ok()
        .filter(|p| std::path::Path::new(p).is_dir());
    let nvcc = which("nvcc.exe");
    let smi = which("nvidia-smi.exe");
    let driver = if let Some(p) = smi {
        let mut cmd = std::process::Command::new(p);
        cmd.args(["--query-gpu=name,driver_version", "--format=csv,noheader"]);
        match probe_output(&mut cmd, std::time::Duration::from_secs(3)) {
            Ok(d) if !d.is_empty() => Some(d),
            Err(e) if e.kind() == std::io::ErrorKind::TimedOut => {
                return (ProbeState::Unknown, "NVIDIA 驱动检测超时，可稍后重新检测".into());
            }
            _ => return (ProbeState::Unknown, "无法读取 NVIDIA 驱动信息".into()),
        }
    } else {
        None
    };
    match (toolkit.as_deref(), nvcc.as_deref(), driver.as_deref()) {
        (Some(tk), Some(_), Some(drv)) => (
            ProbeState::Ok,
            format!("CUDA toolkit + 驱动就绪 · {drv} · {tk}"),
        ),
        (None, Some(_), Some(drv)) => (
            ProbeState::Warn,
            format!("有驱动（{drv}）但未检测到 CUDA toolkit · 点「下载 CUDA」安装后需源码构建"),
        ),
        (None, None, Some(drv)) => (
            ProbeState::Warn,
            format!("仅有驱动（{drv}）· 未安装 CUDA toolkit · 当前用 WGPU 推理"),
        ),
        (Some(_), None, Some(drv)) => (
            ProbeState::Warn,
            format!("CUDA_PATH 存在但 PATH 里没有 nvcc · {drv} · 可能需重开终端"),
        ),
        (_, _, None) => (
            ProbeState::Unknown,
            "未检测到 NVIDIA 驱动 · 使用 WGPU/CPU 推理".into(),
        ),
    }
}

fn which(exe: &str) -> Option<std::path::PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|d| d.join(exe))
        .find(|p| p.is_file())
}

/// Open a URL in the default browser. Used by the CUDA download button.
fn open_url(url: &str) -> bool {
    use windows::core::{HSTRING, PCWSTR};
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    let op = HSTRING::from("open");
    let file = HSTRING::from(url);
    let rc = unsafe {
        ShellExecuteW(
            None,
            PCWSTR(op.as_ptr()),
            PCWSTR(file.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    rc.0 as usize > 32
}

/// Which interpreter `cua python` will actually launch. Mirrors the CLI's
/// precedence: --python (invisible here) > CUA_PYTHON > config mode > PATH.
fn probe_python() -> (ProbeState, String) {
    if let Ok(raw) = std::env::var("CUA_PYTHON") {
        if !raw.trim().is_empty() {
            let path = Path::new(raw.trim());
            return match python_runtime::normalize(path) {
                Some(p) => (
                    ProbeState::Ok,
                    format!("{}（CUA_PYTHON 覆盖设置）", p.display()),
                ),
                None => (
                    ProbeState::Fail,
                    format!("CUA_PYTHON 无效：{raw}，需要 python.exe 或包含它的目录"),
                ),
            };
        }
    }
    let cfg = load_config();
    let mode = cfg
        .get(python_runtime::MODE_KEY)
        .and_then(|x| x.as_str())
        .map(PythonMode::from_str)
        .unwrap_or(PythonMode::Bundled);
    let custom = cfg
        .get(python_runtime::PATH_KEY)
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    let exe = exe_dir();
    let source = source_python_dir();
    let bundled = python_runtime::bundled(&exe, source.as_deref());
    match python_runtime::resolve(mode, &custom, &exe, source.as_deref()) {
        Ok(p) => match mode {
            PythonMode::Bundled if bundled.is_none() => (
                ProbeState::Warn,
                format!("内置运行时缺失，回退 PATH：{}", p.display()),
            ),
            _ => (
                ProbeState::Ok,
                format!("{}（{}）", p.display(), python_mode_label(mode)),
            ),
        },
        Err(e) => (
            ProbeState::Fail,
            format!("{e} · 在设置里选择 Python 或改回内置"),
        ),
    }
}

fn python_mode_label(mode: PythonMode) -> &'static str {
    match mode {
        PythonMode::Bundled => "内置",
        PythonMode::Path => "系统 PATH",
        PythonMode::Custom => "选择目录",
    }
}

fn run_probes() -> Vec<Probe> {
    let mut out = Vec::new();
    let (s, d) = probe_config();
    out.push(Probe {
        label: "配置文件",
        state: s,
        detail: d,
    });
    let (s, d) = probe_python();
    out.push(Probe {
        label: "Python 运行时",
        state: s,
        detail: d,
    });
    let (s, d) = probe_child_sessions();
    out.push(Probe {
        label: "子会话（WTS）",
        state: s,
        detail: d,
    });
    let (s, d) = probe_session_host();
    out.push(Probe {
        label: "子会话宿主",
        state: s,
        detail: d,
    });
    let (s, d) = probe_session_running();
    out.push(Probe {
        label: "子会话运行中",
        state: s,
        detail: d,
    });
    let (s, d) = probe_browser_bridge();
    out.push(Probe {
        label: "浏览器桥接",
        state: s,
        detail: d,
    });
    let (s, d) = probe_preview_host();
    out.push(Probe {
        label: "指针预览宿主",
        state: s,
        detail: d,
    });
    let (s, d) = probe_rec_encoder();
    out.push(Probe {
        label: "录制编码器",
        state: s,
        detail: d,
    });
    let (s, d) = probe_cuda();
    out.push(Probe {
        label: "CUDA 环境",
        state: s,
        detail: d,
    });
    out
}

#[derive(Clone, Copy)]
enum Toggle {
    Preview,
    ShowViewer,
    Headless,
    ControlBorder,
    ControlCenterTip,
    ControlClickInterrupt,
    FullMode,
    RequireShot,
    ImportPasswords,
    PerceptionLayout,
    LiveInspector,
}

#[derive(Clone, Copy)]
enum Chip {
    DenyProcess(usize),
    DenyModifier(usize),
}

/// Numeric settings edited with -/+ steppers (gpui 0.2 has no text input in
/// this build, and a stepper is clearer for bounded integers anyway).
#[derive(Clone, Copy)]
enum Num {
    BrowserPort,
    BrowserTimeout,
}

impl SettingsView {
    fn new(cx: &mut Context<Self>) -> Self {
        let cfg = Settings::load();
        let data_root_at_open = cfg.data_root.clone();
        let model_dir_at_open = cfg.model_dir.clone();
        let mut view = SettingsView {
            cfg,
            data_root_at_open,
            model_dir_at_open,
            move_prompt: None,
            pending_moves: Vec::new(),
            status: None,
            error: None,
            health: Vec::new(),
            probing: false,
            python: None,
            scroll: gpui::ScrollHandle::new(),
        };
        view.refresh(cx);
        view
    }

    fn toggle(&mut self, t: Toggle, cx: &mut Context<Self>) {
        match t {
            Toggle::Preview => self.cfg.pointer_preview = !self.cfg.pointer_preview,
            Toggle::ShowViewer => {
                self.cfg.session_start_show_viewer = !self.cfg.session_start_show_viewer
            }
            Toggle::Headless => self.cfg.session_headless = !self.cfg.session_headless,
            Toggle::ControlBorder => self.cfg.control_border = !self.cfg.control_border,
            Toggle::ControlCenterTip => self.cfg.control_center_tip = !self.cfg.control_center_tip,
            Toggle::ControlClickInterrupt => {
                self.cfg.control_click_interrupt = !self.cfg.control_click_interrupt
            }
            Toggle::FullMode => self.cfg.full_mode = !self.cfg.full_mode,
            Toggle::RequireShot => {
                self.cfg.require_shot_id_for_coords = !self.cfg.require_shot_id_for_coords
            }
            Toggle::ImportPasswords => {
                self.cfg.browser_import_passwords = !self.cfg.browser_import_passwords
            }
            Toggle::PerceptionLayout => self.cfg.perception_layout = !self.cfg.perception_layout,
            Toggle::LiveInspector => self.cfg.live_inspector = !self.cfg.live_inspector,
        }
        self.status = None;
        cx.notify();
    }

    // Publish diagnostics only. Edits made while probes run must win.
    fn refresh(&mut self, cx: &mut Context<Self>) {
        if self.probing {
            return;
        }
        self.probing = true;
        let custom = self.cfg.python_path.clone();
        let task = cx.background_executor().spawn(async move {
            let paths = PythonPaths::detect(&custom);
            (custom, paths, run_probes())
        });
        cx.spawn(async move |this, cx| {
            let (custom, mut paths, health) = task.await;
            let _ = this.update(cx, |view, cx| {
                if view.cfg.python_path != custom {
                    paths.custom = view.python.take().and_then(|p| p.custom);
                }
                view.python = Some(paths);
                view.health = health;
                view.probing = false;
                cx.notify();
            });
        }).detach();
        cx.notify();
    }

    fn toggle_chip(&mut self, c: Chip, cx: &mut Context<Self>) {
        let (list, item) = match c {
            Chip::DenyProcess(i) => (&mut self.cfg.deny_processes, KNOWN_DENY_PROCESSES[i]),
            Chip::DenyModifier(i) => (
                &mut self.cfg.deny_key_modifiers,
                KNOWN_DENY_KEY_MODIFIERS[i],
            ),
        };
        let item = item.to_string();
        match list.iter().position(|x| *x == item) {
            Some(pos) => {
                list.remove(pos);
            }
            None => list.push(item),
        }
        self.status = None;
        cx.notify();
    }

    /// Step a bounded numeric setting. `delta` is applied in the setting's own
    /// unit (port = 1, timeout = 5000 ms) and clamped to its range.
    fn step_num(&mut self, n: Num, delta: i64, cx: &mut Context<Self>) {
        match n {
            Num::BrowserPort => {
                let v = self.cfg.browser_port as i64 + delta;
                self.cfg.browser_port = v.clamp(1, 65535) as u16;
            }
            Num::BrowserTimeout => {
                let v = self.cfg.browser_timeout_ms as i64 + delta;
                self.cfg.browser_timeout_ms = v.clamp(1000, 300_000) as u64;
            }
        }
        self.status = None;
        cx.notify();
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        if self.move_prompt.is_some() {
            return;
        }
        if self.cfg.python_mode == PythonMode::Custom
            && python_runtime::normalize(Path::new(self.cfg.python_path.trim())).is_none()
        {
            self.error = Some("选择的 Python 目录中没有 python.exe，未保存".into());
            self.status = None;
            cx.notify();
            return;
        }
        if self.cfg.data_root != self.data_root_at_open && data_root::env_override() {
            self.error = Some("CUA_DATA_DIR 环境变量已覆盖数据目录，未保存".into());
            self.status = None;
            cx.notify();
            return;
        }
        let data_after = self.cfg.data_root.trim();
        if !data_after.is_empty() && !Path::new(data_after).is_dir() {
            self.error = Some("新数据目录不存在或不是文件夹，未保存".into());
            self.status = None;
            cx.notify();
            return;
        }
        let from = effective_data_dir(&self.data_root_at_open);
        let to = effective_data_dir(data_after);
        let data_changed = path_key(&from) != path_key(&to);
        if data_root::nested(&from, &to) && path_key(&from) != path_key(&to) {
            self.error = Some("新数据目录不能是旧目录本身、子目录或父目录，未保存".into());
            self.status = None;
            cx.notify();
            return;
        }
        let data_before = self.data_root_at_open.clone();
        let model_before = self.model_dir_at_open.clone();
        let mut plans = Vec::new();
        if let Some(plan) = data_move_plan(&data_before, &self.cfg.data_root) {
            plans.push(plan);
        }
        if let Some(plan) = model_move_plan(&model_before, &self.cfg.model_dir) {
            plans.push(plan);
        }
        match save_settings(&self.cfg) {
            Ok(()) => {
                self.data_root_at_open = self.cfg.data_root.clone();
                self.model_dir_at_open = self.cfg.model_dir.clone();
                self.error = None;
                if data_changed {
                    // Daemons keep metadata in the old root; stop them before
                    // the next command starts a second copy in the new one.
                    stop_cua_services_for_move();
                }
                let mut status = "已保存 — 下一次 cua 命令即生效";
                let mut error = None;
                let data_move = plans.iter().any(|p| p.kind == MoveKind::Data);
                self.move_prompt = plans.first().cloned();
                self.pending_moves = plans.into_iter().skip(1).collect();
                if let Some(plan) = self.move_prompt.as_ref() {
                    status = match plan.kind {
                        MoveKind::Data => "已保存 — 是否迁移本地数据？",
                        MoveKind::Model => "已保存 — 是否搬运模型？",
                    };
                }
                if self.cfg.live_inspector && !data_move {
                    match ensure_preview_host() {
                        Ok(()) => {
                            status = "已保存 — 控件查看宿主已启动";
                        }
                        Err(e) => {
                            status = "已保存 — 控件查看宿主未启动";
                            error = Some(e);
                        }
                    }
                }
                if self.move_prompt.is_some() {
                    status = match self.move_prompt.as_ref().map(|p| p.kind) {
                        Some(MoveKind::Data) => "已保存 — 是否迁移本地数据？",
                        Some(MoveKind::Model) => "已保存 — 是否搬运模型？",
                        None => status,
                    };
                }
                self.status = Some(status);
                self.error = error;
            }
            Err(e) => {
                self.error = Some(e);
                self.status = None;
            }
        }
        cx.notify();
    }

    fn advance_move(&mut self) {
        self.move_prompt = if self.pending_moves.is_empty() {
            None
        } else {
            Some(self.pending_moves.remove(0))
        };
    }

    fn accept_move(&mut self, cx: &mut Context<Self>) {
        let Some(plan) = self.move_prompt.take() else {
            return;
        };
        let kind = plan.kind;
        match spawn_move(&plan) {
            Ok(_) => {
                self.status = Some(match kind {
                    MoveKind::Data => "已保存 — 本地数据正在后台迁移",
                    MoveKind::Model => "已保存 — 模型正在后台搬运",
                });
                self.error = None;
            }
            Err(e) => {
                self.status = Some(match kind {
                    MoveKind::Data => "已保存 — 本地数据迁移未启动",
                    MoveKind::Model => "已保存 — 模型搬运未启动",
                });
                self.error = Some(e);
            }
        }
        self.advance_move();
        if self.move_prompt.is_some() {
            self.status = Some("已保存 — 还有待确认的搬运");
        }
        cx.notify();
    }

    fn decline_move(&mut self, cx: &mut Context<Self>) {
        let Some(plan) = self.move_prompt.take() else {
            return;
        };
        self.status = Some(match plan.kind {
            MoveKind::Data => "已保存 — 未迁移本地数据",
            MoveKind::Model => "已保存 — 未搬运模型",
        });
        self.advance_move();
        if self.move_prompt.is_some() {
            self.status = Some("已保存 — 还有待确认的搬运");
        }
        cx.notify();
    }

    fn pick_data_dir(&mut self, cx: &mut Context<Self>) {
        if let Some(path) = choose_data_dir() {
            self.cfg.data_root = path;
            self.status = None;
            cx.notify();
        }
    }

    fn clear_data_dir(&mut self, cx: &mut Context<Self>) {
        self.cfg.data_root.clear();
        self.status = None;
        cx.notify();
    }

    fn pick_model_dir(&mut self, cx: &mut Context<Self>) {
        if let Some(path) = choose_model_dir() {
            self.cfg.model_dir = path;
            self.status = None;
            cx.notify();
        }
    }

    fn clear_model_dir(&mut self, cx: &mut Context<Self>) {
        self.cfg.model_dir.clear();
        self.status = None;
        cx.notify();
    }

    fn pick_python_dir(&mut self, cx: &mut Context<Self>) {
        if let Some(path) = choose_python_dir() {
            self.python.get_or_insert_with(Default::default).custom =
                python_runtime::normalize(Path::new(&path));
            self.cfg.python_path = path;
            self.cfg.python_mode = PythonMode::Custom;
            self.status = None;
            cx.notify();
        }
    }

    fn clear_python_path(&mut self, cx: &mut Context<Self>) {
        if let Some(p) = &mut self.python {
            p.custom = None;
        }
        self.cfg.python_path.clear();
        self.cfg.python_mode = PythonMode::Bundled;
        self.status = None;
        cx.notify();
    }
}

fn path_panel(label: &'static str, path: &Path) -> impl IntoElement {
    div()
        .flex()
        .flex_col()
        .gap(px(3.))
        .w_full()
        .child(
            div()
                .text_size(px(11.))
                .text_color(rgb(0x737373))
                .child(label.to_string()),
        )
        .child(
            div()
                .flex()
                .items_center()
                .w_full()
                .px(px(9.))
                .py(px(7.))
                .rounded(px(7.))
                .bg(rgb(0x202020))
                .border_1()
                .border_color(rgb(0x353535))
                .overflow_hidden()
                .child(
                    div()
                        .w_full()
                        .text_size(px(12.))
                        .text_color(rgb(0xd6d6d6))
                        .child(path.display().to_string()),
                ),
        )
}

/// In-window confirmation, deliberately built from the same primitives as the
/// settings sections: #202020/#282828 surfaces, 11–13px labels, white primary
/// actions. The overlay occludes the form beneath it until the user decides.
fn move_dialog(plan: &MovePlan, cx: &mut Context<SettingsView>) -> impl IntoElement {
    let mut body = div()
        .flex()
        .flex_col()
        .gap(px(10.))
        .w_full()
        .child(path_panel("原目录", &plan.from))
        .child(path_panel("新目录", &plan.to))
        .child(
            div()
                .text_size(px(13.))
                .text_color(rgb(0xffffff))
                .font_weight(FontWeight::MEDIUM)
                .child(plan.kind.question()),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(3.))
                .child(
                    div()
                        .text_size(px(11.))
                        .text_color(rgb(0x8a8a8a))
                        .child(plan.kind.detail()),
                )
                .child(
                    div()
                        .text_size(px(11.))
                        .text_color(rgb(0x8a8a8a))
                        .child(plan.kind.keep()),
                ),
        );
    if plan.kind == MoveKind::Data {
        body = body.child(
            div()
                .text_size(px(11.))
                .text_color(rgb(0xc9a45a))
                .child("迁移前会停止 cua 后台进程；请先关闭 CuaEdge/CuaChrome 窗口。"),
        );
    }
    if plan.target_nonempty {
        body = body.child(
            div()
                .flex()
                .items_start()
                .gap(px(7.))
                .w_full()
                .px(px(9.))
                .py(px(7.))
                .rounded(px(8.))
                .bg(rgb(0x3a2f1b))
                .border_1()
                .border_color(rgb(0x5c4926))
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(rgb(0xe0b15a))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child("!"),
                )
                .child(
                    div()
                        .text_size(px(11.))
                        .text_color(rgb(0xd8c08a))
                        .child("目标目录已有内容，搬运会合并并覆盖同名文件。"),
                ),
        );
    }

    let decline = div()
        .id("move-decline")
        .flex()
        .items_center()
        .justify_center()
        .px(px(16.))
        .py(px(7.))
        .rounded(px(8.))
        .border_1()
        .border_color(rgb(0x3d3d3d))
        .text_size(px(12.))
        .text_color(rgb(0xc9c9c9))
        .cursor_pointer()
        .hover(|s| s.bg(rgb(0x2b2b2b)))
        .on_click(cx.listener(|this, _ev, _window, cx| this.decline_move(cx)))
        .child(if plan.kind == MoveKind::Data {
            "不迁"
        } else {
            "不搬"
        });

    let accept = div()
        .id("move-accept")
        .flex()
        .items_center()
        .justify_center()
        .px(px(18.))
        .py(px(7.))
        .rounded(px(8.))
        .bg(rgb(0xffffff))
        .text_size(px(12.))
        .text_color(rgb(0x000000))
        .font_weight(FontWeight::SEMIBOLD)
        .cursor_pointer()
        .hover(|s| s.bg(rgb(0xd4d4d4)))
        .on_click(cx.listener(|this, _ev, _window, cx| this.accept_move(cx)))
        .child(plan.kind.accept());

    let card = div()
        .id("move-dialog")
        .flex()
        .flex_col()
        .gap(px(14.))
        .w(px(470.))
        .max_w_full()
        .p(px(20.))
        .rounded(px(12.))
        .bg(rgb(0x282828))
        .border_1()
        .border_color(rgb(0x2e2e2e))
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(2.))
                .child(
                    div()
                        .text_size(px(16.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(plan.kind.title()),
                )
                .child(
                    div()
                        .text_size(px(11.))
                        .text_color(rgb(0x737373))
                        .child(plan.kind.subtitle()),
                ),
        )
        .child(body)
        .child(
            div()
                .flex()
                .items_center()
                .justify_end()
                .gap(px(8.))
                .w_full()
                .child(decline)
                .child(accept),
        );

    div()
        .id("move-backdrop")
        .absolute()
        .top(px(0.))
        .left(px(0.))
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .bg(rgba(0x00000080))
        .occlude()
        .child(card)
}

impl Render for SettingsView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // snapshot the chip lists so the render borrows stay simple
        let deny_processes = self.cfg.deny_processes.clone();
        let deny_mods = self.cfg.deny_key_modifiers.clone();

        let row = |label: &'static str,
                       hint: &'static str,
                       on: bool,
                       t: Toggle,
                       cx: &mut Context<Self>| {
            div()
                .id(SharedString::from(format!("row-{}", label)))
                .flex()
                .items_center()
                .justify_between()
                .w_full()
                .py(px(10.))
                .on_click(cx.listener(move |this, _ev, _window, cx| this.toggle(t, cx)))
                .cursor_pointer()
                .hover(|s| s.bg(rgb(0x2b2b2b)))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .text_size(px(13.))
                                .text_color(rgb(0xffffff))
                                .font_weight(FontWeight::MEDIUM)
                                .child(label.to_string()),
                        )
                        .child(
                            div()
                                .text_size(px(11.))
                                .text_color(rgb(0x8a8a8a))
                                .child(hint.to_string()),
                        ),
                )
                .child(toggle_switch(on))
        };

        let chips = |title: &'static str,
                         items: &'static [&'static str],
                         active: &[String],
                         chip: fn(usize) -> Chip,
                         cx: &mut Context<Self>| {
            let mut wrap = div().flex().flex_wrap().gap(px(6.)).w_full();
            for (i, item) in items.iter().enumerate() {
                let on = active.iter().any(|x| x == item);
                wrap =
                    wrap.child(
                        div()
                            .id(SharedString::from(format!("chip-{}-{}", title, item)))
                            .flex()
                            .items_center()
                            .px(px(9.))
                            .py(px(5.))
                            .rounded(px(999.))
                            .text_size(px(12.))
                            .cursor_pointer()
                            .on_click(cx.listener(move |this, _ev, _window, cx| {
                                this.toggle_chip(chip(i), cx)
                            }))
                            .when(on, |s| {
                                s.bg(rgb(0xffffff))
                                    .text_color(rgb(0x000000))
                                    .font_weight(FontWeight::MEDIUM)
                            })
                            .when(!on, |s| {
                                s.bg(rgb(0x2b2b2b))
                                    .text_color(rgb(0x8a8a8a))
                                    .border_1()
                                    .border_color(rgb(0x3d3d3d))
                            })
                            .child((*item).to_string()),
                    );
            }
            section(
                title,
                div().flex().flex_col().gap(px(6.)).w_full().child(wrap),
                cx,
            )
        };

        let mut full_rows = div().flex().flex_col().gap(px(2.)).w_full();
        full_rows = full_rows.child(row(
            "指针预览",
            "动作落点的全局气泡提示（桌面与子会话）",
            self.cfg.pointer_preview,
            Toggle::Preview,
            cx,
        ));
        full_rows = full_rows.child(row(
            "后台电脑控制",
            "子会话默认无感运行，不弹观察窗；cua session view 随时调出",
            self.cfg.session_headless,
            Toggle::Headless,
            cx,
        ));
        full_rows = full_rows.child(row(
            "启动时显示观察窗",
            "默认无感后台：观察窗隐藏，cua session view 随时调出",
            self.cfg.session_start_show_viewer,
            Toggle::ShowViewer,
            cx,
        ));
        full_rows = full_rows.child(row(
            "坐标操作需新鲜截图",
            "拒绝没有刚观察过的 shot_id 的坐标点击/拖拽",
            self.cfg.require_shot_id_for_coords,
            Toggle::RequireShot,
            cx,
        ));
        full_rows = full_rows.child(row(
            "完全模式（风险）",
            "关闭拒绝进程强制；坐标、Always-Confirm 与 Win 键防护仍然生效",
            self.cfg.full_mode,
            Toggle::FullMode,
            cx,
        ));

        // 主会话控制：叠层默认关闭，用户自行按需打开。三项互相独立，
        // 因此可以只开顶部提示、只开边框，或只开点击打断。
        let mut control_rows = div().flex().flex_col().gap(px(2.)).w_full();
        control_rows = control_rows.child(row(
            "主会话控制边框",
            "AI 控制主桌面时，在屏幕四周显示呼吸辉光边框",
            self.cfg.control_border,
            Toggle::ControlBorder,
            cx,
        ));
        control_rows = control_rows.child(row(
            "屏幕顶部被控提示",
            "在屏幕顶部显示控制胶囊，被打断后可点「继续代理」",
            self.cfg.control_center_tip,
            Toggle::ControlCenterTip,
            cx,
        ));
        control_rows = control_rows.child(row(
            "点击打断",
            "控制期间点击鼠标可打断；继续按钮恢复，停止按钮立即停止",
            self.cfg.control_click_interrupt,
            Toggle::ControlClickInterrupt,
            cx,
        ));

        // 浏览器：独立 profile 的数据迁移 + 桥接连接参数
        let mut browser_rows = div().flex().flex_col().gap(px(2.)).w_full();
        browser_rows = browser_rows.child(row(
            "新档案导入密码与历史",
            "cua edge 首次创建独立档案时，从主浏览器导入密码/历史；关闭则清空导入",
            self.cfg.browser_import_passwords,
            Toggle::ImportPasswords,
            cx,
        ));
        browser_rows = browser_rows.child(number_row(
            "桥接端口",
            "守护进程监听端口；改完需 cua browser stop 后重新拉起",
            self.cfg.browser_port as u64,
            1,
            Num::BrowserPort,
            cx,
        ));
        browser_rows = browser_rows.child(number_row(
            "工具调用超时 (ms)",
            "单次浏览器工具调用的默认截止时间",
            self.cfg.browser_timeout_ms,
            5000,
            Num::BrowserTimeout,
            cx,
        ));

        // 本地数据：所有可迁移的缓存/录制/浏览器 Profile/默认模型都挂在这个根目录。
        // config.json 本身留在固定 bootstrap 目录，只负责指向新根目录。
        let default_data_dir = data_root::base_dir();
        let data_path = if data_root::env_override() {
            format!("CUA_DATA_DIR：{}", default_data_dir.display())
        } else if self.cfg.data_root.trim().is_empty() {
            format!("默认：{}", default_data_dir.display())
        } else {
            self.cfg.data_root.clone()
        };
        let data_path_color = if data_root::env_override() {
            0xc9a45a
        } else if self.cfg.data_root.trim().is_empty() {
            0x8a8a8a
        } else {
            0xd6d6d6
        };
        let mut data_rows = div().flex().flex_col().gap(px(2.)).w_full();
        data_rows = data_rows.child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(12.))
                .w_full()
                .py(px(10.))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .min_w(px(0.))
                        .child(
                            div()
                                .text_size(px(13.))
                                .text_color(rgb(0xffffff))
                                .font_weight(FontWeight::MEDIUM)
                                .child("本地数据目录"),
                        )
                        .child(
                            div()
                                .text_size(px(11.))
                                .text_color(rgb(0x8a8a8a))
                                .child("缓存、录制、沙盒/会话状态、浏览器 Profile、默认模型；config.json 留在默认目录定位"),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .child(
                            div()
                                .id("pick-data-dir")
                                .flex()
                                .items_center()
                                .justify_center()
                                .px(px(12.))
                                .py(px(6.))
                                .rounded(px(8.))
                                .border_1()
                                .border_color(rgb(0x3d3d3d))
                                .text_size(px(12.))
                                .text_color(rgb(0xc9c9c9))
                                .cursor_pointer()
                                .hover(|s| s.bg(rgb(0x2b2b2b)))
                                .on_click(cx.listener(|this, _ev, _window, cx| {
                                    this.pick_data_dir(cx)
                                }))
                                .child("选择文件夹…"),
                        )
                        .child(
                            div()
                                .id("clear-data-dir")
                                .flex()
                                .items_center()
                                .justify_center()
                                .px(px(10.))
                                .py(px(6.))
                                .rounded(px(8.))
                                .text_size(px(12.))
                                .text_color(rgb(0x8a8a8a))
                                .cursor_pointer()
                                .hover(|s| s.bg(rgb(0x2b2b2b)))
                                .on_click(cx.listener(|this, _ev, _window, cx| {
                                    this.clear_data_dir(cx)
                                }))
                                .child("默认"),
                        ),
                ),
        );
        data_rows = data_rows.child(
            div()
                .flex()
                .items_center()
                .w_full()
                .px(px(10.))
                .py(px(7.))
                .rounded(px(8.))
                .bg(rgb(0x202020))
                .border_1()
                .border_color(rgb(0x353535))
                .min_w(px(0.))
                .overflow_hidden()
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .text_size(px(11.))
                        .text_color(rgb(data_path_color))
                        .child(data_path),
                ),
        );
        if data_root::env_override() {
            data_rows = data_rows.child(
                div()
                    .text_size(px(11.))
                    .text_color(rgb(0xc9a45a))
                    .child("CUA_DATA_DIR 环境变量已覆盖此设置；取消该变量后才能改这里。"),
            );
        }

        // 模型：本地根目录。留空走默认路径，环境变量仍然最优先。
        let default_model_dir = effective_data_dir(&self.cfg.data_root).join("models");
        let model_path = if self.cfg.model_dir.trim().is_empty() {
            format!("默认：{}", default_model_dir.display())
        } else {
            self.cfg.model_dir.clone()
        };
        let model_path_color = if self.cfg.model_dir.trim().is_empty() {
            0x8a8a8a
        } else {
            0xd6d6d6
        };
        let mut model_rows = div().flex().flex_col().gap(px(2.)).w_full();
        model_rows = model_rows.child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(12.))
                .w_full()
                .py(px(10.))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .min_w(px(0.))
                        .child(
                            div()
                                .text_size(px(13.))
                                .text_color(rgb(0xffffff))
                                .font_weight(FontWeight::MEDIUM)
                                .child("模型本地地址"),
                        )
                        .child(
                            div().text_size(px(11.)).text_color(rgb(0x8a8a8a)).child(
                                "本地模型根目录；CUA_MODEL_DIR 环境变量优先，留空用默认目录",
                            ),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .child(
                            div()
                                .id("pick-model-dir")
                                .flex()
                                .items_center()
                                .justify_center()
                                .px(px(12.))
                                .py(px(6.))
                                .rounded(px(8.))
                                .border_1()
                                .border_color(rgb(0x3d3d3d))
                                .text_size(px(12.))
                                .text_color(rgb(0xc9c9c9))
                                .cursor_pointer()
                                .hover(|s| s.bg(rgb(0x2b2b2b)))
                                .on_click(
                                    cx.listener(|this, _ev, _window, cx| this.pick_model_dir(cx)),
                                )
                                .child("选择文件夹…"),
                        )
                        .child(
                            div()
                                .id("clear-model-dir")
                                .flex()
                                .items_center()
                                .justify_center()
                                .px(px(10.))
                                .py(px(6.))
                                .rounded(px(8.))
                                .text_size(px(12.))
                                .text_color(rgb(0x8a8a8a))
                                .cursor_pointer()
                                .hover(|s| s.bg(rgb(0x2b2b2b)))
                                .on_click(
                                    cx.listener(|this, _ev, _window, cx| this.clear_model_dir(cx)),
                                )
                                .child("默认"),
                        ),
                ),
        );
        model_rows = model_rows.child(
            div()
                .flex()
                .items_center()
                .w_full()
                .px(px(10.))
                .py(px(7.))
                .rounded(px(8.))
                .bg(rgb(0x202020))
                .border_1()
                .border_color(rgb(0x353535))
                .min_w(px(0.))
                .overflow_hidden()
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .text_size(px(11.))
                        .text_color(rgb(model_path_color))
                        .child(model_path),
                ),
        );

        // Python：cua python 使用哪个解释器。默认使用随包附带的嵌入版，
        // 也可以明确选 PATH 或一个安装目录；两者都比 CUA_PYTHON/--python 低。
        let empty = PythonPaths::default();
        let PythonPaths { bundled: bundled_python, path: path_python, custom: custom_python, env: env_python } =
            self.python.as_ref().unwrap_or(&empty);
        let (python_display, python_color, python_note) = match self.cfg.python_mode {
            _ if self.python.is_none() => ("正在检测 Python…".into(), 0xc9c9c9, "可以继续修改设置".into()),
            PythonMode::Bundled => match bundled_python {
                Some(p) => (
                    p.display().to_string(),
                    0xd6d6d6,
                    "随 cua 附带的嵌入运行时，不依赖系统 Python".to_string(),
                ),
                None => (
                    "未找到内置 Python，将回退 PATH".to_string(),
                    0xc9c9c9,
                    "重新运行 install.ps1，或改选系统 PATH / 选择目录".to_string(),
                ),
            },
            PythonMode::Path => match path_python {
                Some(p) => (
                    p.display().to_string(),
                    0xd6d6d6,
                    "系统 PATH 中检测到的解释器".to_string(),
                ),
                None => (
                    "PATH 中没有 python.exe".to_string(),
                    0xc9c9c9,
                    "可改回内置，或选择一个 Python 安装目录".to_string(),
                ),
            },
            PythonMode::Custom => {
                if self.cfg.python_path.trim().is_empty() {
                    (
                        "尚未选择目录".to_string(),
                        0xc9c9c9,
                        "目录中必须包含 python.exe".to_string(),
                    )
                } else if let Some(p) = custom_python {
                    (
                        p.display().to_string(),
                        0xd6d6d6,
                        "自定义目录中的解释器".to_string(),
                    )
                } else {
                    (
                        format!("{} 下没有 python.exe", self.cfg.python_path.trim()),
                        0xc9c9c9,
                        "请选择 Python 安装目录，而不是 Scripts 子目录".to_string(),
                    )
                }
            }
        };
        let python_note = if let Some(p) = env_python {
            format!("CUA_PYTHON 正在覆盖设置：{}", p.display())
        } else {
            python_note
        };

        let mut python_pills = div().flex().items_center().gap(px(6.));
        for mode in [PythonMode::Bundled, PythonMode::Path, PythonMode::Custom] {
            let on = self.cfg.python_mode == mode;
            python_pills = python_pills.child(
                div()
                    .id(SharedString::from(format!("python-mode-{}", mode.as_str())))
                    .px(px(11.))
                    .py(px(4.))
                    .rounded(px(999.))
                    .text_size(px(12.))
                    .cursor_pointer()
                    .when(on, |s| {
                        s.bg(rgb(0xffffff))
                            .text_color(rgb(0x000000))
                            .font_weight(FontWeight::MEDIUM)
                    })
                    .when(!on, |s| {
                        s.bg(rgb(0x2b2b2b))
                            .text_color(rgb(0x8a8a8a))
                            .border_1()
                            .border_color(rgb(0x3d3d3d))
                    })
                    .on_click(cx.listener(move |this, _ev, _window, cx| {
                        this.cfg.python_mode = mode;
                        this.status = None;
                        cx.notify();
                    }))
                    .child(python_mode_label(mode)),
            );
        }

        let mut python_rows = div().flex().flex_col().gap(px(8.)).w_full();
        python_rows = python_rows.child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(12.))
                .w_full()
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .min_w(px(0.))
                        .child(
                            div()
                                .text_size(px(13.))
                                .text_color(rgb(0xffffff))
                                .font_weight(FontWeight::MEDIUM)
                                .child("Python 运行时"),
                        )
                        .child(
                            div()
                                .text_size(px(11.))
                                .text_color(rgb(0x8a8a8a))
                                .child("cua python 使用的解释器；--python 和 CUA_PYTHON 优先"),
                        ),
                )
                .child(python_pills),
        );
        python_rows = python_rows.child(
            div()
                .flex()
                .flex_col()
                .gap(px(4.))
                .w_full()
                .px(px(10.))
                .py(px(8.))
                .rounded(px(8.))
                .bg(rgb(0x202020))
                .border_1()
                .border_color(rgb(0x353535))
                .min_w(px(0.))
                .overflow_hidden()
                .child(
                    div()
                        .w_full()
                        .min_w(px(0.))
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_size(px(12.))
                        .text_color(rgb(python_color))
                        .child(python_display),
                )
                .child(
                    div()
                        .text_size(px(11.))
                        .text_color(rgb(0x8a8a8a))
                        .child(python_note),
                ),
        );
        let pick_python = div()
            .id("pick-python-dir")
            .flex()
            .items_center()
            .justify_center()
            .px(px(12.))
            .py(px(6.))
            .rounded(px(8.))
            .border_1()
            .border_color(rgb(0x3d3d3d))
            .text_size(px(12.))
            .text_color(rgb(0xc9c9c9))
            .cursor_pointer()
            .hover(|s| s.bg(rgb(0x2b2b2b)))
            .on_click(cx.listener(|this, _ev, _window, cx| this.pick_python_dir(cx)))
            .child("选择目录…");
        let mut python_actions = div()
            .flex()
            .items_center()
            .gap(px(6.))
            .w_full()
            .child(pick_python);
        if !self.cfg.python_path.trim().is_empty() || self.cfg.python_mode != PythonMode::Bundled {
            python_actions = python_actions.child(
                div()
                    .id("clear-python-path")
                    .flex()
                    .items_center()
                    .justify_center()
                    .px(px(10.))
                    .py(px(6.))
                    .rounded(px(8.))
                    .text_size(px(12.))
                    .text_color(rgb(0x8a8a8a))
                    .cursor_pointer()
                    .hover(|s| s.bg(rgb(0x2b2b2b)))
                    .on_click(cx.listener(|this, _ev, _window, cx| this.clear_python_path(cx)))
                    .child("改用内置"),
            );
        }
        python_rows = python_rows.child(python_actions);

        // 固定头部（标题 + 配置路径）
        let header = div()
            .flex()
            .items_baseline()
            .justify_between()
            .w_full()
            .child(
                div()
                    .text_size(px(17.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("CUA 设置"),
            )
            .child(
                div()
                    .text_size(px(11.))
                    .text_color(rgb(0x737373))
                    .child(config_path().display().to_string()),
            );

        // 可滚动主体：设置项 + 状态检测
        let mut body = div()
            .id("body")
            .flex()
            .flex_col()
            .w_full()
            .flex_1()
            .gap(px(14.))
            .overflow_y_scroll()
            .track_scroll(&self.scroll);

        body = body.child(section("常规", full_rows, cx));
        body = body.child(section("本地数据", data_rows, cx));
        body = body.child(section("模型", model_rows, cx));
        body = body.child(section("Python", python_rows, cx));
        body = body.child(section("主会话控制", control_rows, cx));
        body = body.child(section("浏览器", browser_rows, cx));

        // 感知：视觉布局检测（OmniParser 式）+ 推理设备 + CUDA 环境
        let mut perception_rows = div().flex().flex_col().gap(px(2.)).w_full();
        perception_rows = perception_rows.child(row(
            "视觉布局检测",
            "OCR/目标检测辅助定位（OmniParser 式）；关闭则只用 UIA 元素树",
            self.cfg.perception_layout,
            Toggle::PerceptionLayout,
            cx,
        ));
        perception_rows = perception_rows.child(row(
            "实时控件查看",
            "跟随前台窗口叠加控件框：UIA 绿色；开启视觉布局后叠加 OCR/YOLO 橙色框",
            self.cfg.live_inspector,
            Toggle::LiveInspector,
            cx,
        ));
        // device picker: four pills, the selected one inverted
        let mut dev_pills = div().flex().items_center().gap(px(6.));
        for b in DetBackend::ALL {
            let on = self.cfg.det_backend == b;
            dev_pills = dev_pills.child(
                div()
                    .id(SharedString::from(format!("dev-{}", b.as_str())))
                    .px(px(11.))
                    .py(px(4.))
                    .rounded(px(999.))
                    .text_size(px(12.))
                    .cursor_pointer()
                    .when(on, |s| {
                        s.bg(rgb(0xffffff))
                            .text_color(rgb(0x000000))
                            .font_weight(FontWeight::MEDIUM)
                    })
                    .when(!on, |s| {
                        s.bg(rgb(0x2b2b2b))
                            .text_color(rgb(0x8a8a8a))
                            .border_1()
                            .border_color(rgb(0x3d3d3d))
                    })
                    .on_click(cx.listener(move |this, _ev, _window, cx| {
                        this.cfg.det_backend = b;
                        this.status = None;
                        cx.notify();
                    }))
                    .child(b.label()),
            );
        }
        perception_rows = perception_rows.child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .w_full()
                .py(px(10.))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .text_size(px(13.))
                                .text_color(rgb(0xffffff))
                                .font_weight(FontWeight::MEDIUM)
                                .child("推理设备"),
                        )
                        .child(
                            div()
                                .text_size(px(11.))
                                .text_color(rgb(0x8a8a8a))
                                .child("自动 = 有 CUDA 用 CUDA，否则 WGPU，最后 CPU"),
                        ),
                )
                .child(dev_pills),
        );
        // CUDA download shortcut: opens the toolkit page in the default browser
        perception_rows = perception_rows.child(
            div()
                .id("cuda-download")
                .flex()
                .items_center()
                .justify_center()
                .w_full()
                .py(px(6.))
                .rounded(px(8.))
                .border_1()
                .border_color(rgb(0x3d3d3d))
                .text_size(px(12.))
                .text_color(rgb(0xc9c9c9))
                .cursor_pointer()
                .hover(|s| s.bg(rgb(0x2b2b2b)))
                .on_click(cx.listener(|_this, _ev, _window, _cx| {
                    open_url("https://developer.nvidia.com/cuda-downloads");
                }))
                .child("没有 CUDA？打开下载页面 ↗"),
        );
        body = body.child(section("感知（视觉检测）", perception_rows, cx));

        body = body.child(chips(
            "拒绝进程（这些进程上的输入会被拒绝）",
            KNOWN_DENY_PROCESSES,
            &deny_processes,
            Chip::DenyProcess as fn(usize) -> Chip,
            cx,
        ));
        body = body.child(chips(
            "拒绝修饰键（含这些修饰键的组合键会被拒绝）",
            KNOWN_DENY_KEY_MODIFIERS,
            &deny_mods,
            Chip::DenyModifier as fn(usize) -> Chip,
            cx,
        ));

        // 状态检测：只读探测每项功能在这台机器上到底能不能用
        let mut probe_list = div().flex().flex_col().gap(px(5.)).w_full();
        for p in &self.health {
            let c = p.state.color();
            probe_list = probe_list.child(
                div()
                    .flex()
                    .items_start()
                    .gap(px(8.))
                    .w_full()
                    .child(
                        div()
                            .flex_none()
                            .w(px(14.))
                            .text_size(px(12.))
                            .text_color(rgb(c))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(p.state.glyph()),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(1.))
                            .min_w_0()
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .text_color(rgb(0xffffff))
                                    .child(p.label),
                            )
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .text_color(rgb(0x8a8a8a))
                                    .child(p.detail.clone()),
                            ),
                    ),
            );
        }
        let probe_body = div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .w_full()
            .child(probe_list)
            .child(
                div()
                    .id("refresh-probes")
                    .flex()
                    .items_center()
                    .justify_center()
                    .w_full()
                    .py(px(6.))
                    .rounded(px(8.))
                    .border_1()
                    .border_color(rgb(0x3d3d3d))
                    .text_size(px(12.))
                    .text_color(rgb(0xc9c9c9))
                    .cursor_pointer()
                    .hover(|s| s.bg(rgb(0x2b2b2b)))
                    .on_click(cx.listener(|this, _ev, _window, cx| this.refresh(cx)))
                    .child(if self.probing { "正在后台检测…" } else { "重新检测" }),
            );
        body = body.child(section("状态检测（只读）", probe_body, cx));

        // 固定底栏：保存状态 + 按钮
        let mut bar = div().flex().items_center().justify_between().w_full();
        bar = bar.child(
            div()
                .flex()
                .flex_col()
                .gap(px(2.))
                .child(match (&self.status, &self.error) {
                    (Some(s), _) => div()
                        .text_size(px(12.))
                        .text_color(rgb(0xffffff))
                        .child(s.to_string()),
                    (_, Some(e)) => div()
                        .text_size(px(12.))
                        .text_color(rgb(0x8a8a8a))
                        .child(format!("保存失败：{e}")),
                    _ => div()
                        .text_size(px(12.))
                        .text_color(rgb(0x525252))
                        .child("修改后点击保存"),
                }),
        );
        bar = bar.child(
            div()
                .id("save")
                .flex()
                .items_center()
                .px(px(18.))
                .py(px(8.))
                .rounded(px(10.))
                .bg(rgb(0xffffff))
                .text_color(rgb(0x000000))
                .text_size(px(12.5))
                .font_weight(FontWeight::SEMIBOLD)
                .cursor_pointer()
                .hover(|s| s.bg(rgb(0xd4d4d4)))
                .on_click(cx.listener(|this, _ev, _window, cx| this.save(cx)))
                .child("保存"),
        );
        // 三段式根布局：头部固定、主体滚动、底栏固定；确认弹窗是根布局上的
        // 绝对定位覆盖层，避免另起原生窗口。
        let modal = if let Some(plan) = &self.move_prompt {
            Some(move_dialog(plan, cx))
        } else {
            None
        };
        let mut root = div()
            .flex()
            .flex_col()
            .size_full()
            .bg(rgb(0x202020))
            .text_color(rgb(0xffffff))
            .p(px(22.))
            .gap(px(14.))
            .overflow_hidden()
            .child(header)
            .child(body)
            .child(bar);
        if let Some(modal) = modal {
            root = root.child(modal);
        }
        root
    }
}

fn section(
    title: &'static str,
    body: impl IntoElement,
    cx: &mut Context<SettingsView>,
) -> impl IntoElement {
    let _ = cx;
    div()
        .flex()
        .flex_col()
        .gap(px(8.))
        .w_full()
        .border_1()
        .border_color(rgb(0x2e2e2e))
        .rounded(px(12.))
        .p(px(16.))
        .bg(rgb(0x282828))
        .child(
            div()
                .text_size(px(11.))
                .text_color(rgb(0x737373))
                .font_weight(FontWeight::MEDIUM)
                .child(title.to_string()),
        )
        .child(body)
}

/// A compact pill-style toggle: 34x18 track, 14px knob, white = on.
fn toggle_switch(on: bool) -> impl IntoElement {
    div()
        .flex()
        .items_center()
        .justify_end()
        .w(px(34.))
        .h(px(18.))
        .rounded(px(999.))
        .p(px(2.))
        .when(on, |s| s.bg(rgb(0xffffff)).justify_end())
        .when(!on, |s| s.bg(rgb(0x3d3d3d)).justify_start())
        .child(
            div()
                .w(px(14.))
                .h(px(14.))
                .rounded(px(999.))
                .when(on, |s| s.bg(rgb(0x000000)))
                .when(!on, |s| s.bg(rgb(0x8a8a8a))),
        )
}

/// A labelled numeric row with − / value / + steppers. `step` is how much one
/// click changes the value; the display is formatted by the caller's unit.
fn number_row(
    label: &'static str,
    hint: &'static str,
    value: u64,
    step: i64,
    n: Num,
    cx: &mut Context<SettingsView>,
) -> impl IntoElement {
    div()
        .flex()
        .items_center()
        .justify_between()
        .w_full()
        .py(px(10.))
        .child(
            div()
                .flex()
                .flex_col()
                .child(
                    div()
                        .text_size(px(13.))
                        .text_color(rgb(0xffffff))
                        .font_weight(FontWeight::MEDIUM)
                        .child(label.to_string()),
                )
                .child(
                    div()
                        .text_size(px(11.))
                        .text_color(rgb(0x8a8a8a))
                        .child(hint.to_string()),
                ),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(6.))
                .child(step_button("−", format!("num-{label}-dec"), n, -step, cx))
                .child(
                    div()
                        .min_w(px(52.))
                        .text_size(px(12.5))
                        .text_color(rgb(0xffffff))
                        .child(value.to_string()),
                )
                .child(step_button("+", format!("num-{label}-inc"), n, step, cx)),
        )
}

fn step_button(
    glyph: &'static str,
    id: String,
    n: Num,
    delta: i64,
    cx: &mut Context<SettingsView>,
) -> impl IntoElement {
    div()
        .id(SharedString::from(id))
        .flex()
        .items_center()
        .justify_center()
        .w(px(24.))
        .h(px(24.))
        .rounded(px(7.))
        .border_1()
        .border_color(rgb(0x3d3d3d))
        .bg(rgb(0x2b2b2b))
        .text_size(px(13.))
        .text_color(rgb(0xffffff))
        .cursor_pointer()
        .hover(|s| s.bg(rgb(0x3a3a3a)))
        .on_click(cx.listener(move |this, _ev, _window, cx| this.step_num(n, delta, cx)))
        .child(glyph)
}

/// Effective scale of the primary monitor (1.0 at 96 DPI, 1.5 at 150%). The
/// process is DPI-unaware before gpui sets awareness, so GetDpiForSystem can
/// report 96 on a scaled display — GetDpiForMonitor with the monitor's actual
/// DPI is what we want.
fn screen_scale() -> f32 {
    use windows::Win32::Foundation::POINT;
    use windows::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTOPRIMARY,
    };
    use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
    unsafe {
        let pt = POINT { x: 0, y: 0 };
        let mon = MonitorFromPoint(pt, MONITOR_DEFAULTTOPRIMARY);
        let mut dpi_x = 96u32;
        let mut dpi_y = 96u32;
        if GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y).is_ok() && dpi_x > 0 {
            return dpi_x as f32 / 96.0;
        }
        // fall back to the monitor's own rectangle vs. the virtual screen
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(mon, &mut info).as_bool() {
            let w = (info.rcMonitor.right - info.rcMonitor.left) as f32;
            if w > 0.0 {
                return (w / 1280.0).max(1.0);
            }
        }
        1.0
    }
}

fn main() {
    Application::new().run(|cx: &mut App| {
        // Display::bounds() is already logical (divided by the monitor scale).
        // But gpui's Windows backend multiplies the requested window size by
        // scale_factor again, so to land at `target` logical px we must request
        // target / scale. The scale is read from the same display the window
        // opens on.
        let display = cx.primary_display();
        let (sw, sh) = display
            .as_ref()
            .map(|d| {
                let b = d.bounds();
                (f32::from(b.size.width), f32::from(b.size.height))
            })
            .unwrap_or((1280.0, 800.0));
        let scale = screen_scale().max(1.0);
        let w = (700f32.min(sw - 40.0).max(480.0)) / scale;
        let h = (860f32.min(sh - 130.0).max(400.0)) / scale;
        let bounds = Bounds::centered(None, size(px(w), px(h)), cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: Some(gpui::TitlebarOptions {
                title: Some(SharedString::from("CUA 设置")),
                ..Default::default()
            }),
            ..Default::default()
        };
        cx.open_window(options, |_, cx| cx.new(SettingsView::new))
            .unwrap();
        cx.activate(true);
    });
}

/// Pick the movable local data root. Same folder picker as the model setting;
/// the prompt after saving handles copying the existing tree.
fn choose_data_dir() -> Option<String> {
    choose_folder("选择本地数据目录")
}

/// Pick a local model root with the classic shell folder dialog. The settings
/// window has no text input, so a folder picker is the only way to choose an
/// arbitrary path without asking the user to edit config.json by hand.
fn choose_model_dir() -> Option<String> {
    choose_folder("选择本地模型目录")
}

/// Python installations live in a directory, so the same folder picker is
/// enough; the runtime resolver appends python.exe.
fn choose_python_dir() -> Option<String> {
    choose_folder("选择 Python 安装目录（含 python.exe）")
}

fn choose_folder(title: &str) -> Option<String> {
    use windows::core::{PCWSTR, PWSTR};
    use windows::Win32::System::Com::{CoInitializeEx, CoTaskMemFree, COINIT_APARTMENTTHREADED};
    use windows::Win32::UI::Shell::{
        SHBrowseForFolderW, SHGetPathFromIDListW, BIF_NEWDIALOGSTYLE, BIF_RETURNONLYFSDIRS,
        BROWSEINFOW,
    };
    use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;

    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let mut display = [0u16; 260];
        let title: Vec<u16> = format!("{title}\0").encode_utf16().collect();
        let bi = BROWSEINFOW {
            hwndOwner: GetForegroundWindow(),
            pszDisplayName: PWSTR(display.as_mut_ptr()),
            lpszTitle: PCWSTR(title.as_ptr()),
            ulFlags: BIF_RETURNONLYFSDIRS | BIF_NEWDIALOGSTYLE,
            ..Default::default()
        };
        let pidl = SHBrowseForFolderW(&bi);
        if pidl.is_null() {
            return None;
        }
        let mut path = [0u16; 260];
        let ok = SHGetPathFromIDListW(pidl, &mut path).as_bool();
        CoTaskMemFree(Some(pidl as *const core::ffi::c_void));
        if !ok {
            return None;
        }
        let len = path.iter().position(|&c| c == 0).unwrap_or(path.len());
        let value = String::from_utf16_lossy(&path[..len]);
        let value = value.trim().to_string();
        (!value.is_empty()).then_some(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diagnostic_child_is_bounded() {
        use std::{process::Command, time::Duration};
        let mut cmd = Command::new("cmd.exe");
        cmd.args(["/d", "/c", "echo ready"]);
        assert_eq!(probe_output(&mut cmd, Duration::from_secs(3)).unwrap(), "ready");
        let mut slow = Command::new("cmd.exe");
        slow.args(["/d", "/c", "for /L %i in (1,1,2147483647) do @rem"]);
        assert_eq!(probe_output(&mut slow, Duration::from_millis(60)).unwrap_err().kind(),
                   std::io::ErrorKind::TimedOut);
    }

    fn isolated_dir() -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("cua-settings-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    // ONE sequential test: CUA_DATA_DIR is process-global and the tests share it.
    #[test]
    fn settings_save_load_and_guards() {
        let dir = isolated_dir();
        std::env::set_var("CUA_DATA_DIR", &dir);
        std::env::set_var("CUA_CONFIG_DIR", &dir);

        // 1. absent config previews the shipped deny lists
        let s = Settings::load();
        assert_eq!(
            s.deny_processes,
            DEFAULT_DENY_PROCESSES
                .iter()
                .map(|x| x.to_string())
                .collect::<Vec<_>>()
        );
        assert_eq!(s.python_mode, PythonMode::Bundled);
        assert!(s.python_path.is_empty());

        // 2. save round-trips and preserves unknown keys
        std::fs::write(
            config_path(),
            r#"{"browser_port": 8765, "levels": {"close": "confirm"}, "deny_processes": ["cmd"]}"#,
        )
        .unwrap();
        let s = Settings {
            pointer_preview: false,
            session_start_show_viewer: true,
            session_headless: true,
            control_border: true,
            control_center_tip: true,
            control_click_interrupt: true,
            full_mode: true,
            require_shot_id_for_coords: false,
            rec_quality: 65,
            rec_fps: 5,
            browser_import_passwords: false,
            browser_port: 9001,
            browser_timeout_ms: 25_000,
            perception_layout: true,
            live_inspector: true,
            det_backend: DetBackend::Cuda,
            data_root: "D:\\cua-data".into(),
            model_dir: "D:\\cua-models".into(),
            python_mode: PythonMode::Custom,
            python_path: "D:\\Python313".into(),
            deny_processes: vec!["cmd".into(), "extra-custom".into()],
            deny_key_modifiers: vec!["win".into()],
        };
        save_settings(&s).unwrap();
        let raw = load_config();
        // an unknown key the settings app never models must survive untouched
        assert_eq!(
            raw.get("levels")
                .and_then(|x| x.get("close"))
                .and_then(|x| x.as_str()),
            Some("confirm")
        );
        assert_eq!(
            raw.get("pointer_preview").and_then(|x| x.as_bool()),
            Some(false)
        );
        assert_eq!(
            raw.get("session_headless").and_then(|x| x.as_bool()),
            Some(true)
        );
        assert_eq!(
            raw.get("control_border").and_then(|x| x.as_bool()),
            Some(true)
        );
        assert_eq!(
            raw.get("control_center_tip").and_then(|x| x.as_bool()),
            Some(true)
        );
        assert_eq!(
            raw.get("control_click_interrupt").and_then(|x| x.as_bool()),
            Some(true)
        );
        assert_eq!(raw.get("rec_quality").and_then(|x| x.as_u64()), Some(65));
        assert_eq!(raw.get("rec_fps").and_then(|x| x.as_u64()), Some(5));
        // browser_port must survive as the user set it, not be overwritten by
        // the round-trip (the fixture starts with 8765).
        assert_eq!(raw.get("browser_port").and_then(|x| x.as_u64()), Some(9001));
        assert_eq!(
            raw.get("browser_import_passwords")
                .and_then(|x| x.as_bool()),
            Some(false)
        );
        assert_eq!(
            raw.get("perception_layout").and_then(|x| x.as_bool()),
            Some(true)
        );
        assert_eq!(
            raw.get("live_inspector").and_then(|x| x.as_bool()),
            Some(true)
        );
        assert_eq!(
            raw.get("det_backend").and_then(|x| x.as_str()),
            Some("cuda")
        );
        assert_eq!(
            raw.get("data_root").and_then(|x| x.as_str()),
            Some("D:\\cua-data")
        );
        assert_eq!(
            raw.get("model_dir").and_then(|x| x.as_str()),
            Some("D:\\cua-models")
        );
        assert_eq!(
            raw.get("python_mode").and_then(|x| x.as_str()),
            Some("custom")
        );
        assert_eq!(
            raw.get("python_path").and_then(|x| x.as_str()),
            Some("D:\\Python313")
        );
        let reloaded = Settings::load();
        assert!(!reloaded.pointer_preview);
        assert!(reloaded.session_start_show_viewer);
        assert!(reloaded.session_headless);
        assert!(reloaded.control_border);
        assert!(reloaded.control_center_tip);
        assert!(reloaded.control_click_interrupt);
        assert!(!reloaded.require_shot_id_for_coords);
        assert_eq!(reloaded.rec_quality, 65);
        assert_eq!(reloaded.rec_fps, 5);
        assert_eq!(reloaded.data_root, "D:\\cua-data");
        assert_eq!(reloaded.model_dir, "D:\\cua-models");
        assert_eq!(reloaded.python_mode, PythonMode::Custom);
        assert_eq!(reloaded.python_path, "D:\\Python313");
        assert_eq!(
            reloaded.deny_processes,
            vec!["cmd".to_string(), "extra-custom".to_string()]
        );

        // 3. a malformed config is never overwritten
        std::fs::write(config_path(), b"not json at all {").unwrap();
        let err = save_settings(&s).unwrap_err();
        assert!(err.contains("拒绝覆盖"));
        assert_eq!(std::fs::read(config_path()).unwrap(), b"not json at all {");

        std::env::remove_var("CUA_DATA_DIR");
        std::env::remove_var("CUA_CONFIG_DIR");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
