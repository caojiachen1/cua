// main.rs — cua: Windows computer-use CLI.
// A command surface for observing and operating Windows apps, with safety
// gates, action receipts, background capture, and a hidden-desktop executor.
mod rfb;
mod action;
mod actions;
mod activity;
mod handle;
mod admission;
mod advise;
mod consent;
mod finder;
mod held;
mod job;
mod watch;
mod agent;
mod aliases;
mod apprisk;
mod background;
mod capabilities;
mod composite;
mod bench;
mod browser;
mod clipboard;
mod control;
mod control_overlay;
mod cli_host;
mod idempotency;
mod inspector;
mod control_tip;
mod doctor;
mod effect;
mod capture;
mod capture_helper;
mod capture_wgc;
mod edge;
mod exec_worker;
mod form;
mod guard;
mod host;
mod input;
mod lease;
mod locator;
mod mcp;
mod msaa;
mod ocr;
mod perception;
mod perm;
mod plan;
mod pointer;
mod policy;
mod process;
mod volume;
mod python_cell;
mod python_runtime;
mod rec;
mod sandbox;
mod schema;
mod selfupdate;
mod session;
mod shot_index;
mod skills;
mod spawn;
mod startapps;
mod stream;
mod surface;
mod traj;
mod uia;
mod user_watch;
mod util;
mod verify;
mod win;
mod wgc_shared;

use anyhow::{anyhow, bail, Context, Result};
use base64::Engine as _;
use clap::{Parser, Subcommand};
use serde_json::{json, Value};

use action::{ActionOutcome, ActionRefusal, ActionReport, ActionRequest, Delivery, InputMode};
use util::{Receipt, SafetyConfig};
use win::{resolve_window, WinInfo};

#[derive(Subcommand)]
enum PerceptionModelsOp {
    /// Verify pinned model sizes and optional SHA-256 hashes.
    Verify {
        #[arg(long, help = "read every file and verify its SHA-256 (slow)")]
        deep: bool,
    },
    /// Download the runtime assets from the project's ModelScope repo.
    Install {
        #[arg(long, help = "accept the model licenses before downloading")]
        accept_license: bool,
        #[arg(long, help = "re-download even when a valid local file exists")]
        force: bool,
        #[arg(
            long,
            value_delimiter = ',',
            help = "asset groups: core (OCR+detector+caption), reference (EasyOCR), all (default)"
        )]
        groups: Vec<String>,
    },
}

#[derive(Subcommand)]
enum PerceptionOp {
    /// Verify the pinned OmniParser/OCR model assets.
    Models {
        #[command(subcommand)]
        op: PerceptionModelsOp,
    },
    /// Resident inference service: keep OCR/detector/caption loaded between calls.
    Serve {
        #[arg(long, help = "ask the running service to exit")]
        stop: bool,
        #[arg(long, default_value_t = 30, help = "exit after N idle minutes")]
        idle_minutes: u64,
        #[arg(long, help = "no startup banner (used when auto-spawned)")]
        quiet: bool,
    },
    /// Click an element selected from an immutable observation (UIA pattern
    /// first; visual elements use a fresh-frame + hit-test guarded real click,
    /// or message-level input with --background).
    ClickElement {
        #[arg(long)]
        observation_id: String,
        #[arg(long)]
        element_id: String,
        #[arg(long, help = "message-level input: no focus change, no hit test (works on occluded windows)")]
        background: bool,
        #[arg(long)]
        right: bool,
    },
    /// Parse an image or window screenshot and write an annotated PNG plus JSON.
    Visualize {
        #[arg(long, help = "input image path")]
        image: Option<String>,
        #[arg(long, help = "capture this window first")]
        window: Option<String>,
        #[arg(long, help = "render the elements of a stored observation instead of re-parsing")]
        observation_id: Option<String>,
        #[arg(long, help = "output PNG (default: <input>-perception.png or data dir)")]
        out: Option<String>,
        #[arg(long, value_enum, default_value_t = perception::types::Detail::Full)]
        detail: perception::types::Detail,
        #[arg(long, value_enum, default_value_t = perception::types::OcrProfile::PaddleOcr)]
        ocr_profile: perception::types::OcrProfile,
    },
    /// Find OCR/UIA elements by text in an immutable observation.
    MatchText {
        #[arg(long)]
        observation_id: String,
        #[arg(long, conflicts_with = "regex", allow_hyphen_values = true)]
        contains: Option<String>,
        #[arg(long, conflicts_with = "contains", allow_hyphen_values = true)]
        regex: Option<String>,
        #[arg(long, default_value_t = false)]
        case_sensitive: bool,
        #[arg(long, default_value_t = 50)]
        max: usize,
        /// Image-pixel region x,y,w,h; only match centers inside it
        #[arg(long, allow_hyphen_values = true)]
        region: Option<String>,
        /// Drop matches below this confidence/score
        #[arg(long, default_value_t = 0.0)]
        min_confidence: f32,
        /// Return every match instead of stopping at --max
        #[arg(long)]
        all: bool,
        /// Write scored candidates and parameters to this directory
        #[arg(long)]
        debug: Option<String>,
    },
    /// Run pure-Rust template matching over an observation screenshot.
    MatchTemplate {
        #[arg(long)]
        observation_id: String,
        #[arg(long)]
        template: String,
        #[arg(long, default_value_t = 0.90)]
        threshold: f32,
        #[arg(long, default_value = "1.0")]
        scales: String,
        #[arg(long, default_value_t = 8)]
        max_matches: usize,
    },
    /// Explicitly authorized continuous template watch (never a background spy).
    WatchTemplate {
        #[arg(long)]
        window: String,
        #[arg(long)]
        template: String,
        #[arg(long, default_value_t = 0.90)]
        threshold: f32,
        #[arg(long, default_value_t = 2)]
        confirm_frames: usize,
        #[arg(long, default_value_t = 5000)]
        timeout_ms: u64,
        #[arg(long, default_value_t = 120)]
        interval_ms: u64,
        /// Image-pixel region x,y,w,h to search inside
        #[arg(long, allow_hyphen_values = true)]
        region: Option<String>,
        /// Append per-frame scores to <dir>/watch-debug.jsonl
        #[arg(long)]
        debug: Option<String>,
    },
}

#[derive(clap::Subcommand, Debug)]
enum ProcessOp {
    /// List running processes (optional name/path substring filter)
    List {
        #[arg(long)]
        filter: Option<String>,
    },
    /// Terminate one process; requires --confirm
    Kill {
        #[arg(long)]
        pid: u32,
        #[arg(long)]
        confirm: bool,
    },
}

#[derive(Parser)]
#[command(
    name = "cua",
    version,
    about = "Windows computer-use CLI",
    after_help = "Core loop: check, apps, state, click, type, key, set-value, wait, shot, python, daemon.\nAdvanced commands stay available; use --brief for compact agent JSON (full JSON without it)."
)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
    /// Compact agent-facing JSON: omit audit, empty and duplicate fields.
    /// Full output remains the default; CUA_BRIEF=1 enables the same view
    /// without the flag.
    #[arg(long, global = true)]
    brief: bool,
    /// Resolve every --index against this immutable observation id instead of
    /// the latest observation. A wrong id fails the action; it never silently
    /// re-observes.
    #[arg(long, global = true, value_name = "ID")]
    observation_id: Option<String>,
    /// Refuse a mutating action before delivery when the target window's tree
    /// revision (state's `revision`/`sig`) no longer matches.
    #[arg(long, global = true, value_name = "REV")]
    revision: Option<String>,
    /// Act-time target guard: off | shadow (count only) | guard (refuse) | on (guard + pixel check)
    #[arg(long, global = true, value_name = "MODE")]
    guard: Option<String>,
    /// Do not start or query the desktop input observer. A driver that cannot
    /// afford the helper (or wants a strictly self-contained process) sets this
    /// instead of exporting CUA_ACTIVITY=0.
    #[arg(long, global = true)]
    no_activity: bool,
    /// After a dispatched input, capture the target window again and report
    /// `effect: verified | suspected_noop` from the pixel difference. Costs one
    /// extra capture per action; off by default.
    #[arg(long, global = true)]
    verify_effect: bool,
}

#[derive(clap::ValueEnum, Clone, Copy, Debug)]
enum PolicyMode {
    /// Deny list enforced (default)
    Standard,
    /// Every application is allowed; the deny list is not enforced
    Full,
}

impl PolicyMode {
    fn as_str(self) -> &'static str {
        match self {
            PolicyMode::Standard => "standard",
            PolicyMode::Full => "full",
        }
    }
}

#[derive(Subcommand)]
enum TrajOp {
    /// Start recording every JSON output as an ordered step
    Start {
        /// trajectory name (default: run-<unix seconds>)
        #[arg(long)]
        name: String,
        /// explicit directory (default: <data root>/trajectories/<name>)
        #[arg(long)]
        dir: Option<String>,
        /// substring to replace with [redacted] in every step (repeatable)
        #[arg(long, value_delimiter = ',')]
        redact: Vec<String>,
        /// copy referenced screenshots next to each step
        #[arg(long, default_value_t = true)]
        shots: bool,
    },
    /// Stop recording and report the step count
    Stop,
    /// Show the active trajectory
    Status,
    /// Export a recorded trajectory as ATIF JSON or JSONL
    Export {
        /// trajectory name under <data root>/trajectories
        #[arg(long)]
        name: Option<String>,
        /// explicit trajectory directory
        #[arg(long)]
        dir: Option<String>,
        /// atif | jsonl
        #[arg(long, default_value = "atif")]
        format: String,
        /// write to this file instead of printing
        #[arg(long)]
        out: Option<String>,
    },
    /// Render an HTML run report from a recorded trajectory
    Report {
        #[arg(long)]
        name: Option<String>,
        #[arg(long)]
        dir: Option<String>,
        #[arg(long)]
        out: String,
    },
    /// Turn a recorded trajectory into a reusable SKILL.md draft
    Skill {
        #[arg(long)]
        name: Option<String>,
        #[arg(long)]
        dir: Option<String>,
        #[arg(long)]
        out: String,
    },
}

#[derive(Subcommand)]
enum BenchOp {
    /// List bench tasks under a directory (default: tests/bench)
    List {
        #[arg(long, default_value = "tests/bench")]
        dir: String,
    },
    /// Run a task's setup/oracle/evaluate and write summary.json
    Run {
        /// task directory (contains task.json or setup/oracle/evaluate.ps1)
        task: String,
        #[arg(long)]
        variant: Option<usize>,
        #[arg(long, default_value_t = 1)]
        attempts: u32,
        /// run the oracle before evaluating (default on; --no-oracle prepares only)
        #[arg(long, default_value_t = true, action = clap::ArgAction::Set)]
        oracle: bool,
        #[arg(long, default_value_t = 120000)]
        timeout_ms: u64,
    },
}

#[derive(Subcommand)]
pub(crate) enum SessionOp {
    /// One-time administrator setup: enable Windows Child Sessions.
    /// Sign out of Windows and sign back in afterwards.
    Setup {
        /// Also turn on the Remote Desktop host (security-relevant; explicit opt-in).
        #[arg(long)]
        enable_rdp: bool,
    },
    /// Start a child session (same user, files and account).
    Start {
        /// Show the read-only viewer (default: 无感后台，观察窗隐藏).
        #[arg(long)]
        view: bool,
        /// Kept for compatibility; the viewer is hidden by default now.
        #[arg(long)]
        hide: bool,
        /// Open the viewer with keyboard/mouse enabled (no read-only mask).
        #[arg(long)]
        interactive: bool,
        /// Keep the current user's startup apps enabled in the child session.
        #[arg(long)]
        keep_startup: bool,
        /// 无头模式：启动后自动关闭路由开关——远程软件接管主会话，
        /// 子会话任务继续跑但无画面（OS 限制）。默认关闭（老样子）。
        #[arg(long)]
        headless: bool,
        /// 不画 agent 光标（观察窗里看不到指针滑行和点击涟漪）
        #[arg(long)]
        no_cursor: bool,
        #[arg(long)]
        width: Option<u32>,
        #[arg(long)]
        height: Option<u32>,
    },
    /// Save the Windows password used for child-session automatic logon.
    /// Stored in Windows Credential Manager, never in cua state or logs.
    Login,
    /// Delete the saved child-session password.
    Logout,
    /// Stop the child session and sign it out (closes its apps).
    Stop,
    /// Remove stale child-session state after an unreachable host (requires --confirm)
    Cleanup {
        #[arg(long)]
        confirm: bool,
    },
    /// Show host/session/agent/viewer state.
    Status,
    /// Close visible child-session dialogs/popups (requires --confirm)
    DismissPopups {
        #[arg(long)]
        confirm: bool,
    },
    /// CuaEdge browser (independent profile): one-time sign-in in the main session,
    /// status, or delete. Not available inside the child session.
    Edge {
        /// Open the CuaEdge profile in the main session for a one-time sign-in;
        /// waits until every Edge process using it has exited
        #[arg(long)]
        sign_in: bool,
        /// Show Edge path, profile, lockfile and holder processes
        #[arg(long)]
        status: bool,
        /// Delete the CuaEdge profile (requires --confirm; must not be in use)
        #[arg(long)]
        delete_profile: bool,
        /// Required with --delete-profile
        #[arg(long)]
        confirm: bool,
        /// Extra URL tabs to open next to the sign-in instructions (max 8)
        #[arg(value_name = "URL")]
        urls: Vec<String>,
        /// Timeout for --sign-in in minutes
        #[arg(long, default_value_t = 30)]
        timeout_min: u64,
        /// Browser for the independent profile: auto (default), edge or chrome
        #[arg(long, value_enum)]
        browser: Option<edge::BrowserPref>,
        /// Allow a brand-new profile to import the main browser's passwords/history (default)
        #[arg(long = "import-passwords", conflicts_with = "no_import_passwords")]
        import_passwords: bool,
        /// Do not keep what the browser imports into a brand-new profile
        #[arg(long = "no-import-passwords")]
        no_import_passwords: bool,
    },
    /// Show the read-only viewer (mask + Take over button).
    View {
        #[arg(long, help = "show with keyboard/mouse enabled (no mask)")]
        interactive: bool,
    },
    /// Hide the viewer; the child session keeps running.
    Hide,
    /// Give the user keyboard/mouse control (hides the mask).
    Takeover,
    /// Return to read-only observation (shows the mask).
    Release,
}

/// `cua preview <op>`
#[derive(clap::Subcommand, Debug)]
enum PreviewOp {
    Serve,
    Stop,
}

#[derive(Subcommand)]
enum SkillOp {
    /// Write cua + cua-browser SKILL.md into the default agent skill roots
    Sync {
        #[arg(long, help = "report what would change without writing")]
        dry_run: bool,
        #[arg(long, help = "extra/override skill root (repeatable; disables the default roots)")]
        root: Vec<String>,
    },
    /// Show installed skill versions and drift against this core
    Status,
}

#[derive(Subcommand)]
enum LocatorOp {
    /// Save the element at --index from the latest state as a stable locator
    Save {
        #[arg(long)]
        window: String,
        #[arg(long)]
        index: usize,
        #[arg(long)]
        name: String,
    },
    /// List saved locators
    List,
    /// Resolve a saved locator and print its live window/element rect
    #[command(visible_alias = "resolve")]
    Show {
        name: String,
    },
    /// Delete a saved locator
    Delete {
        name: String,
    },
    /// Click a saved locator through UIA (background via message-level if asked)
    Click {
        name: String,
        #[arg(long)]
        double: bool,
        #[arg(long)]
        right: bool,
        #[arg(long)]
        middle: bool,
        #[arg(long)]
        background: bool,
    },
    /// Set a saved locator's value through UIA
    SetValue {
        name: String,
        #[arg(long, default_value = "")]
        value: String,
        #[arg(long)]
        clear: bool,
    },
    /// Read a saved locator's current value
    GetValue {
        name: String,
    },
    /// Toggle a saved locator; --on/--off is idempotent
    Toggle {
        name: String,
        #[arg(long, conflicts_with = "off")]
        on: bool,
        #[arg(long, conflicts_with = "on")]
        off: bool,
    },
    /// Select a saved list/tab/tree item
    Select {
        name: String,
    },
    /// Expand (or --collapse) a saved expander
    Expand {
        name: String,
        #[arg(long)]
        collapse: bool,
    },
}

#[derive(Subcommand)]
enum ConsentOp {
    /// Show the consent mode and the recorded applications
    Status,
    /// off | shadow | enforce
    Mode { mode: String },
    /// Approve an application for automation
    Allow { selector: String },
    /// Block an application
    Deny { selector: String },
    /// Remove an application decision
    Revoke { selector: String },
    /// List recorded applications
    List,
}

#[derive(Subcommand)]
enum HeldOp {
    /// Show inputs a previous cua process pressed and never released
    Status,
    /// Release every ledger entry now
    Release,
}
#[derive(Subcommand)]
enum Cmd {
    /// Save and resolve stable desktop element locators
    Locator {
        #[command(subcommand)]
        op: LocatorOp,
    },
    /// Per-application automation consent: mode, allow/deny/revoke
    Consent {
        #[command(subcommand)]
        op: Option<ConsentOp>,
    },
    /// Inspect or release inputs a crashed cua process left pressed
    Held {
        #[command(subcommand)]
        op: Option<HeldOp>,
    },    /// Install/sync the bundled SKILL.md into local agent runtimes
    Skill {
        #[command(subcommand)]
        op: SkillOp,
    },
    /// One-shot health report: daemon, host, browser, UIA, capture, skills
    Doctor {
        /// Canonical check list only (schema cua-doctor-json-v1)
        #[arg(long)]
        json: bool,
    },
    /// Capability registry: what this build can do now, with remedies
    Capabilities,
    /// MCP stdio server for agent clients; `--config` prints a snippet, `--install` writes one, `--verify` checks it
    Mcp {
        /// print a client configuration snippet instead of serving
        #[arg(long)]
        config: bool,
        /// write the client configuration file (backs up an existing file)
        #[arg(long)]
        install: bool,
        /// validate the configured entry and run an MCP initialize/tools-list handshake (no actions)
        #[arg(long)]
        verify: bool,
        /// override the config path (for tests or non-standard installs)
        #[arg(long)]
        path: Option<String>,
        #[arg(long, default_value = "desktop")]
        client: String,
    },
    /// Typed state verification: poll window/element predicates until true
    Verify {
        #[arg(long)]
        window: String,
        /// predicate JSON, or @file
        #[arg(long)]
        json: String,
        #[arg(long, default_value_t = 10000)]
        timeout_ms: u64,
        #[arg(long, default_value_t = 200)]
        interval_ms: u64,
    },
    /// Wait until the window's UIA tree stops changing (idle revision)
    Settle {
        #[arg(long)]
        window: String,
        #[arg(long, default_value_t = 150)]
        idle_ms: u64,
        #[arg(long, default_value_t = 5000)]
        timeout_ms: u64,
        #[arg(long, help = "only hash this region: x,y,w,h", allow_hyphen_values = true)]
        rect: Option<String>,
    },
    /// Per-step trajectory recording (JSON outputs + screenshots)
    Traj {
        #[command(subcommand)]
        op: TrajOp,
    },
    /// Task-level benchmark harness (setup/oracle/evaluate + reward/pass@k)
    Bench {
        #[command(subcommand)]
        op: BenchOp,
    },
    /// Emit JSON Schemas for receipts, observations, verify and the MCP catalog
    Schema {
        /// write one file per schema into this directory
        #[arg(long)]
        out: Option<String>,
        /// compare the directory against this binary's schemas and exit 1 on drift
        #[arg(long)]
        check: bool,
    },
    /// Serve a watch-only MJPEG stream of one window in a browser
    Stream {
        #[arg(long)]
        window: String,
        #[arg(long, default_value = "127.0.0.1")]
        bind: String,
        #[arg(long, default_value_t = 8766)]
        port: u16,
        #[arg(long, default_value_t = 10)]
        fps: u32,
        #[arg(long, default_value_t = 75)]
        quality: u8,
        /// required when --bind is not loopback
        #[arg(long, default_value = "")]
        token: String,
    },
    /// Plan which form field each value belongs to (local scorer; no typing)
    FormPlan {
        #[arg(long)]
        window: String,
        /// JSON object of facts, or @file
        #[arg(long)]
        values: String,
        #[arg(long, default_value_t = 0.45)]
        min_score: f64,
        #[arg(long, default_value_t = 20)]
        depth: usize,
    },
    /// Verify a release archive and replace the installed binaries
    SelfUpdate {
        /// manifest JSON (local path or HTTPS): {version,url,sha256}
        #[arg(long)]
        manifest: Option<String>,
        /// local release zip (requires --sha256)
        #[arg(long, conflicts_with = "manifest")]
        zip: Option<String>,
        #[arg(long)]
        sha256: Option<String>,
        /// actually stop the daemon and replace files
        #[arg(long)]
        yes: bool,
        /// start the resident executor again after replacing
        #[arg(long)]
        restart: bool,
    },
    /// Health and permission probe.
    Check,
    /// Explain automation permissions: target/foreground/self integrity, elevation, UIAccess
    Perm {
        /// window selector (defaults to the foreground window)
        #[arg(long, conflicts_with = "pid")]
        window: Option<String>,
        /// explicit process id instead of a window
        #[arg(long)]
        pid: Option<u32>,
    },
    /// Show or switch the automation policy mode
    Mode {
        /// omit to print the current mode
        #[arg(value_enum)]
        mode: Option<PolicyMode>,
        /// required to switch to full
        #[arg(long)]
        confirm: bool,
    },
    /// List top-level windows and apps.
    Apps {
        #[arg(long)]
        all: bool,
        #[arg(long, help = "list Start-menu launchable apps (name + AUMID) instead of windows")]
        launchable: bool,
    },
    /// Mint or reuse a persistent app handle (selector defaults to the foreground window)
    #[command(name = "get")]
    Get {
        /// window selector: title, pid:, path:, class:, handle:, or omitted for the foreground
        #[arg(long)]
        window: Option<String>,
    },
    /// Mint or reuse a persistent window handle from one selector
    #[command(name = "window")]
    Window {
        /// window selector: title, pid:, path:, class:, handle:, or omitted for the foreground
        #[arg(long)]
        window: Option<String>,
    },
    /// List windows for a persistent app handle
    #[command(name = "windows")]
    Windows {
        /// app handle returned by `cua app get`
        #[arg(long)]
        app: String,
    },
    /// List, release, or clear persistent app/window handles in the host
    #[command(name = "handles")]
    Handles {
        /// release one app-… or win-… handle
        #[arg(long)]
        release: Option<String>,
        /// drop every handle (does not touch windows or processes)
        #[arg(long, conflicts_with = "release")]
        clear: bool,
    },
    /// Composite view of every visible window for one app (one PNG + view_id)
    #[command(name = "app-view")]
    AppView {
        /// process:name, path:exe, pid:N, or a process/title substring
        #[arg(long)]
        app: String,
        #[arg(long, default_value_t = 4)]
        max_windows: usize,
        #[arg(long)]
        include_minimized: bool,
        #[arg(long)]
        out: Option<String>,
    },
    /// Process inventory and explicitly confirmed kill
    Process {
        #[command(subcommand)]
        op: ProcessOp,
    },
    /// Default playback volume: status, set 0..100, mute/unmute
    Volume {
        #[arg(long)]
        level: Option<f32>,
        #[arg(long, conflicts_with = "unmute")]
        mute: bool,
        #[arg(long, conflicts_with = "mute")]
        unmute: bool,
    },
    /// App alias registry (user aliases + built-in Start-menu names)
    Aliases,
    /// Persistent input delivery default (auto|background); explicit flags still win
    Policy {
        #[arg(long, value_name = "MODE")]
        input: Option<String>,
    },
    /// Window state: UIA tree + screenshot + state_id.
    State {
        #[arg(long)]
        window: String,
        #[arg(long, default_value_t = 12)]
        depth: usize,
        /// maximum nodes to walk on the v1 UIA path (1..10000; stops with truncated=true)
        #[arg(long, default_value_t = 2000)]
        max_nodes: usize,
        #[arg(long)]
        no_shot: bool,
        #[arg(long)]
        out: Option<String>,
        #[arg(long, help = "diff against the previous state of this window")]
        diff: bool,
        #[arg(long, help = "revision from an earlier state: a matching tree returns status=no_change instead of nodes")]
        since: Option<String>,
        #[arg(long, help = "redact text values")]
        redact: bool,
        #[arg(long, help = "also list supported UIA patterns per element (slower)")]
        patterns: bool,
        #[arg(long, help = "walk the raw view instead of the control view: includes IsControlElement=false nodes the control view hides (decorative panes, MSAA-bridged legacy content)")]
        raw: bool,
        #[arg(long, value_enum, help = "perception: auto|uia|vision|hybrid (emits cua-observation-v2)")]
        perception: Option<perception::types::Mode>,
        #[arg(long, value_enum, help = "fast|balanced|full; fast returns OCR+detector before captions")]
        detail: Option<perception::types::Detail>,
        #[arg(long, value_enum, help = "OCR profile (default paddleocr)")]
        ocr_profile: Option<perception::types::OcrProfile>,
        #[arg(long, help = "total perception deadline in milliseconds")]
        deadline_ms: Option<u64>,
        #[arg(long, help = "emit an immutable fast snapshot, then a final caption revision")]
        stream: bool,
    },
    /// Native MSAA/oleacc tree for legacy controls (diagnostic second tree)
    Msaa {
        #[arg(long)]
        window: String,
    },
    /// Screenshot a window (works for background/occluded) or the screen
    Shot {
        #[arg(long)]
        window: Option<String>,
        #[arg(long, conflicts_with = "window")]
        screen: bool,
        /// Image-pixel crop x,y,w,h (after capture; no coordinate guard for the crop)
        #[arg(long, allow_hyphen_values = true)]
        region: Option<String>,
        /// Downscale so the long edge is at most this many pixels (0 keeps native)
        #[arg(long, default_value_t = 0)]
        max_size: u32,
        /// Downscale so the image has at most this many pixels (0 = no cap)
        #[arg(long, default_value_t = 0)]
        max_pixels: u32,
        /// Save JPEG instead of PNG (also inferred from a .jpg/.jpeg --out)
        #[arg(long)]
        jpeg: bool,
        #[arg(long, default_value_t = 85)]
        quality: u8,
        #[arg(long)]
        out: String,
        /// Also return the encoded image in JSON (`image_b64`, `encoding:"base64"`)
        #[arg(long)]
        b64: bool,
    },
    /// Resolve a text query to element indices and coordinates.
    Grounding {
        #[arg(long)]
        window: String,
        #[arg(long, allow_hyphen_values = true)]
        query: String,
    },
    /// Find elements and print one compact line each (token-lean locator)
    Find {
        #[arg(long)]
        window: String,
        /// case-insensitive substring of the accessible name
        #[arg(long, allow_hyphen_values = true)]
        name: Option<String>,
        /// control type or alias: button, edit, menu item, listitem, pane, ...
        #[arg(long, allow_hyphen_values = true)]
        role: Option<String>,
        #[arg(long, allow_hyphen_values = true)]
        aid: Option<String>,
        #[arg(long, allow_hyphen_values = true)]
        class: Option<String>,
        /// case-insensitive substring of the name or the value
        #[arg(long, allow_hyphen_values = true)]
        text: Option<String>,
        /// only control types an agent can act on
        #[arg(long)]
        interactive: bool,
        /// keep unnamed Pane/Group/Custom nodes
        #[arg(long)]
        all: bool,
        /// include offscreen elements
        #[arg(long)]
        offscreen: bool,
        #[arg(long, default_value_t = crate::finder::DEFAULT_LIMIT)]
        limit: usize,
        #[arg(long, default_value_t = 24)]
        depth: usize,
    },
    /// Locate text on screen by OCR and optionally click its center.
    ///
    /// The fallback for targets that expose no UIA text: Chromium/Electron
    /// windows answer `find` with a single Document node, but the label the
    /// agent wants to target ("和 Codex 一起工作") is on screen and OCR can name
    /// it. Publishing the hit's rect means the follow-up click needs no
    /// hardcoded pixels.
    FindText {
        #[arg(long)]
        window: String,
        /// case-insensitive substring of the on-screen text
        #[arg(long, allow_hyphen_values = true)]
        query: String,
        /// which match to use when several lines contain the query (0-based)
        #[arg(long, default_value_t = 0)]
        nth: usize,
        /// click the match's center after resolving it
        #[arg(long)]
        click: bool,
        #[arg(long)]
        double: bool,
        #[arg(long)]
        record: Option<String>,
    },
    /// Classify a window and print the plan for driving it
    Advise {
        #[arg(long)]
        window: String,
    },
    /// Which UIA element sits at a screen coordinate (ElementFromPoint refined to
    /// the innermost control on control+raw views; passive — no pointer/focus change)
    ElementAt {
        #[arg(long, allow_hyphen_values = true)]
        x: i32,
        #[arg(long, allow_hyphen_values = true)]
        y: i32,
    },
    /// Current pointer position and window under it
    Cursor,
    /// Local Windows OCR over a window, the screen, or an image file
    Ocr {
        #[arg(long, conflicts_with_all = ["screen", "file"])]
        window: Option<String>,
        #[arg(long, conflicts_with = "file")]
        screen: bool,
        #[arg(long, conflicts_with_all = ["window", "screen"])]
        file: Option<String>,
        #[arg(long, default_value_t = 200)]
        max_lines: usize,
        /// Only lines matching this regex
        #[arg(long, allow_hyphen_values = true)]
        regex: Option<String>,
        /// OCR backend: windows (fast, no confidence) or ppocr (PP-OCRv4, confidence available)
        #[arg(long, default_value = "windows")]
        backend: String,
        /// Drop lines below this confidence (Windows OCR reports no confidence,
        /// so lines are kept and the field stays null)
        #[arg(long, default_value_t = 0.0)]
        min_confidence: f32,
    },
    /// Perception utilities: PaddleOCR (ORT), icon detection, captions, text/template lookup
    Perception {
        #[command(subcommand)]
        op: PerceptionOp,
    },
    /// Move the pointer to an element or coordinate (hover; no click)
    Hover {
        #[arg(long)]
        window: Option<String>,
        #[arg(long)]
        index: Option<usize>,
        #[arg(long, allow_hyphen_values = true)]
        x: Option<i32>,
        #[arg(long, allow_hyphen_values = true)]
        y: Option<i32>,
        #[arg(long, help = "state_id from the last state or screenshot")]
        shot_id: Option<String>,
        #[arg(long, help = "deliver WM_MOUSEMOVE via window messages instead of moving the real pointer")]
        background: bool,
        #[arg(long)]
        record: Option<String>,
    },
    /// Click an element by accessibility index or screen coordinates.
    Click {
        #[arg(long)]
        window: Option<String>,
        #[arg(long)]
        index: Option<usize>,
        #[arg(long, help = "click a saved locator by name instead of a live index")]
        locator: Option<String>,
        #[arg(long, allow_hyphen_values = true)]
        x: Option<i32>,
        #[arg(long, allow_hyphen_values = true)]
        y: Option<i32>,
        #[arg(long, help = "x as 0-1000 relative to the target window (requires --window)")]
        x_pct: Option<i32>,
        #[arg(long, help = "y as 0-1000 relative to the target window (requires --window)")]
        y_pct: Option<i32>,
        #[arg(long, help = "state_id from the last state or screenshot")]
        shot_id: Option<String>,
        #[arg(long)]
        right: bool,
        #[arg(long)]
        middle: bool,
        #[arg(long)]
        x1: bool,
        #[arg(long)]
        x2: bool,
        #[arg(long)]
        double: bool,
        #[arg(long, default_value = "auto")]
        strategy: String,
        #[arg(long, help = "deliver via window messages instead of real input (no focus change)")]
        background: bool,
        #[arg(long, help = "auto|background|foreground; background never moves focus/cursor and refuses with background_unavailable when no safe route exists")]
        delivery: Option<String>,
        #[arg(long, help = "consume the shot_id after a successful coordinate action (one-use capture)")]
        consume_shot: bool,
        #[arg(long)]
        record: Option<String>,
        #[arg(long)]
        sandbox: bool,
    },
    /// Type text into the focused (or given) window via SendInput unicode
    Type {
        #[arg(long, allow_hyphen_values = true)]
        text: String,
        #[arg(long)]
        window: Option<String>,
        #[arg(long, help = "with --background: deliver WM_CHAR to this element's field (multi-edit windows)")]
        index: Option<usize>,
        /// Delay between characters in foreground SendInput (ms); 0 disables pacing
        #[arg(long, default_value_t = 2, value_name = "MS")]
        interval_ms: u64,
        #[arg(long, help = "deliver via window messages instead of real input (no focus change)")]
        background: bool,
        #[arg(long, help = "select all and overwrite instead of appending at the caret (foreground only)")]
        replace: bool,
        #[arg(long, help = "press Enter after typing (foreground only)")]
        submit: bool,
        #[arg(long, help = "paste via clipboard + Ctrl+V instead of per-character input (foreground only; the previous clipboard is restored)")]
        paste: bool,
        #[arg(long, help = "after --paste, read the focused control back through UIA and fail on mismatch; never submits when verification fails")]
        verify: bool,
        #[arg(long, help = "with --paste: leave the text on the clipboard instead of restoring the previous one (old behavior; skips the privacy transaction)")]
        no_clipboard_restore: bool,
        #[arg(long)]
        record: Option<String>,
        #[arg(long)]
        sandbox: bool,
    },
    /// Press a key combo, e.g. "ctrl+s" (Win key refused by policy)
    Key {
        #[arg(long, visible_alias = "key")]
        keys: String,
        #[arg(long)]
        window: Option<String>,
        #[arg(long)]
        confirm: bool,
        #[arg(long, help = "deliver via window messages instead of real input (no focus change)")]
        background: bool,
        #[arg(long, help = "send a bare printable key as a physical keystroke instead of text (for targets that read keycode, e.g. games)")]
        raw: bool,
        #[arg(long)]
        record: Option<String>,
        #[arg(long)]
        sandbox: bool,
    },
    /// Scroll (wheel notches)
    Scroll {
        #[arg(long, default_value_t = 0, allow_hyphen_values = true)]
        dx: i32,
        #[arg(long, default_value_t = 0, allow_hyphen_values = true)]
        dy: i32,
        #[arg(long, allow_hyphen_values = true)]
        x: Option<i32>,
        #[arg(long, allow_hyphen_values = true)]
        y: Option<i32>,
        #[arg(long)]
        window: Option<String>,
        #[arg(long)]
        shot_id: Option<String>,
        #[arg(long, help = "deliver WM_MOUSEWHEEL via window messages instead of real input (no focus change)")]
        background: bool,
        #[arg(long)]
        record: Option<String>,
        #[arg(long)]
        sandbox: bool,
    },
    /// Drag along an explicit multi-point path (screenshots/gestures that a
    /// straight interpolation would miss)
    DragPath {
        /// JSON points: [[x,y],[x,y],...] or [x,y,x,y,...] (2–1024 points)
        #[arg(long, allow_hyphen_values = true)]
        points: String,
        #[arg(long)]
        shot_id: Option<String>,
        #[arg(long, default_value_t = 40)]
        start_delay: u64,
        #[arg(long, default_value_t = 25)]
        press_delay: u64,
        #[arg(long, default_value_t = 8)]
        step_delay: u64,
        #[arg(long, default_value_t = 60)]
        release_delay: u64,
        #[arg(long)]
        record: Option<String>,
    },
    /// Drag from (x1,y1) to (x2,y2) with real input
    Drag {
        #[arg(long, allow_hyphen_values = true)]
        x1: i32,
        #[arg(long, allow_hyphen_values = true)]
        y1: i32,
        #[arg(long, allow_hyphen_values = true)]
        x2: i32,
        #[arg(long, allow_hyphen_values = true)]
        y2: i32,
        #[arg(long)]
        shot_id: Option<String>,
        #[arg(long, help = "deliver button/move messages instead of real input (no cursor movement)")]
        background: bool,
        #[arg(long)]
        record: Option<String>,
        #[arg(long)]
        sandbox: bool,
    },
    /// Set an element value via UIA ValuePattern.
    #[command(name = "set-value")]
    SetValue {
        #[arg(long, required_unless_present = "locator")]
        window: Option<String>,
        #[arg(long, required_unless_present = "locator")]
        index: Option<usize>,
        #[arg(long, help = "set a saved locator by name instead of a live index")]
        locator: Option<String>,
        #[arg(long, conflicts_with = "clear", required_unless_present = "clear", allow_hyphen_values = true)]
        value: Option<String>,
        #[arg(long, help = "set the field to an empty string")]
        clear: bool,
        #[arg(long)]
        record: Option<String>,
        #[arg(long)]
        sandbox: bool,
    },
    /// Replace a control's whole text with WM_SETTEXT (instant, no focus change)
    #[command(name = "set-text")]
    SetText {
        #[arg(long)]
        window: String,
        /// target this element's own field instead of the first edit-like child
        #[arg(long)]
        index: Option<usize>,
        #[arg(long, default_value = "", allow_hyphen_values = true)]
        text: String,
        /// read the text back and fail when it does not match
        #[arg(long)]
        verify: bool,
        #[arg(long)]
        record: Option<String>,
        #[arg(long)]
        sandbox: bool,
    },
    /// Read an element value via UIA ValuePattern.
    #[command(name = "get-value")]
    GetValue {
        #[arg(long)]
        window: String,
        #[arg(long)]
        index: usize,
        #[arg(long)]
        sandbox: bool,
    },
    /// Toggle a checkbox/radio via UIA TogglePattern
    Toggle {
        #[arg(long)]
        window: String,
        #[arg(long)]
        index: usize,
        /// Idempotently turn the control on
        #[arg(long, conflicts_with = "off")]
        on: bool,
        /// Idempotently turn the control off
        #[arg(long, conflicts_with = "on")]
        off: bool,
        #[arg(long)]
        record: Option<String>,
        #[arg(long)]
        sandbox: bool,
    },
    /// Select a list/tab/tree item via UIA SelectionItemPattern
    Select {
        #[arg(long)]
        window: String,
        #[arg(long)]
        index: usize,
        #[arg(long)]
        record: Option<String>,
        #[arg(long)]
        sandbox: bool,
    },
    /// Add an item to a multi-select container
    #[command(name = "select-add")]
    SelectAdd {
        #[arg(long)]
        window: String,
        #[arg(long)]
        index: usize,
        #[arg(long)]
        record: Option<String>,
        #[arg(long)]
        sandbox: bool,
    },
    /// Remove an item from a multi-select container
    #[command(name = "select-remove")]
    SelectRemove {
        #[arg(long)]
        window: String,
        #[arg(long)]
        index: usize,
        #[arg(long)]
        record: Option<String>,
        #[arg(long)]
        sandbox: bool,
    },
    /// Expand a combo box/menu/tree item via UIA ExpandCollapsePattern
    Expand {
        #[arg(long)]
        window: String,
        #[arg(long)]
        index: usize,
        #[arg(long)]
        record: Option<String>,
        #[arg(long)]
        sandbox: bool,
    },
    /// Collapse a combo box/menu/tree item via UIA ExpandCollapsePattern
    Collapse {
        #[arg(long)]
        window: String,
        #[arg(long)]
        index: usize,
        #[arg(long)]
        record: Option<String>,
        #[arg(long)]
        sandbox: bool,
    },
    /// List the exact UIA pattern actions an element advertises
    Actions {
        #[arg(long)]
        window: String,
        #[arg(long)]
        index: usize,
    },
    /// Print the JSON Schema for one generic UIA action
    #[command(name = "action-schema")]
    ActionSchema {
        /// exact action name, e.g. Invoke, Scroll, SetDockPosition
        name: String,
    },
    /// Perform one generic UIA pattern action with an optional JSON argument
    Action {
        #[arg(long)]
        window: String,
        #[arg(long)]
        index: usize,
        /// exact action name from `cua actions`
        #[arg(long)]
        name: String,
        /// JSON argument, e.g. '{"x":10,"y":20}'; omit for no-argument actions
        #[arg(long, allow_hyphen_values = true)]
        argument: Option<String>,
        /// required for the destructive Close action
        #[arg(long)]
        confirm: bool,
        #[arg(long)]
        record: Option<String>,
    },
    /// Select one literal text occurrence through UIA TextPattern
    #[command(name = "select-text")]
    SelectText {
        #[arg(long)]
        window: String,
        #[arg(long)]
        index: usize,
        /// literal text to select; must be non-empty
        #[arg(long, allow_hyphen_values = true)]
        text: String,
        /// text immediately before the occurrence, used to disambiguate
        #[arg(long, allow_hyphen_values = true)]
        prefix: Option<String>,
        /// text immediately after the occurrence, used to disambiguate
        #[arg(long, allow_hyphen_values = true)]
        suffix: Option<String>,
        /// text | cursor_before | cursor_after
        #[arg(long, default_value = "text", value_parser = ["text", "cursor_before", "cursor_after"])]
        selection_type: String,
        #[arg(long)]
        record: Option<String>,
    },
    /// Set a slider/spinner value via UIA RangeValuePattern
    #[command(name = "set-range")]
    SetRange {
        #[arg(long)]
        window: String,
        #[arg(long)]
        index: usize,
        #[arg(long, allow_hyphen_values = true)]
        value: f64,
        #[arg(long)]
        record: Option<String>,
        #[arg(long)]
        sandbox: bool,
    },
    /// Read a slider/spinner value via UIA RangeValuePattern
    #[command(name = "get-range")]
    GetRange {
        #[arg(long)]
        window: String,
        #[arg(long)]
        index: usize,
        #[arg(long)]
        sandbox: bool,
    },
    /// Read a UIA Grid/Table as a 2D matrix, or resolve/act on one (row, col) cell
    Grid {
        #[arg(long)]
        window: String,
        #[arg(long)]
        index: usize,
        #[arg(long, allow_hyphen_values = true)]
        row: Option<i32>,
        #[arg(long, allow_hyphen_values = true)]
        col: Option<i32>,
        #[arg(long, help = "with --row/--col: drive the cell through the a11y chain")]
        invoke: bool,
        #[arg(long, default_value_t = 200, help = "cell budget for the full dump")]
        max_cells: usize,
    },
    /// Report or apply UIA TransformPattern (move/resize without SetWindowPos or the mouse)
    Transform {
        #[arg(long)]
        window: String,
        #[arg(long)]
        index: usize,
        #[arg(long, allow_hyphen_values = true)]
        move_to: Option<String>,
        #[arg(long, allow_hyphen_values = true)]
        size: Option<String>,
        #[arg(long, allow_hyphen_values = true)]
        zoom: Option<f64>,
        #[arg(long)]
        record: Option<String>,
    },
    /// Force a virtualized UIA item to materialize so its children appear in the tree
    Realize {
        #[arg(long)]
        window: String,
        #[arg(long)]
        index: usize,
    },
    /// Read UIA Table/TableItem headers and major order
    Table {
        #[arg(long)]
        window: String,
        #[arg(long)]
        index: usize,
        #[arg(long, default_value_t = 20)]
        max_headers: usize,
        #[arg(long)]
        sandbox: bool,
    },
    /// Find an item through an ItemContainer provider
    #[command(name = "find-item")]
    FindItem {
        #[arg(long)]
        window: String,
        #[arg(long)]
        index: usize,
        #[arg(long, default_value = "name", help = "name|automation-id|class-name|help-text|item-type|item-status")]
        property: String,
        #[arg(long)]
        value: String,
        #[arg(long)]
        sandbox: bool,
    },
    /// Read an element's TextPattern document range (bounded)
    Text {
        #[arg(long)]
        window: String,
        #[arg(long, help = "read one element via TextPattern; omit for the whole-window text tail")]
        index: Option<usize>,
        #[arg(long, default_value_t = 4000, help = "maximum characters returned")]
        max_chars: usize,
        #[arg(long, default_value_t = 24, help = "tree depth for the whole-window tail")]
        depth: usize,
        #[arg(long)]
        sandbox: bool,
    },
    /// Scroll an item into view via UIA ScrollItemPattern
    #[command(name = "scroll-item")]
    ScrollItem {
        #[arg(long)]
        window: String,
        #[arg(long)]
        index: usize,
        #[arg(long, help = "align the item to the top of the viewport")]
        align_top: bool,
        #[arg(long)]
        record: Option<String>,
        #[arg(long)]
        sandbox: bool,
    },
    /// Clipboard read and write.
    Clipboard {
        #[command(subcommand)]
        op: ClipOp,
    },
    /// Launch an executable or a Start-menu app by AUMID
    Launch {
        /// executable path or bare command (mutually exclusive with --aumid)
        #[arg(long)]
        exe: Option<String>,
        /// packaged-app AUMID, or a Start-menu name resolved against Get-StartApps
        #[arg(long, conflicts_with = "exe")]
        aumid: Option<String>,
        #[arg(long, allow_hyphen_values = true)]
        args: Option<String>,
        #[arg(long, help = "working directory for the new process")]
        cwd: Option<String>,
        #[arg(long, help = "inherit this shell's environment verbatim (default: strip ELECTRON_/NODE_ vars that break app startup)")]
        no_clean_env: bool,
        #[arg(long, help = "bring the new window to the foreground (default: open in the background without stealing focus)")]
        foreground: bool,
        #[arg(long, help = "start the window minimized (still never steals focus)")]
        minimized: bool,
        /// Allow launching a known single-instance app that is already running
        #[arg(long)]
        ack_existing: bool,
        #[arg(long)]
        record: Option<String>,
        #[arg(long)]
        sandbox: bool,
    },
    /// Open a registered app or URL by name via ShellExecute.
    Open {
        #[arg(long)]
        name: String,
        #[arg(long, help = "bring the new window to the foreground (default: open in the background)")]
        foreground: bool,
        #[arg(long, help = "proceed even when a known single-instance app is already running")]
        ack_existing: bool,
        #[arg(long)]
        record: Option<String>,
    },
    /// Activate (focus) a window.
    Activate {
        #[arg(long)]
        window: String,
        #[arg(long)]
        record: Option<String>,
    },
    Minimize {
        #[arg(long)]
        window: String,
        #[arg(long)]
        record: Option<String>,
    },
    Maximize {
        #[arg(long)]
        window: String,
        #[arg(long)]
        record: Option<String>,
    },
    /// Restore a minimized/maximized window to normal size
    Restore {
        #[arg(long)]
        window: String,
        #[arg(long)]
        record: Option<String>,
    },
    /// Move/resize a window (SetWindowPos; no focus change)
    Resize {
        #[arg(long)]
        window: String,
        #[arg(long, allow_hyphen_values = true)]
        width: Option<i32>,
        #[arg(long, allow_hyphen_values = true)]
        height: Option<i32>,
        #[arg(long, allow_hyphen_values = true)]
        x: Option<i32>,
        #[arg(long, allow_hyphen_values = true)]
        y: Option<i32>,
        #[arg(long)]
        record: Option<String>,
    },
    /// Wait until a window exists/disappears/is foreground, or a cached element
    /// reaches a value/toggle/selection/expand/enabled state.
    Wait {
        #[arg(long)]
        window: String,
        #[arg(long, help = "wait until the window no longer exists")]
        gone: bool,
        #[arg(long, help = "wait until the window is foreground")]
        foreground: bool,
        #[arg(long, help = "cached element index to poll (requires at least one condition)")]
        index: Option<usize>,
        #[arg(long, help = "with --index: wait until ValuePattern/RangeValue equals this", allow_hyphen_values = true)]
        value: Option<String>,
        #[arg(long, help = "with --index: wait until TogglePattern is on|off|indeterminate")]
        toggle: Option<String>,
        #[arg(long, help = "with --index: wait until SelectionItemPattern is selected (true|false)")]
        selected: Option<bool>,
        #[arg(long, help = "with --index: wait until ExpandCollapsePattern is expanded|collapsed")]
        expanded: Option<String>,
        #[arg(long, help = "with --index: wait until the element is enabled")]
        enabled: bool,
        #[arg(long, default_value_t = 10000)]
        timeout_ms: u64,
        #[arg(long, default_value_t = 100)]
        interval_ms: u64,
    },
    /// Close a window (Always-Confirm level: needs --confirm).
    Close {
        #[arg(long)]
        window: String,
        #[arg(long)]
        confirm: bool,
        #[arg(long)]
        record: Option<String>,
    },
    /// Pointer preview overlay host / stop
    #[command(name = "preview")]
    Preview {
        #[command(subcommand)]
        op: PreviewOp,
    },
    /// Open the settings window (all optional cua settings, GPUI)
    #[command(name = "settings")]
    Settings,
    /// Run a sequence of actions from a JSON file.
    Batch {
        #[arg(long)]
        file: String,
        #[arg(long)]
        continue_on_error: bool,
        #[arg(long, help = "execute even when a later step fails argv parsing (CUA_BATCH_PREFLIGHT=0)")]
        no_preflight: bool,
        #[arg(long, help = "keep going when the user moves the physical mouse (CUA_BATCH_ABORT_ON_MOUSE=0)")]
        no_abort_on_mouse: bool,
    },
    /// Run a declarative plan: conditions, assertions, retries, timeouts and events
    Plan {
        #[arg(long)]
        file: String,
        /// append JSONL step events to this file
        #[arg(long)]
        events: Option<String>,
        /// global per-step timeout in milliseconds (overrides plan.timeout_ms)
        #[arg(long)]
        timeout_ms: Option<u64>,
        /// validate and print the plan without executing it
        #[arg(long)]
        dry_run: bool,
        #[arg(long, default_value_t = 200)]
        max_steps: usize,
    },
    /// Run Python cells against a persistent interpreter + control host
    Python {
        /// Script to execute (default: read --code from the command line)
        file: Option<String>,
        /// Inline Python source
        #[arg(short = 'c', long)]
        code: Option<String>,
        /// Open a persistent interactive Python session instead of one cell
        #[arg(long)]
        repl: bool,
        /// One-shot cell in a fresh interpreter (the pre-session behavior)
        #[arg(long)]
        fresh: bool,
        /// Show the persistent Python session (pid/cells/idle), starting nothing
        #[arg(long)]
        status: bool,
        /// Stop the persistent Python session and discard its namespace
        #[arg(long)]
        reset: bool,
        /// Cell timeout in milliseconds; the Python session is killed on expiry
        #[arg(long, default_value_t = 120000)]
        timeout_ms: u64,
        /// Python executable (default: --python, CUA_PYTHON, then cua settings → Python)
        #[arg(long)]
        python: Option<String>,
        /// Maximum screenshot width returned by observe/screenshot
        #[arg(long, default_value_t = 1280)]
        max_width: u32,
    },
    /// Persistent control host used by the Python cell runtime
    Host {
        #[command(subcommand)]
        op: host::HostOp,
    },
    /// Persistent executor for ordinary CLI commands
    #[command(name = "daemon")]
    Daemon {
        #[command(subcommand)]
        op: cli_host::DaemonOp,
    },
    /// Replay a recording; --verify compares per-step state fingerprints.
    Replay {
        name: String,
        #[arg(long)]
        verify: bool,
    },
    /// Hidden-desktop executor: full real input on an invisible desktop (true background)
    Sandbox {
        #[command(subcommand)]
        op: SandboxOp,
    },
    /// Windows Child Session: a second real session (same files/account, own input)
    Session {
        #[command(subcommand)]
        op: SessionOp,
    },
    /// Native Rust child-session viewer (new, no ActiveX)
    #[command(name = "viewer")]
    Viewer {
        /// Enable keyboard/mouse from the start (no read-only mask)
        #[arg(long)]
        interactive: bool,
        #[arg(long)]
        width: Option<u16>,
        #[arg(long)]
        height: Option<u16>,
        /// Attach to an existing child-session transport pipe instead of creating one
        #[arg(long)]
        pipe: Option<String>,
    },
    /// Internal: child-session agent (named pipe server inside the child)
    #[command(name = "__agent", hide = true)]
    Agent {
        #[arg(long)]
        data_dir: Option<String>,
    },
    /// Browser control through the user's own logged-in Edge/Chrome (CUA Browser
    /// extension); `browser help` lists the tools
    Browser {
        /// Tool name + JSON params, e.g. `tab.create {"url":"example.com"}`
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        rest: Vec<String>,
    },
    /// Independent Edge for this Windows session (CuaEdge profile). In the child
    /// session use `cua child edge`; the user's own Edge profile is never touched.
    Edge {
        /// New-window URL (max 8; Chromium switches are not accepted here)
        #[arg(value_name = "URL")]
        urls: Vec<String>,
        /// Use a throwaway profile under %TEMP% instead of the persistent CuaEdge profile
        #[arg(long, conflicts_with = "profile")]
        fresh_profile: bool,
        /// Override the CuaEdge profile directory
        #[arg(long)]
        profile: Option<String>,
        /// Add --force-renderer-accessibility for a more stable first UIA pass
        #[arg(long)]
        automation: bool,
        /// Enable a dedicated CDP endpoint on a random 127.0.0.1 port
        #[arg(long)]
        cdp: bool,
        /// Show Edge/profile/lock state without launching
        #[arg(long)]
        status: bool,
        /// Wait this long for the launched Edge to take the profile (0 = do not wait)
        #[arg(long, default_value_t = 10000)]
        wait_ms: u64,
        /// Browser for the independent profile: auto (default), edge or chrome
        #[arg(long, value_enum)]
        browser: Option<edge::BrowserPref>,
        /// Allow a brand-new profile to import the main browser's passwords/history (default)
        #[arg(long = "import-passwords", conflicts_with = "no_import_passwords")]
        import_passwords: bool,
        /// Do not keep what the browser imports into a brand-new profile
        #[arg(long = "no-import-passwords")]
        no_import_passwords: bool,
        /// Register this profile as a browser slot (loads the extension and pairs it)
        #[arg(long)]
        pair: bool,
    },
    /// Screen recording (JPEG frames -> mp4, or an HTML player when ffmpeg is missing)
    Rec {
        #[command(subcommand)]
        op: RecOp,
    },
}

#[derive(Subcommand)]
enum RecOp {
    /// Start capturing in a detached background process
    Start {
        #[arg(long)]
        window: Option<String>,
        #[arg(long, default_value_t = 2)]
        fps: u32,
        #[arg(long)]
        out: Option<String>,
        #[arg(long, default_value_t = 900, help = "hard stop so a forgotten recording cannot fill the disk")]
        max_seconds: u64,
        #[arg(long, help = "JPEG quality 1-100 (default 80)")]
        quality: Option<u8>,
    },
    /// Stop, encode, and report the artifact
    Stop {
        #[arg(long)]
        out: Option<String>,
        #[arg(long)]
        keep_frames: bool,
    },
    /// Force-cancel a stuck recorder (identity-checked) and keep its frames
    Cancel,
    Status,
    /// Internal: the detached capture loop
    #[command(hide = true)]
    Capture {
        #[arg(long)]
        dir: String,
        #[arg(long)]
        fps: u32,
        #[arg(long)]
        window: Option<String>,
        #[arg(long, default_value_t = 900)]
        max_seconds: u64,
        #[arg(long, default_value_t = 80)]
        quality: u8,
    },
}

#[derive(Subcommand)]
pub(crate) enum ClipOp {
    Get {
        #[arg(long, help = "read the live child session's clipboard through the agent pipe")]
        child: bool,
    },
    Set {
        #[arg(long, allow_hyphen_values = true)]
        text: String,
        #[arg(long)]
        record: Option<String>,
    },
}

#[derive(Subcommand)]
enum SandboxOp {
    Start {
        #[arg(long)]
        exe: String,
        #[arg(long, allow_hyphen_values = true)]
        args: Option<String>,
    },
    Apps,
    /// Is the sandbox alive: desktop, keeper, tracked pids
    Status,
    State {
        #[arg(long)]
        window: String,
        #[arg(long, default_value_t = 12)]
        depth: usize,
        #[arg(long)]
        no_shot: bool,
        #[arg(long)]
        out: Option<String>,
        #[arg(long, help = "diff against previous state of this sandbox window")]
        diff: bool,
        #[arg(long, help = "redact text values")]
        redact: bool,
        #[arg(long, help = "also list supported UIA patterns per element (slower)")]
        patterns: bool,
    },
    Shot {
        #[arg(long)]
        window: String,
        #[arg(long)]
        out: String,
    },
    Click {
        #[arg(long)]
        window: Option<String>,
        #[arg(long)]
        index: Option<usize>,
        #[arg(long, allow_hyphen_values = true)]
        x: Option<i32>,
        #[arg(long, allow_hyphen_values = true)]
        y: Option<i32>,
        #[arg(long)]
        shot_id: Option<String>,
        #[arg(long)]
        right: bool,
        #[arg(long)]
        middle: bool,
        #[arg(long)]
        x1: bool,
        #[arg(long)]
        x2: bool,
        #[arg(long)]
        double: bool,
    },
    Type {
        #[arg(long, allow_hyphen_values = true)]
        text: String,
        #[arg(long)]
        window: Option<String>,
        #[arg(long, help = "deliver WM_CHAR to this element's field instead of the first edit-like child")]
        index: Option<usize>,
    },
    Key {
        #[arg(long, visible_alias = "key")]
        keys: String,
        #[arg(long)]
        window: Option<String>,
        #[arg(long)]
        confirm: bool,
    },
    Scroll {
        #[arg(long, default_value_t = 0, allow_hyphen_values = true)]
        dx: i32,
        #[arg(long, default_value_t = 0, allow_hyphen_values = true)]
        dy: i32,
        #[arg(long, allow_hyphen_values = true)]
        x: Option<i32>,
        #[arg(long, allow_hyphen_values = true)]
        y: Option<i32>,
        #[arg(long)]
        window: Option<String>,
        #[arg(long, help = "state_id from the last sandbox observation (required for explicit coordinates)")]
        shot_id: Option<String>,
    },
    Drag {
        #[arg(long, allow_hyphen_values = true)]
        x1: i32,
        #[arg(long, allow_hyphen_values = true)]
        y1: i32,
        #[arg(long, allow_hyphen_values = true)]
        x2: i32,
        #[arg(long, allow_hyphen_values = true)]
        y2: i32,
        #[arg(long, help = "message-level drag on this window instead of the one under the start point")]
        window: Option<String>,
        #[arg(long, help = "state_id from the last sandbox observation (required for coordinate drags)")]
        shot_id: Option<String>,
    },
    /// Message-level hover (WM_MOUSEMOVE) on a sandbox window; the pointer is global
    /// so the real cursor is never moved
    Hover {
        #[arg(long)]
        window: Option<String>,
        #[arg(long)]
        index: Option<usize>,
        #[arg(long, allow_hyphen_values = true)]
        x: Option<i32>,
        #[arg(long, allow_hyphen_values = true)]
        y: Option<i32>,
        #[arg(long)]
        shot_id: Option<String>,
    },
    /// Move/resize a sandbox window (SetWindowPos on the hidden desktop; no user impact)
    Resize {
        #[arg(long)]
        window: String,
        #[arg(long, allow_hyphen_values = true)]
        width: Option<i32>,
        #[arg(long, allow_hyphen_values = true)]
        height: Option<i32>,
        #[arg(long, allow_hyphen_values = true)]
        x: Option<i32>,
        #[arg(long, allow_hyphen_values = true)]
        y: Option<i32>,
    },
    Minimize {
        #[arg(long)]
        window: String,
    },
    Maximize {
        #[arg(long)]
        window: String,
    },
    Restore {
        #[arg(long)]
        window: String,
    },
    /// Wait until a sandbox window exists / disappears
    Wait {
        #[arg(long)]
        window: String,
        #[arg(long, help = "wait until the window no longer exists")]
        gone: bool,
        #[arg(long, default_value_t = 10000)]
        timeout_ms: u64,
        #[arg(long, default_value_t = 100)]
        interval_ms: u64,
    },
    /// Session clipboard (shared with the user desktop — same window station)
    Clipboard {
        #[command(subcommand)]
        op: ClipOp,
    },
    /// Dump a UIA Grid/Table inside the sandbox as rows x cols
    Grid {
        #[arg(long)]
        window: String,
        #[arg(long)]
        index: usize,
        #[arg(long, allow_hyphen_values = true)]
        row: Option<i32>,
        #[arg(long, allow_hyphen_values = true)]
        col: Option<i32>,
        #[arg(long, help = "with --row/--col: drive the cell through the a11y chain")]
        invoke: bool,
        #[arg(long, default_value_t = 200, help = "cell budget for the full dump")]
        max_cells: usize,
    },
    /// Force a virtualized UIA item in the sandbox to materialize
    Realize {
        #[arg(long)]
        window: String,
        #[arg(long)]
        index: usize,
    },
    /// Read Table/TableItem headers inside the sandbox
    Table {
        #[arg(long)]
        window: String,
        #[arg(long)]
        index: usize,
        #[arg(long, default_value_t = 20)]
        max_headers: usize,
    },
    /// Find an item through ItemContainerPattern inside the sandbox
    #[command(name = "find-item")]
    FindItem {
        #[arg(long)]
        window: String,
        #[arg(long)]
        index: usize,
        #[arg(long, default_value = "name")]
        property: String,
        #[arg(long)]
        value: String,
    },
    /// Local OCR over a sandbox window screenshot
    Ocr {
        #[arg(long)]
        window: String,
        #[arg(long, default_value_t = 200)]
        max_lines: usize,
    },
    /// Read a TextPattern range inside the sandbox
    Text {
        #[arg(long)]
        window: String,
        #[arg(long)]
        index: usize,
        #[arg(long, default_value_t = 4000)]
        max_chars: usize,
    },
    /// Scroll an item into view inside the sandbox
    #[command(name = "scroll-item")]
    ScrollItem {
        #[arg(long)]
        window: String,
        #[arg(long)]
        index: usize,
        #[arg(long)]
        align_top: bool,
    },
    /// Report or apply UIA TransformPattern inside the sandbox (move/resize via the app)
    Transform {
        #[arg(long)]
        window: String,
        #[arg(long)]
        index: usize,
        #[arg(long, allow_hyphen_values = true)]
        move_to: Option<String>,
        #[arg(long, allow_hyphen_values = true)]
        size: Option<String>,
        #[arg(long, allow_hyphen_values = true)]
        zoom: Option<f64>,
    },
    #[command(name = "get-value")]
    GetValue {
        #[arg(long)]
        window: String,
        #[arg(long)]
        index: usize,
    },
    #[command(name = "set-value")]
    SetValue {
        #[arg(long)]
        window: String,
        #[arg(long)]
        index: usize,
        #[arg(long, conflicts_with = "clear", required_unless_present = "clear", allow_hyphen_values = true)]
        value: Option<String>,
        #[arg(long, help = "set the field to an empty string")]
        clear: bool,
    },
    /// Launch an additional app on the running sandbox desktop (additive)
    Launch {
        #[arg(long)]
        exe: String,
        #[arg(long, allow_hyphen_values = true)]
        args: Option<String>,
    },
    /// Close one sandbox window gracefully (Always-Confirm level)
    Close {
        #[arg(long)]
        window: String,
        #[arg(long)]
        confirm: bool,
    },
    Toggle {
        #[arg(long)]
        window: String,
        #[arg(long)]
        index: usize,
    },
    Select {
        #[arg(long)]
        window: String,
        #[arg(long)]
        index: usize,
    },
    #[command(name = "select-add")]
    SelectAdd {
        #[arg(long)]
        window: String,
        #[arg(long)]
        index: usize,
    },
    #[command(name = "select-remove")]
    SelectRemove {
        #[arg(long)]
        window: String,
        #[arg(long)]
        index: usize,
    },
    Expand {
        #[arg(long)]
        window: String,
        #[arg(long)]
        index: usize,
    },
    Collapse {
        #[arg(long)]
        window: String,
        #[arg(long)]
        index: usize,
    },
    #[command(name = "set-range")]
    SetRange {
        #[arg(long)]
        window: String,
        #[arg(long)]
        index: usize,
        #[arg(long, allow_hyphen_values = true)]
        value: f64,
    },
    #[command(name = "get-range")]
    GetRange {
        #[arg(long)]
        window: String,
        #[arg(long)]
        index: usize,
    },
    Stop,
    /// (internal) resident desktop-handle keeper
    Keepalive,
}


fn main() {
    if std::env::args().nth(1).as_deref() == Some("__activity-serve") {
        activity::serve();
    }
    if std::env::args().nth(1).as_deref() == Some("__exec-worker") {
        // Warm executor worker: the same core binary, kept alive between
        // commands by the MCP worker pool or the resident CLI host.
        let code = std::thread::Builder::new()
            .name("cua-exec-worker".into())
            .stack_size(16 * 1024 * 1024)
            .spawn(exec_worker::serve_stdio)
            .map(|handle| handle.join().unwrap_or(1))
            .unwrap_or(1);
        std::process::exit(code);
    }
    win::dpi_aware();
    win::set_handle_resolver(host::resolve_handle_hwnd);
    // Long-lived hosts own their children: when this process dies the job
    // handle closes and the kernel takes every helper, browser host and tool
    // child down with it, instead of leaving half-finished input behind.
    if matches!(
        std::env::args().nth(1).as_deref(),
        Some("daemon") | Some("mcp")
    ) {
        job::adopt_self();
    }
    if std::env::args().nth(1).as_deref() == Some("__capture-helper") {
        let code = capture_helper::serve().unwrap_or_else(|e| {
            eprintln!("capture helper: {e:#}");
            1
        });
        std::process::exit(code);
    }
    if std::env::args().nth(1).as_deref() == Some("__uia-invoke") {
        let args: Vec<String> = std::env::args().skip(2).collect();
        std::process::exit(uia::isolated_invoke_child(&args));
    }
    // The settings app's 推理设备 choice (config `det_backend`) becomes the
    // process-wide detector preference. An explicit CUA_DET_BACKEND in the
    // environment still wins — this only fills it in when unset.
    if std::env::var_os("CUA_DET_BACKEND").is_none() {
        if let Some(v) = util::load_config_json().get("det_backend").and_then(|x| x.as_str()) {
            let v = v.trim().to_ascii_lowercase();
            if matches!(v.as_str(), "cuda" | "wgpu" | "cpu" | "flex") {
                std::env::set_var("CUA_DET_BACKEND", &v);
            }
            // "auto" stays unset so vision::pick_device applies its own order
        }
    }
    // UTF-8 console output so JSON with CJK titles survives pipes (PowerShell decodes UTF-8)
    unsafe {
        let _ = windows::Win32::System::Console::SetConsoleOutputCP(65001);
        let _ = windows::Win32::System::Console::SetConsoleCP(65001);
    }
    // The clap value (one enum holding every subcommand) and the dispatch frame
    // are large enough to exhaust the default 1 MiB debug main-thread stack.
    // Run parsing and dispatch on a thread with an explicit, generous stack.
    let worker = std::thread::Builder::new()
        .name("cua-main".into())
        .stack_size(16 * 1024 * 1024)
        .spawn(|| {
            // `cua child ...` / `cua --child ...` is a proxy, so it must not be
            // parsed by the main-session CLI. Everything else keeps its old shape.
            let mut raw: Vec<String> = std::env::args().collect();
            // `cua-core.exe` is shipped next to the small launcher as the real
            // implementation. Present the same program name in clap help/errors
            // as the user-facing `cua.exe`; current_exe() remains the core path.
            if raw
                .first()
                .map(|s| {
                    std::path::Path::new(s)
                        .file_stem()
                        .and_then(|v| v.to_str())
                        .map(|v| v.eq_ignore_ascii_case("cua-core"))
                        .unwrap_or(false)
                })
                .unwrap_or(false)
            {
                raw[0] = "cua.exe".into();
            }
            // Chrome starts a native-messaging host as `<exe> <origin>`; that
            // argv must never reach clap.
            if let Some(origin) = raw.get(1) {
                if origin.starts_with("chrome-extension://") {
                    return browser::native_host(origin).unwrap_or(1);
                }
            }
            if let Some(code) = session::maybe_child(&raw) {
                return code;
            }
            if let Some(code) = session::maybe_vnc(&raw) {
                return code;
            }
            if let Some(code) = rfb::maybe_rfb(&raw) {
                return code;
            }
            if let Some(code) = surface::intercept(&mut raw) {
                return code;
            }
            let cli = Cli::parse_from(&raw);
            util::apply_brief_flag(cli.brief);
            if cli.no_activity {
                util::apply_no_activity();
            }
            if cli.verify_effect {
                util::set_verify_effect(true);
            }
            if cli_host::should_proxy(&cli.cmd) {
                if let Some(code) = cli_host::forward(&raw) {
                    return code;
                }
            }
            if let Some(id) = &cli.observation_id {
                util::set_observation_override(id);
            }
            if let Some(rev) = &cli.revision {
                util::set_revision_override(rev);
            }
            if let Some(mode) = &cli.guard {
                if let Some(m) = guard::Mode::parse(mode) {
                    guard::set_mode(m);
                } else {
                    eprintln!("cua: --guard expects off|shadow|guard|on (got '{mode}'); using env/default");
                }
            }
            dispatch(cli.cmd)
        })
        .expect("spawn cua-main");
    let code = worker.join().unwrap_or(1);
    std::process::exit(code);
}

/// Parse and dispatch one argv from the resident CLI host. Unlike `main`, this
/// must not call `process::exit`: the host needs the captured exit code so it
/// can return it to the caller and stay alive for the next command.
pub(crate) fn run_cli_argv(argv: &[String]) -> i32 {
    // Each resident-host request starts from a clean observation override. If
    // argument parsing fails, the previous command's id must not leak into the
    // next action as a stale global.
    util::clear_observation_override();
    util::clear_revision_override();
    guard::clear_mode();
    util::set_brief(false);
    let mut raw = argv.to_vec();
    // Same pre-parse surface as main(): group aliases, `--args-json` (including
    // `-` from stdin), `--rid`, help. A pooled worker must behave like a fresh
    // CLI, and its stdin is already redirected to the request's piped text/NUL.
    if let Some(code) = surface::intercept(&mut raw) {
        return code;
    }
    surface::rewrite_group(&mut raw);
    let cli = match Cli::try_parse_from(&raw) {
        Ok(cli) => cli,
        Err(e) => {
            let _ = e.print();
            return e.exit_code();
        }
    };
    util::apply_brief_flag(cli.brief);
    if cli.no_activity {
        util::apply_no_activity();
    }
    if cli.verify_effect {
        util::set_verify_effect(true);
    }
    if let Some(id) = &cli.observation_id {
        util::set_observation_override(id);
    }
    if let Some(rev) = &cli.revision {
        util::set_revision_override(rev);
    }
    if let Some(mode) = &cli.guard {
        if let Some(m) = guard::Mode::parse(mode) {
            guard::set_mode(m);
        }
    }
    dispatch(cli.cmd)
}

fn dispatch(cmd: Cmd) -> i32 {
    // The resident executor reuses one process for many commands: an Esc that
    // stopped the previous action must not mark this one.
    input::reset_user_interrupt();
    // A real user click while the main-session control overlay is live leaves
    // a marker. It is a latch, not a one-shot: every following command is
    // refused until the 30 s TTL expires or the user presses the pill's
    // "继续代理" button (which removes the marker). Child-session commands
    // keep their own input path and are not governed by the main desktop overlay.
    let in_child = std::env::var("CUA_CHILD_SESSION")
        .map(|v| v == "1")
        .unwrap_or(false);
    if !in_child && control::take_interrupt() {
        eprintln!("cua: 用户点击打断了控制，后续命令已停止");
        control::end();
        return 2;
    }
    // pointer preview: one pre packet before the action and one post packet
    // after — fire-and-forget, gated by pointer_preview config /
    // CUA_POINTER_PREVIEW. Sandbox + browser + child-proxy commands are
    // skipped: the browser draws its own in-page cursor, the sandbox is
    // invisible, and the child-side dispatch emits its own preview inside
    // the child session.
    let pv = pointer::pre_spec(&cmd);
    if !in_child {
        if let Some(spec) = &pv {
            control::begin(spec.verb, &spec.detail);
        }
    }
    let pre_emit = pv.as_ref().map(|spec| pointer::emit(spec.clone()));
    let r: Result<i32> = (|| {
        let head_cfg = util::load_config();
        if head_cfg.full_mode {
            util::warn_full_mode_once();
        }
        match cmd {
            Cmd::Locator { op } => match op {
                LocatorOp::Save { window, index, name } => locator::save(&window, index, &name),
                LocatorOp::List => locator::list(),
                LocatorOp::Show { name } => locator::show(&name),
                LocatorOp::Delete { name } => locator::delete(&name),
                LocatorOp::Click { name, double, right, middle, background } => {
                    let btn = if right {
                        input::ClickBtn::Right
                    } else if middle {
                        input::ClickBtn::Middle
                    } else {
                        input::ClickBtn::Left
                    };
                    locator::click(&name, double, btn, background, &None)
                }
                LocatorOp::SetValue { name, value, clear } => locator::set_value(&name, &value, clear, &None),
                LocatorOp::GetValue { name } => locator::get_value(&name),
                LocatorOp::Toggle { name, on, off } => {
                    locator::toggle(&name, if on { Some(true) } else if off { Some(false) } else { None })
                }
                LocatorOp::Select { name } => locator::select(&name),
                LocatorOp::Expand { name, collapse } => locator::expand(&name, collapse),
            },
            Cmd::Skill { op } => match op {
                SkillOp::Sync { dry_run, root } => {
                    let roots: Vec<std::path::PathBuf> = if root.is_empty() {
                        skills::default_roots()
                    } else {
                        root.into_iter().map(std::path::PathBuf::from).collect()
                    };
                    let report = skills::sync(&roots, dry_run)?;
                    util::print_json(&report);
                    Ok(0)
                }
                SkillOp::Status => {
                    util::print_json(&skills::status());
                    Ok(0)
                }
            },
            Cmd::Consent { op } => {
                let value = match op.unwrap_or(ConsentOp::Status) {
                    ConsentOp::Status => consent::status(),
                    ConsentOp::List => consent::list(),
                    ConsentOp::Mode { mode } => consent::set_mode(&mode)?,
                    ConsentOp::Allow { selector } => consent::decide(&selector, "allow")?,
                    ConsentOp::Deny { selector } => consent::decide(&selector, "deny")?,
                    ConsentOp::Revoke { selector } => consent::revoke(&selector)?,
                };
                util::print_json(&value);
                Ok(0)
            }
            Cmd::Held { op } => {
                let value = match op.unwrap_or(HeldOp::Status) {
                    HeldOp::Status => json!({
                        "schema": "cua-held-v1",
                        "entries": held::list(),
                    }),
                    HeldOp::Release => {
                        let released = input::release_all_held()?;
                        json!({
                            "schema": "cua-held-v1",
                            "released": released,
                        })
                    }
                };
                util::print_json(&value);
                Ok(0)
            }            Cmd::Doctor { json } => {
                let report = doctor::run()?;
                if json {
                    util::print_json(&doctor::canonical(&report));
                } else {
                    util::print_json(&report);
                }
                Ok(if report["ok"].as_bool() == Some(true) { 0 } else { 1 })
            }
            Cmd::Capabilities => {
                let report = capabilities::report();
                util::print_json(&report);
                Ok(if report["ok"].as_bool() == Some(true) { 0 } else { 1 })
            }
            Cmd::Mcp { config, install, verify, path, client } => {
                if verify {
                    let report = mcp::verify_client(&client, path.as_deref())
                        .map_err(anyhow::Error::msg)?;
                    util::print_json(&report);
                    Ok(if report["ok"].as_bool() == Some(true) { 0 } else { 1 })
                } else if install {
                    let report = mcp::install_client(&client, path.as_deref())
                        .map_err(anyhow::Error::msg)?;
                    util::print_json(&report);
                    Ok(0)
                } else if config {
                    let exe = std::env::current_exe()
                        .map(|p| p.to_string_lossy().to_string())
                        .unwrap_or_else(|_| "cua.exe".into());
                    let snippet = mcp::client_snippet(&client, &exe)
                        .map_err(anyhow::Error::msg)?;
                    util::print_json(&json!({
                        "schema": "cua-mcp-config-v1",
                        "client": client,
                        "command": exe,
                        "args": ["mcp"],
                        "snippet": snippet,
                    }));
                    Ok(0)
                } else {
                    mcp::serve_stdio()
                }
            }
            Cmd::Verify { window, json, timeout_ms, interval_ms } => {
                let predicate = verify::parse_predicate(&json)?;
                let result = verify::run(&verify::Options {
                    window,
                    predicate,
                    timeout_ms,
                    interval_ms,
                })?;
                let ok = result["status"].as_str() == Some("verified");
                util::print_json(&result);
                Ok(if ok { 0 } else { 1 })
            }
            Cmd::Settle { window, idle_ms, timeout_ms, rect } => {
                let rect = match rect.as_deref() {
                    None => None,
                    Some(raw) => {
                        let parts: Vec<u32> = raw
                            .split(',')
                            .map(|p| p.trim().parse::<u32>())
                            .collect::<std::result::Result<_, _>>()
                            .map_err(|_| anyhow::anyhow!("--rect expects x,y,w,h"))?;
                        if parts.len() != 4 {
                            bail!("--rect expects x,y,w,h");
                        }
                        Some((parts[0], parts[1], parts[2].max(1), parts[3].max(1)))
                    }
                };
                let v = verify::settle(&verify::SettleOptions {
                    window,
                    idle_ms,
                    timeout_ms,
                    rect,
                })?;
                util::print_json(&v);
                Ok(if v["status"].as_str() == Some("settled") { 0 } else { 1 })
            }
            Cmd::Traj { op } => match op {
                TrajOp::Start { name, dir, redact, shots } => {
                    let v = traj::start(&name, dir.as_deref(), &redact, shots)?;
                    util::print_json(&v);
                    Ok(0)
                }
                TrajOp::Stop => {
                    util::print_json(&traj::stop()?);
                    Ok(0)
                }
                TrajOp::Status => {
                    util::print_json(&traj::status());
                    Ok(0)
                }
                TrajOp::Export { name, dir, format, out } => {
                    util::print_json(&traj::export(
                        name.as_deref(),
                        dir.as_deref(),
                        &format,
                        out.as_deref(),
                    )?);
                    Ok(0)
                }
                TrajOp::Report { name, dir, out } => {
                    util::print_json(&traj::report(name.as_deref(), dir.as_deref(), &out)?);
                    Ok(0)
                }
                TrajOp::Skill { name, dir, out } => {
                    util::print_json(&traj::skill(name.as_deref(), dir.as_deref(), &out)?);
                    Ok(0)
                }
            },
            Cmd::Bench { op } => match op {
                BenchOp::List { dir } => {
                    util::print_json(&bench::list(std::path::Path::new(&dir))?);
                    Ok(0)
                }
                BenchOp::Run { task, variant, attempts, oracle, timeout_ms } => {
                    let v = bench::run(&bench::RunOptions {
                        task,
                        variant,
                        attempts,
                        oracle,
                        timeout_ms,
                    })?;
                    util::print_json(&v);
                    Ok(0)
                }
            },
            Cmd::Stream { window, bind, port, fps, quality, token } => {
                stream::serve(&stream::Options {
                    window,
                    bind,
                    port,
                    fps,
                    quality,
                    token,
                })?;
                Ok(0)
            }
            Cmd::FormPlan { window, values, min_score, depth } => {
                let v = form::run(&form::Options {
                    window,
                    values,
                    min_score,
                    depth,
                })?;
                util::print_json(&v);
                Ok(0)
            }
            Cmd::Schema { out, check } => {
                if check {
                    let dir = out.as_deref().unwrap_or("schemas");
                    let report = schema::check(dir)?;
                    let ok = report["ok"].as_bool() == Some(true);
                    util::print_json(&report);
                    Ok(if ok { 0 } else { 1 })
                } else {
                    util::print_json(&schema::run(out.as_deref())?);
                    Ok(0)
                }
            }
            Cmd::SelfUpdate { manifest, zip, sha256, yes, restart } => {
                selfupdate::run(manifest.as_deref(), zip.as_deref(), sha256.as_deref(), yes, restart)
            }
            Cmd::Check => cmd_check(),
            Cmd::Perm { window, pid } => cmd_perm(window, pid),
            Cmd::Mode { mode, confirm } => cmd_mode(mode, confirm),
            Cmd::Apps { all, launchable } => cmd_apps(all, launchable),
            Cmd::Get { window } => cmd_app_get(window.as_deref()),
            Cmd::Window { window } => cmd_app_window(window.as_deref()),
            Cmd::Windows { app } => cmd_app_windows(&app),
            Cmd::Handles { release, clear } => cmd_app_handles(release.as_deref(), clear),
            Cmd::AppView { app, max_windows, include_minimized, out } => {
                let report = composite::build(&app, max_windows, include_minimized, out.as_deref())?;
                util::print_json(&report);
                Ok(0)
            }
            Cmd::Process { op } => match op {
                ProcessOp::List { filter } => {
                    let rows = process::list(filter.as_deref());
                    util::print_json(&json!({
                        "schema": "cua-process-list-v1",
                        "ok": true,
                        "count": rows.len(),
                        "processes": rows,
                    }));
                    Ok(0)
                }
                ProcessOp::Kill { pid, confirm } => {
                    match process::kill(pid, confirm) {
                        Ok(report) => {
                            util::print_json(&report);
                            Ok(0)
                        }
                        Err(e) => {
                            util::print_json(&json!({
                                "schema": "cua-process-kill-v1",
                                "ok": false,
                                "pid": pid,
                                "error": e.to_string(),
                            }));
                            Ok(2)
                        }
                    }
                }
            },
            Cmd::Volume { level, mute, unmute } => {
                let result = if level.is_none() && !mute && !unmute {
                    volume::status()
                } else {
                    volume::set(level, if mute { Some(true) } else if unmute { Some(false) } else { None })
                };
                match result {
                    Ok(report) => {
                        util::print_json(&report);
                        Ok(0)
                    }
                    Err(e) => {
                        util::print_json(&json!({
                            "schema": "cua-volume-v1",
                            "ok": false,
                            "error": e.to_string(),
                        }));
                        Ok(1)
                    }
                }
            }
            Cmd::Aliases => {
                util::print_json(&aliases::list());
                Ok(0)
            }
            Cmd::Policy { input } => {
                let result = match input {
                    Some(p) => policy::set_input(&p),
                    None => Ok(policy::status()),
                };
                match result {
                    Ok(v) => {
                        util::print_json(&v);
                        Ok(0)
                    }
                    Err(e) => {
                        util::print_json(&json!({
                            "schema": "cua-policy-v1", "ok": false, "error": e.to_string()
                        }));
                        Ok(1)
                    }
                }
            }
            Cmd::State { window, depth, max_nodes, no_shot, out, diff, since, redact, patterns, raw, perception, detail, ocr_profile, deadline_ms, stream } => {
                // The settings app's 视觉布局检测 switch supplies the default:
                // when it is on, a plain `cua state` also runs the visual
                // pipeline (UIA tree + OCR/detector grounding). An explicit
                // --perception always wins; the switch defaults to OFF so a
                // stock install keeps the fast pure-UIA path and never touches
                // the 1.5 GB model set unless the user asked for it.
                let cfg_perception = util::load_config_json()
                    .get("perception_layout")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                let perception = perception.or(if cfg_perception {
                    Some(perception::types::Mode::Auto)
                } else {
                    None
                });
                if perception.is_some() || detail.is_some() || ocr_profile.is_some() || stream || deadline_ms.is_some() {
                    if diff || patterns || raw || since.is_some() {
                        bail!("--diff/--patterns/--raw/--since are not supported together with --perception yet; use the v1 state path");
                    }
                    if max_nodes != 2000 {
                        bail!("--max-nodes is only supported on the v1 UIA path, not with --perception");
                    }
                    let t = resolve_target(&window)?;
                    perception::pipeline::run(perception::pipeline::Request {
                        hwnd: t.info.hwnd,
                        window: target_json(&t),
                        depth,
                        mode: perception.unwrap_or(perception::types::Mode::Auto),
                        detail: detail.unwrap_or(perception::types::Detail::Balanced),
                        ocr_profile: ocr_profile.unwrap_or(perception::types::OcrProfile::PaddleOcr),
                        no_shot,
                        out,
                        stream,
                        deadline_ms,
                        redact,
                    })
                } else {
                    cmd_state(&window, depth, max_nodes, no_shot, out, diff, since.as_deref(), redact, patterns, raw)
                }
            }
            Cmd::Msaa { window } => {
                util::print_json(&msaa::dump(&window)?);
                Ok(0)
            }
            Cmd::Perception { op } => cmd_perception(op),
            Cmd::Shot { window, screen, region, max_size, max_pixels, jpeg, quality, out, b64 } => {
                cmd_shot(window, screen, region.as_deref(), max_size, max_pixels, jpeg, quality, &out, b64)
            }
            Cmd::Grounding { window, query } => cmd_grounding(&window, &query),
            Cmd::Find { window, name, role, aid, class, text, interactive, all, offscreen, limit, depth } => {
                cmd_find(&window, name, role, aid, class, text, interactive, all, offscreen, limit, depth)
            }
            Cmd::FindText { window, query, nth, click, double, record } => {
                cmd_find_text(&window, &query, nth, click, double, record)
            }
            Cmd::Advise { window } => cmd_advise(&window),
            Cmd::ElementAt { x, y } => cmd_element_at(x, y),
            Cmd::Cursor => cmd_cursor(),
            Cmd::Ocr { window, screen, file, max_lines, regex, backend, min_confidence } => {
                cmd_ocr(window, screen, file, max_lines, regex, &backend, min_confidence)
            }
            Cmd::Hover { window, index, x, y, shot_id, background, record } => {
                cmd_hover(window, index, x, y, shot_id, background, record)
            }
            Cmd::Click { window, index, locator, x, y, x_pct, y_pct, shot_id, right, middle, x1, x2, double, strategy, background, delivery, consume_shot, record, sandbox } => {
                let clicks = [right, middle, x1, x2].iter().filter(|b| **b).count();
                if clicks > 1 {
                    bail!("--right/--middle/--x1/--x2 are mutually exclusive");
                }
                let btn = if right {
                    input::ClickBtn::Right
                } else if middle {
                    input::ClickBtn::Middle
                } else if x1 {
                    input::ClickBtn::X1
                } else if x2 {
                    input::ClickBtn::X2
                } else {
                    input::ClickBtn::Left
                };
                if let Some(name) = locator {
                    if index.is_some() || x.is_some() || y.is_some() || x_pct.is_some() || y_pct.is_some() {
                        bail!("--locator cannot be combined with --index/--x/--y/--x-pct/--y-pct");
                    }
                    // A locator names an element of a window on the live desktop;
                    // inside the sandbox there is nothing to resolve it against.
                    if sandbox {
                        bail!("--locator cannot be combined with --sandbox: locators resolve against the live desktop");
                    }
                    return locator::click(&name, double, btn, background, &record);
                }
                cmd_click(window, index, x, y, x_pct, y_pct, shot_id, btn, double, &strategy, background, delivery, consume_shot, record, sandbox)
            }
            Cmd::Type { text, window, index, interval_ms, background, replace, submit, paste, verify, no_clipboard_restore, record, sandbox } => {
                cmd_type(&text, window, index, interval_ms, background, replace, submit, paste, verify, no_clipboard_restore, record, sandbox)
            }
            Cmd::Key { keys, window, confirm, background, raw, record, sandbox } => {
                cmd_key(&keys, window, confirm, background, raw, record, sandbox)
            }
            Cmd::Scroll { dx, dy, x, y, window, shot_id, background, record, sandbox } => {
                cmd_scroll(dx, dy, x, y, window, shot_id, background, record, sandbox)
            }
            Cmd::Drag { x1, y1, x2, y2, shot_id, background, record, sandbox } => {
                cmd_drag(x1, y1, x2, y2, shot_id, background, record, sandbox)
            }
            Cmd::DragPath { points, shot_id, start_delay, press_delay, step_delay, release_delay, record } => {
                cmd_drag_path(&points, shot_id, start_delay, press_delay, step_delay, release_delay, record)
            }
            Cmd::SetValue { window, index, locator, value, clear, record, sandbox } => {
                let v = if clear {
                    String::new()
                } else {
                    value.ok_or_else(|| anyhow!("--value or --clear required"))?
                };
                if let Some(name) = locator {
                    if window.is_some() || index.is_some() {
                        bail!("--locator cannot be combined with --window/--index");
                    }
                    if sandbox {
                        bail!("--locator cannot be combined with --sandbox: locators resolve against the live desktop");
                    }
                    return locator::set_value(&name, &v, clear, &record);
                }
                let window = window.ok_or_else(|| anyhow!("--window is required"))?;
                let index = index.ok_or_else(|| anyhow!("--index is required"))?;
                cmd_set_value(&window, index, &v, record, sandbox)
            }
            Cmd::GetValue { window, index, sandbox } => cmd_get_value(&window, index, sandbox),
            Cmd::SetText { window, index, text, verify, record, sandbox } => {
                cmd_set_text(&window, index, &text, verify, record, sandbox)
            }
            Cmd::Toggle { window, index, on, off, record, sandbox } => {
                cmd_toggle(&window, index, if on { Some(true) } else if off { Some(false) } else { None }, record, sandbox)
            }
            Cmd::Select { window, index, record, sandbox } => cmd_select(&window, index, record, sandbox),
            Cmd::SelectAdd { window, index, record, sandbox } => {
                cmd_select_many(&window, index, record, sandbox, true)
            }
            Cmd::SelectRemove { window, index, record, sandbox } => {
                cmd_select_many(&window, index, record, sandbox, false)
            }
            Cmd::Expand { window, index, record, sandbox } => cmd_expand(&window, index, record, sandbox),
            Cmd::Collapse { window, index, record, sandbox } => cmd_collapse(&window, index, record, sandbox),
            Cmd::Actions { window, index } => cmd_actions(&window, index),
            Cmd::ActionSchema { name } => cmd_action_schema(&name),
            Cmd::Action { window, index, name, argument, confirm, record } => {
                cmd_action(&window, index, &name, argument.as_deref(), confirm, record)
            }
            Cmd::SelectText { window, index, text, prefix, suffix, selection_type, record } => {
                cmd_select_text(
                    &window,
                    index,
                    &text,
                    prefix.as_deref(),
                    suffix.as_deref(),
                    &selection_type,
                    record,
                )
            }
            Cmd::SetRange { window, index, value, record, sandbox } => {
                cmd_set_range(&window, index, value, record, sandbox)
            }
            Cmd::GetRange { window, index, sandbox } => cmd_get_range(&window, index, sandbox),
            Cmd::Grid { window, index, row, col, invoke, max_cells } => {
                cmd_grid(&window, index, row, col, invoke, max_cells)
            }
            Cmd::Transform { window, index, move_to, size, zoom, record } => {
                cmd_transform(&window, index, move_to, size, zoom, record)
            }
            Cmd::Realize { window, index } => cmd_realize(&window, index),
            Cmd::Table { window, index, max_headers, sandbox } => {
                cmd_table(&window, index, max_headers, sandbox)
            }
            Cmd::FindItem { window, index, property, value, sandbox } => {
                cmd_find_item(&window, index, &property, &value, sandbox)
            }
            Cmd::Text { window, index, max_chars, depth, sandbox } => {
                cmd_text(&window, index, max_chars, depth, sandbox)
            }
            Cmd::ScrollItem { window, index, align_top, record, sandbox } => {
                cmd_scroll_item(&window, index, align_top, record, sandbox)
            }
            Cmd::Clipboard { op } => cmd_clipboard(op),
            Cmd::Launch { exe, aumid, args, cwd, no_clean_env, foreground, minimized, ack_existing, record, sandbox } => {
                match (exe, aumid) {
                    (Some(exe), None) => cmd_launch(&exe, args, cwd, !no_clean_env, !foreground, minimized, ack_existing, record, sandbox),
                    (None, Some(aumid)) => cmd_launch_aumid(&aumid, args, !foreground, ack_existing, record, sandbox),
                    _ => bail!("pass exactly one of --exe or --aumid"),
                }
            }
            Cmd::Open { name, foreground, ack_existing, record } => cmd_open(&name, !foreground, ack_existing, record),
            Cmd::Activate { window, record } => cmd_window_op(&window, "activate", record, false),
            Cmd::Minimize { window, record } => cmd_window_op(&window, "minimize", record, false),
            Cmd::Maximize { window, record } => cmd_window_op(&window, "maximize", record, false),
            Cmd::Restore { window, record } => cmd_window_op(&window, "restore", record, false),
            Cmd::Resize { window, width, height, x, y, record } => {
                cmd_resize(&window, width, height, x, y, record)
            }
            Cmd::Wait {
                window,
                gone,
                foreground,
                index,
                value,
                toggle,
                selected,
                expanded,
                enabled,
                timeout_ms,
                interval_ms,
            } => cmd_wait(
                &window,
                gone,
                foreground,
                index.map(|i| WaitElement { index: i, value, toggle, selected, expanded, enabled }),
                timeout_ms,
                interval_ms,
            ),
            Cmd::Close { window, confirm, record } => cmd_window_op(&window, "close", record, confirm),
            Cmd::Batch { file, continue_on_error, no_preflight, no_abort_on_mouse } => {
                let preflight = !no_preflight && !env_off("CUA_BATCH_PREFLIGHT");
                let abort_on_mouse = !no_abort_on_mouse && !env_off("CUA_BATCH_ABORT_ON_MOUSE");
                cmd_batch(&file, continue_on_error, preflight, abort_on_mouse)
            }
            Cmd::Plan { file, events, timeout_ms, dry_run, max_steps } => {
                plan::run(&plan::Options { file, events, timeout_ms, dry_run, max_steps })
            }
            Cmd::Python { file, code, repl, fresh, status, reset, timeout_ms, python, max_width } => {
                python_cell::run(python_cell::Args {
                    file,
                    code,
                    repl,
                    fresh,
                    status,
                    reset,
                    timeout_ms,
                    python,
                    max_width,
                })
            }
            Cmd::Host { op } => host::dispatch(op),
            Cmd::Daemon { op } => cli_host::dispatch(op),
            Cmd::Replay { name, verify } => cmd_replay(&name, verify),
            Cmd::Sandbox { op } => sandbox::dispatch(op),
            Cmd::Preview { op } => match op {
                PreviewOp::Serve => Ok(pointer::serve()),
                PreviewOp::Stop => Ok(pointer::stop()),
            },
            Cmd::Settings => cmd_settings(),
            Cmd::Session { op } => session::dispatch(op),
            Cmd::Viewer {
                interactive,
                width,
                height,
                pipe,
            } => session::cmd_viewer_native(interactive, width, height, pipe),
            Cmd::Agent { data_dir } => agent::run(data_dir),
            Cmd::Browser { rest } => browser::cmd_browser(&rest),
            Cmd::Edge {
                urls,
                fresh_profile,
                profile,
                automation,
                cdp,
                status,
                wait_ms,
                browser,
                import_passwords,
                no_import_passwords,
                pair,
            } => {
                edge::cmd_edge(edge::EdgeOptions {
                    urls,
                    fresh_profile,
                    profile,
                    automation,
                    cdp,
                    status,
                    wait_ms,
                    browser,
                    import_passwords: edge::consent_flag(import_passwords, no_import_passwords),
                    pair,
                })
            }
            Cmd::Rec { op } => match op {
                RecOp::Start { window, fps, out, max_seconds, quality } => {
                    rec::cmd_start(window, fps, out, max_seconds, quality)
                }
                RecOp::Stop { out, keep_frames } => rec::cmd_stop(out, keep_frames),
                RecOp::Cancel => rec::cmd_cancel(),
                RecOp::Status => rec::cmd_status(),
                RecOp::Capture { dir, fps, window, max_seconds, quality } => {
                    rec::cmd_capture(&dir, fps, window, max_seconds, quality)
                }
            },
        }
    })();
    let code = match r {
        Ok(code) => code,
        Err(e) => {
            eprintln!("error: {e:#}");
            1
        }
    };
    // Release the control overlay when this command is done. The host keeps
    // a 700 ms tail so a fast sequence does not strobe, but a frame left on
    // screen after the command no longer means "the agent is controlling".
    // Read-only commands never armed it in the first place.
    if !in_child {
        control::end();
    }
    if let Some(spec) = &pv {
        // settle the pre packet first (fast actions would otherwise exit
        // before the pre thread's send ran), then the post synchronously —
        // dispatch is about to return and main will exit
        if let Some(h) = &pre_emit {
            h.settle(std::time::Duration::from_millis(250));
        }
        pointer::emit_sync(pointer::post_from(spec, code == 0));
    }
    code
}

// ---------------- helpers ----------------

#[derive(Clone)]
pub(crate) struct Target {
    pub(crate) info: WinInfo,
    pub(crate) hwnd: windows::Win32::Foundation::HWND,
}

pub(crate) fn resolve_target(sel: &str) -> Result<Target> {
    let hwnd = if let Some(token) = sel.strip_prefix("handle:") {
        host::resolve_handle_hwnd(token)?
    } else {
        resolve_window(sel)?
    };
    let info = win::snapshot_window(hwnd).ok_or_else(|| anyhow!("cannot snapshot window"))?;
    Ok(Target { info, hwnd })
}

pub(crate) fn safety_gate(cfg: &SafetyConfig, t: &Target) -> Result<(), String> {
    util::check_target_allowed(cfg, t.info.pid, t.info.hwnd)
}

fn require_shot_id(cfg: &SafetyConfig, shot_id: &Option<String>, target: &Target) -> Result<(), String> {
    if !cfg.require_shot_id_for_coords {
        return Ok(());
    }
    check_shot_id(shot_id.as_deref(), target.hwnd)
}

/// Freshness half of the screenshotId guard (no target window needed).
///
/// Two ways to be fresh:
///   * an exact match with the id of the last observation, or
///   * an observation younger than the TTL (`CUA_SHOT_TTL_MS`, 10 s default).
/// The second path is what lets an agent take a capture once and then run a
/// short click/type/key sequence against it, instead of paying a capture round
/// trip before every pointer action. The window-scope and geometry checks still
/// run, so a moved window or a different target still refuses.
pub fn check_shot_fresh(shot_id: Option<&str>) -> Result<(), String> {
    let last = util::load_last_state().ok_or_else(|| {
        "coordinate action refused: no fresh observation — run 'cua state'/'cua shot' first"
            .to_string()
    })?;
    let expected = last["state_id"].as_str().unwrap_or("");
    let got = shot_id.unwrap_or("");
    if !expected.is_empty() && got == expected {
        return Ok(());
    }
    let ttl = util::shot_ttl_ms();
    let age = util::last_state_age_ms().unwrap_or(u64::MAX);
    if ttl > 0 && age <= ttl {
        return Ok(());
    }
    Err(format!(
        "coordinate action refused: stale or missing shot_id (got '{}', expected fresh id from last observation; the last observation is {} ms old, TTL is {} ms)",
        got,
        if age == u64::MAX {
            "unknown".to_string()
        } else {
            age.to_string()
        },
        ttl
    ))
}

/// Freshness guard, scoped to the observation's window: a fresh screen
/// capture (hwnd 0) covers any point; a window capture only covers that window.
pub fn check_shot_id(shot_id: Option<&str>, target_hwnd: windows::Win32::Foundation::HWND) -> Result<(), String> {
    check_shot_fresh(shot_id)?;
    let last = util::load_last_state().unwrap_or(Value::Null);
    let observed = last["hwnd"].as_i64().unwrap_or(0);
    if observed != 0 {
        let a = win::root_window(windows::Win32::Foundation::HWND(observed as *mut _));
        let b = win::root_window(target_hwnd);
        if a.0 != b.0 {
            return Err(format!(
                "coordinate action refused: the last observation was for hwnd {:#x}, but the target is hwnd {:#x} — re-observe the target window (shot_id is scoped to its window; screen captures cover any point)",
                observed, b.0 as isize
            ));
        }
    }
    check_shot_geom(target_hwnd)?;
    Ok(())
}

/// Third staleness dimension: the window may still be the same and the shot_id
/// still fresh, but if the window moved/resized between observation and action
/// every coordinate from that observation is off. Compare the recorded rect.
pub fn check_shot_geom(target_hwnd: windows::Win32::Foundation::HWND) -> Result<(), String> {
    let last = util::load_last_state().unwrap_or(Value::Null);
    let Some(g) = last.get("geom").and_then(|v| v.as_array()) else {
        return Ok(());
    };
    if g.len() != 4 {
        return Ok(());
    }
    let expect: Vec<i32> = g.iter().filter_map(|v| v.as_i64()).map(|v| v as i32).collect();
    let Some(info) = win::snapshot_window(win::root_window(target_hwnd)) else {
        return Ok(());
    };
    let cur = info.rect;
    if cur != [expect[0], expect[1], expect[2], expect[3]] {
        return Err(format!(
            "coordinate action refused: window geometry changed since the observation (observed [x={}, y={}, w={}, h={}], now [x={}, y={}, w={}, h={}]) — re-observe with 'cua shot'",
            expect[0], expect[1], expect[2], expect[3], cur[0], cur[1], cur[2], cur[3]
        ));
    }
    Ok(())
}

fn target_json(t: &Target) -> Value {
    json!({
        "hwnd": t.info.hwnd,
        "title": t.info.title,
        "class": t.info.class,
        "pid": t.info.pid,
        "process": t.info.process,
        "rect": t.info.rect,
    })
}

/// Map a refusal/failure message to a concrete next step.
/// Only matches wording this crate emits itself, so it cannot misfire on
/// third-party error text.
fn default_suggestion(detail: &str) -> Option<String> {
    let s = |t: &str| Some(t.to_string());
    if detail.contains("window geometry changed") {
        return s("re-observe with 'cua shot' before retrying the coordinate action");
    }
    if detail.contains("stale or missing shot_id") {
        return s("run 'cua state' or 'cua shot' first, then retry with the new --shot-id");
    }
    if detail.contains("refusing physical input at") || detail.contains("not the target") {
        return s("bring the target window to the front, or use --background / an a11y action");
    }
    if detail.contains("focus moved away") {
        return s("re-focus the target (or use --background) and retry");
    }
    if detail.contains("does not support UIA") {
        return s("use a different action for this element, or strategy=auto to allow the pixel/message fallback");
    }
    if detail.contains("ambiguous:") {
        return s("re-observe after the UI settles, then target an element index from the fresh observation");
    }
    if detail.contains("WINDOW_MINIMIZED") {
        return s("restore the window first; neither WGC nor PrintWindow captures a minimized window");
    }
    None
}

/// Modal/self-target guards apply to desktop actions, not to process launch or
/// clipboard-only commands (which carry a foreground target for bookkeeping).
fn target_guards_apply(cmd: &str) -> bool {
    !matches!(cmd, "launch" | "open" | "clipboard")
}

fn target_refusal(cmd: &str, t: &Target) -> Option<ActionRefusal> {
    if !target_guards_apply(cmd) {
        return None;
    }
    modal_refusal(t).or_else(|| self_target_refusal(t))
}

/// A modal dialog has disabled the target window. Input aimed at the disabled
/// owner would go nowhere (or into the dialog by z-order accident).
fn modal_refusal(t: &Target) -> Option<ActionRefusal> {
    if t.hwnd.is_invalid() || t.info.hwnd == 0 {
        return None;
    }
    if std::env::var("CUA_ALLOW_MODAL").as_deref() == Ok("1") {
        return None;
    }
    let (popup, detail) = win::blocking_modal(t.hwnd)?;
    let mut r = ActionRefusal::new("MODAL_BLOCKED", detail).with_suggestion(
        "dismiss the modal, or target the dialog itself with --window hwnd:<modal hwnd> (CUA_ALLOW_MODAL=1 bypasses this check)",
    );
    if !popup.is_invalid() {
        r = r.with_extra("modal_hwnd", json!(popup.0 as isize));
    }
    Some(r)
}

/// Never drive the MCP client that spawned this server (or an explicitly
/// protected PID) unless the caller opts in. The agent's own chat window is the
/// classic accidental target: typing into it can send half-written prompts.
fn self_target_refusal(t: &Target) -> Option<ActionRefusal> {
    if t.info.pid == 0 || util::allow_self_target() {
        return None;
    }
    if !util::protected_pids().contains(&t.info.pid) {
        return None;
    }
    Some(
        ActionRefusal::new(
            "SELF_TARGET_BLOCKED",
            format!(
                "window '{}' (hwnd {:#x}, pid {}) belongs to the MCP host/protected process; refusing to drive it",
                t.info.title, t.info.hwnd, t.info.pid
            ),
        )
        .with_suggestion(
            "target the application window instead; set CUA_ALLOW_SELF_TARGET=1 (or CUA_PROTECTED_PIDS) only if this is intentional",
        ),
    )
}

/// Everything the pre-dispatch checks learned, kept so the receipt can state
/// it without re-reading the consent store or the activity clock.
struct PreDispatch {
    consent: Option<consent::Check>,
    admission: Option<admission::Admission>,
    watch: Option<Value>,
    recovered: usize,
}

/// Consent, held-input recovery, the quiet-window gate, and the window watch,
/// in that order. Runs before the input lease is taken: waiting for the user to
/// stop typing while holding the desktop lease would block every other cua
/// process for the length of their sentence.
fn pre_dispatch(req: &ActionRequest, t: &Target) -> Result<PreDispatch, ActionRefusal> {
    let consent = consent::check(&t.info);
    if let Some((code, detail)) = consent.refused() {
        let refusal = ActionRefusal::new(code, detail)
            .with_extra("app", json!(consent.id))
            .with_extra("app_label", json!(consent.label))
            .with_extra("consent_mode", json!(consent.mode.as_str()))
            .with_suggestion(format!(
                "cua consent allow \"{}\" — or cua consent mode off to disable app approval",
                consent.id
            ));
        return Err(refusal);
    }
    let consent = if consent.mode == consent::Mode::Off {
        None
    } else {
        Some(consent)
    };
    let recovered = input::recover_stale_held().map_err(|e| {
        ActionRefusal::new(
            "held_release_failed",
            format!("a previous cua process left input pressed and it could not be released: {e:#}"),
        )
        .with_suggestion("release the key/button manually (or run cua held release) and retry")
    })?;
    let admission = admission::gate(&req.cmd, req.input_mode)?;
    let watch = watch::probe(t.info.hwnd, t.info.pid, &t.info.title);
    Ok(PreDispatch {
        consent,
        admission,
        watch,
        recovered,
    })
}

/// The input lease and the quiet re-check that follows it. `guarded_action_req`
/// and the actions that print their own receipt share this, so a second entry
/// point cannot take the lease and skip the re-check (or the reverse).
fn acquire_lane(
    req: &ActionRequest,
    t: &Target,
    pre_ctx: Option<&PreDispatch>,
) -> Result<Option<lease::Lease>, ActionRefusal> {
    let mut guard: Option<lease::Lease> = None;
    let mut lease_error: Option<ActionRefusal> = None;
    if lease::applies() {
        match lease::acquire_for(&req.cmd, lease::ACTION_TTL, t.info.hwnd) {
            Ok(g) => guard = Some(g),
            Err(lease::LeaseError::Busy(h)) => {
                lease_error = Some(
                    ActionRefusal::new(
                        "BUSY",
                        format!(
                            "desktop input is busy: '{}' (pid {}, session {}, since {})",
                            h.cmd, h.pid, h.session, h.since
                        ),
                    )
                    .with_suggestion(
                        "another cua session is driving the desktop; wait for it, or use cua child/sandbox for parallel work",
                    ),
                );
            }
            Err(lease::LeaseError::Io(e)) => {
                lease_error = Some(ActionRefusal::new(
                    "lease_unavailable",
                    format!("input lease unavailable: {e}; set CUA_NO_INPUT_LEASE=1 to bypass"),
                ));
            }
        }
    }
    if lease_error.is_none() {
        if let Some(a) = pre_ctx.and_then(|c| c.admission.as_ref()) {
            if !admission::still_quiet(a) {
                lease_error = Some(
                    ActionRefusal::new(
                        "USER_ACTIVE",
                        "the user resumed typing while cua waited for the input lease",
                    )
                    .with_suggestion("retry when the desktop is quiet, or use --background / cua child"),
                );
            }
        }
    }
    match lease_error {
        Some(r) => Err(r),
        None => Ok(guard),
    }
}
/// Run an action with receipt + optional recording. Returns exit code.
pub(crate) fn guarded_action<F>(
    cmd_name: &str,
    argv: Vec<String>,
    record: &Option<String>,
    target_of: impl Fn() -> Result<Target>,
    pre: impl Fn(&SafetyConfig, &Target) -> Result<(), String>,
    f: F,
) -> Result<i32>
where
    F: FnOnce(&Target) -> Result<(String, Option<String>)>,
{
    guarded_action_req(
        ActionRequest::new(cmd_name, argv, record, InputMode::Auto),
        target_of,
        pre,
        f,
    )
}

/// Typed variant: the input mode is an explicit part of the request instead of a
/// pair of booleans/strings interpreted differently by each command.
fn guarded_action_req<F, R>(
    req: ActionRequest,
    target_of: impl Fn() -> Result<Target>,
    pre: impl Fn(&SafetyConfig, &Target) -> Result<(), String>,
    f: F,
) -> Result<i32>
where
    F: FnOnce(&Target) -> Result<R>,
    R: Into<ActionReport>,
{
    let started = std::time::Instant::now();
    let foreground_before = win::foreground_hwnd();
    let cfg = util::load_config();
    let mut report: Option<ActionReport> = None;
    let mut refusal: Option<ActionRefusal> = None;
    let mut pre_ctx: Option<PreDispatch> = None;
    // Held until this action finishes; Drop releases the desktop for the next
    // session. Declared here so the guard outlives the `f` call below.
    let mut _lease_guard: Option<lease::Lease> = None;
    let (target, outcome) = match target_of() {
        Err(e) => (Value::Null, ActionOutcome::failed(format!("{e}"))),
        Ok(t) => {
            let tj = target_json(&t);
            // Revision guard: if the caller pinned the tree it saw, make sure the
            // tree is still that tree before any input is delivered. A stale pin
            // is a refusal, not a silent retry against moved UI.
            let stale = match util::revision_override() {
                Some(expected) => match util::state_fingerprint(t.info.hwnd) {
                    Ok(current) if current == expected => None,
                    Ok(current) => Some(
                        ActionRefusal::new(
                            "stale_revision",
                            format!("window tree changed since revision {expected} (now {current})"),
                        )
                        .with_extra("expected_revision", json!(expected))
                        .with_extra("current_revision", json!(current))
                        .with_suggestion("re-read cua state and retry with the new --revision"),
                    ),
                    Err(e) => Some(
                        ActionRefusal::new(
                            "revision_unavailable",
                            format!("cannot read window revision: {e:#}"),
                        )
                        .with_suggestion("drop --revision or retry after the window is readable"),
                    ),
                },
                None => None,
            };
            if let Some(r) = stale {
                refusal = Some(r.clone());
                (tj, ActionOutcome::refused(r.detail))
            } else if let Some(r) = target_refusal(&req.cmd, &t) {
                let outcome = ActionOutcome::refused(r.detail.clone());
                refusal = Some(r);
                (tj, outcome)
            } else if let Err(reason) = pre(&cfg, &t) {
                (tj, ActionOutcome::refused(reason))
            } else if let Err(r) = pre_dispatch(&req, &t).map(|ctx| pre_ctx = Some(ctx)) {
                let outcome = ActionOutcome::refused(r.detail.clone());
                refusal = Some(r);
                (tj, outcome)
            } else {
                let mut lease_error: Option<ActionRefusal> = None;
                match acquire_lane(&req, &t, pre_ctx.as_ref()) {
                    Ok(guard) => _lease_guard = guard,
                    Err(r) => lease_error = Some(r),
                }
                if let Some(r) = lease_error {
                    let outcome = ActionOutcome::refused(r.detail.clone());
                    refusal = Some(r);
                    (tj, outcome)
                } else {
                    // Optional post-action evidence: baseline capture right
                    // before dispatch, diff right after. Taken here so it sits
                    // inside the same lease and target as the action.
                    let effect_probe = if util::verify_effect() {
                        Some(effect::begin(t.hwnd))
                    } else {
                        None
                    };
                    let dispatch_start = effect_probe.as_ref().map(|_| std::time::Instant::now());
                    match f(&t) {
                        Ok(result) => {
                            let dispatch_us = dispatch_start.map(|t| t.elapsed().as_micros());
                            let mut r: ActionReport = result.into();
                            if let Some(probe) = effect_probe {
                                let evidence = match probe {
                                    Ok(p) => p.finish(dispatch_us.unwrap_or_default()),
                                    Err(reason) => json!({"verdict": "unverifiable", "reason": reason}),
                                };
                                attach_effect_evidence(&mut r, evidence);
                            }
                            let outcome = ActionOutcome {
                                status: if r.failed {
                                    action::OutcomeStatus::Failed
                                } else {
                                    action::OutcomeStatus::Ok
                                },
                                dispatched: r.dispatched.unwrap_or(!r.failed),
                                detail: r.detail.clone(),
                                state_id: r.state_id.clone(),
                            };
                            report = Some(r);
                            (tj, outcome)
                        }
                        Err(e) => match e.downcast_ref::<ActionRefusal>() {
                            Some(r) => {
                                let outcome = ActionOutcome::refused(r.detail.clone());
                                refusal = Some(r.clone());
                                (tj, outcome)
                            }
                            None => match e.downcast_ref::<crate::uia::InvokeTimeout>() {
                                Some(t) if t.retry_safe => {
                                    let r = ActionRefusal::new("uia_invoke_timeout", format!("{t}"))
                                        .with_suggestion(
                                            "the element was located but invocation never started; re-observe and retry",
                                        );
                                    let outcome = ActionOutcome::refused(r.detail.clone());
                                    refusal = Some(r);
                                    (tj, outcome)
                                }
                                Some(t) => {
                                    // The click may have landed before the provider blocked.
                                    let r = ActionReport::new(format!("{t}"), None)
                                        .failed_after_dispatch(
                                            "uia_invoke_timeout",
                                            "the element may have been invoked; re-observe before retrying",
                                        );
                                    let outcome = ActionOutcome {
                                        status: action::OutcomeStatus::Failed,
                                        dispatched: true,
                                        detail: r.detail.clone(),
                                        state_id: None,
                                    };
                                    report = Some(r);
                                    (tj, outcome)
                                }
                                None => (tj, ActionOutcome::failed(format!("{e:#}"))),
                            },
                        },
                    }
                }
            }
        }
    };
    if let Some(ctx) = pre_ctx.as_ref() {
        let mut extras = serde_json::Map::new();
        if let Some(c) = &ctx.consent {
            extras.insert("consent".into(), c.to_json());
        }
        if let Some(a) = &ctx.admission {
            extras.insert("admission".into(), a.to_json());
        }
        if let Some(w) = &ctx.watch {
            extras.insert("window_activity".into(), w.clone());
        }
        if ctx.recovered > 0 {
            extras.insert("held_recovered".into(), json!(ctx.recovered));
        }
        if let Some(r) = refusal.as_mut() {
            for (k, v) in extras {
                r.extra.entry(k).or_insert(v);
            }
        } else if let Some(r) = report.as_mut() {
            for (k, v) in extras {
                r.extra.entry(k).or_insert(v);
            }
        }
    }
    let mut receipt = Receipt::new(&req.cmd);
    receipt.target = target;
    receipt.input_mode = Some(req.input_mode.as_str().to_string());
    receipt.delivery = Some(req.delivery.as_str().to_string());
    let inferred_delivery = if req.input_mode.is_background() {
        "background"
    } else if req.input_mode.is_a11y_only() {
        "a11y"
    } else if req.delivery.is_background() {
        "background"
    } else {
        "foreground"
    };
    receipt.actual_delivery = report
        .as_ref()
        .and_then(|r| r.actual_delivery.clone())
        .or_else(|| refusal.as_ref().map(|_| inferred_delivery.to_string()))
        .or_else(|| Some(inferred_delivery.to_string()));
    receipt.route = report
        .as_ref()
        .and_then(|r| r.route.clone())
        .or_else(|| refusal.as_ref().and_then(|r| r.route.clone()));
    receipt.effect = report.as_ref().and_then(|r| r.effect.clone());
    receipt.code = refusal
        .as_ref()
        .map(|r| r.code.clone())
        .or_else(|| report.as_ref().and_then(|r| r.code.clone()));
    receipt.suggestion = refusal
        .as_ref()
        .and_then(|r| r.suggestion.clone())
        .or_else(|| report.as_ref().and_then(|r| r.suggestion.clone()));
    if let Some(r) = report.as_ref() {
        for (k, v) in &r.extra {
            receipt.extra.insert(k.clone(), v.clone());
        }
    }
    if let Some(r) = refusal.as_ref() {
        for (k, v) in &r.extra {
            receipt.extra.insert(k.clone(), v.clone());
        }
    }
    outcome.apply(&mut receipt);
    if receipt.dispatched {
        receipt.foreground_changed =
            Some(win::foreground_hwnd().0 as isize != foreground_before.0 as isize);
    }
    receipt.outcome = Some(classify_outcome(&receipt).to_string());
    // A physical Esc during a real-input sequence stops the remaining steps.
    // The status stays failed (part of the gesture may have landed), but the
    // flag and code tell the caller this was the user, not a broken target.
    if input::take_user_interrupted() {
        receipt.interrupted_by_user = true;
        receipt.code = Some("interrupted_by_user".into());
        receipt.suggestion = Some("user pressed Esc — stop and ask before retrying".into());
    }
    // A refused/failed action should tell the caller what to do next. The prefixes
    // are cua's own stable wording, so this is mapping rather than guessing.
    if receipt.status != "ok" && receipt.suggestion.is_none() {
        receipt.suggestion = default_suggestion(receipt.detail.as_deref().unwrap_or(""));
    }
    // A failed action often means Windows refused cross-integrity UIA or input.
    // Record the target/foreground/self permission facts so the caller can fix
    // the cause instead of retrying blind, and make the fix the suggestion.
    if receipt.status != "ok" && !receipt.interrupted_by_user {
        if let Some(ctx) = perm::context_for_target(&receipt.target) {
            let reason = ctx["diagnosis"].as_str().unwrap_or("ok").to_string();
            if reason != "ok" {
                receipt.suggestion = Some(
                    ctx["advice"]
                        .as_str()
                        .unwrap_or("check cua perm for the target's integrity level")
                        .to_string(),
                );
            }
            receipt.extra.insert("permission_context".into(), ctx);
        }
    }
    if receipt.status == "ok" && req.consume_shot {
        util::consume_last_state();
    }
    // The post-action fingerprint is only consumed by `--record`. Computing it
    // on every success walks the whole tree again; on a busy target that walk
    // can block for seconds after the input already landed. Recorded actions
    // get a bounded walk instead.
    let mut sig_after: Option<String> = None;
    if receipt.status == "ok" && req.record.is_some() {
        if let Some(h) = receipt.target.get("hwnd").and_then(|h| h.as_i64()) {
            let timeout_ms = std::env::var("CUA_SIG_TIMEOUT_MS")
                .ok()
                .and_then(|v| v.trim().parse::<u64>().ok())
                .unwrap_or(1500)
                .clamp(100, 30_000);
            match util::state_fingerprint_bounded(
                h as isize,
                std::time::Duration::from_millis(timeout_ms),
            ) {
                Ok(s) => sig_after = Some(s),
                Err(e) => {
                    receipt.extra.insert("sig_timeout".into(), json!(true));
                    eprintln!("warning: {e}; recording has no post-action fingerprint");
                }
            }
        }
    }
    receipt.elapsed_ms = Some(started.elapsed().as_millis());
    let receipt = util::finish_action(&req.meta(), receipt, sig_after.as_deref());
    receipt.print();
    Ok(receipt.exit_code())
}

fn attach_effect_evidence(report: &mut ActionReport, mut evidence: Value) {
    // The flattened extras must never overwrite the schema's string effect.
    if report.effect.is_none() {
        report.effect = evidence["verdict"].as_str().map(str::to_owned);
        evidence["pixel_only"] = json!(true);
    }
    report.extra.insert("effect_evidence".into(), evidence);
}

fn classify_outcome(r: &Receipt) -> &'static str {
    match (r.status.as_str(), r.verification.as_str()) {
        ("refused", _) => "refused",
        ("ok", "passed") => "confirmed",
        ("ok", "failed") => "partial",
        // An animation can change pixels without completing the requested
        // action. Preserve independent semantic verification above.
        ("ok", _) if r.effect.as_deref() == Some("verified") && r.extra.get("effect_evidence").is_some_and(|e| e["pixel_only"] == true)
            => "unverifiable",
        ("ok", _) if r.effect.as_deref() == Some("verified") => "confirmed",
        ("ok", _) if r.effect.as_deref() == Some("suspected_noop") => "suspected_noop",
        ("ok", _) if !r.dispatched => "suspected_noop",
        ("ok", _) => "unverifiable",
        (_, _) if r.dispatched => "partial",
        _ => "suspected_noop",
    }
}

fn strip_record_args(args: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let mut skip = false;
    for a in args {
        if skip {
            skip = false;
            continue;
        }
        if a == "--record" {
            skip = true;
            continue;
        }
        if a.starts_with("--record=") {
            continue;
        }
        out.push(a.clone());
    }
    out
}

fn record_argv(record: &Option<String>) -> Vec<String> {
    if record.is_none() {
        return Vec::new();
    }
    // store argv without exe path and without the --record <name> pair so replay does not re-record
    strip_record_args(&std::env::args().skip(1).collect::<Vec<_>>())
}

/// Sandbox actions print their own receipt, so `guarded_action` never sees them.
/// Record the original argv here instead of silently dropping `--record`.
fn sandbox_recorded(code: i32, cmd: &str, record: &Option<String>) -> Result<i32> {
    if code == 0 && record.is_some() {
        let meta = util::ActionMeta::new(cmd, record_argv(record), record);
        let r = Receipt::new(cmd).ok(json!({"desktop": "cua-sandbox"}), "sandbox action");
        let r = util::finish_action(&meta, r, None);
        if r.evidence == "incomplete" {
            eprintln!("warning: {}", r.detail.clone().unwrap_or_default());
        }
    }
    Ok(code)
}

// ---------------- observation commands ----------------

fn mode_status(cfg: &SafetyConfig, changed: Option<bool>) -> Value {
    let mode = if cfg.full_mode { PolicyMode::Full } else { PolicyMode::Standard };
    let mut out = json!({
        "tool": "cua",
        "cmd": "mode",
        "mode": mode.as_str(),
        "full_mode": cfg.full_mode,
        "deny_processes_enforced": !cfg.full_mode,
        "deny_processes": cfg.deny_processes,
        "config_path": util::config_path().to_string_lossy(),
    });
    if let Some(c) = changed {
        out["changed"] = json!(c);
    }
    if cfg.full_mode {
        out["warning"] = json!("every application is allowed; coordinate-shot, close/alt+f4 confirm and Windows-key guards still apply");
    }
    out
}

fn cmd_mode(mode: Option<PolicyMode>, confirm: bool) -> Result<i32> {
    let current = util::load_config();
    let Some(target) = mode else {
        util::print_json(&mode_status(&current, None));
        return Ok(0);
    };
    let enable = matches!(target, PolicyMode::Full);
    if enable && !confirm {
        let out = json!({
            "tool": "cua",
            "cmd": "mode",
            "status": "refused",
            "mode": "standard",
            "detail": "switching to full mode requires --confirm: cua mode full --confirm",
        });
        util::print_json(&out);
        return Ok(2);
    }
    let changed = current.full_mode != enable;
    util::set_full_mode(enable)?;
    let cfg = util::load_config();
    util::print_json(&mode_status(&cfg, Some(changed)));
    Ok(0)
}

fn cmd_check() -> Result<i32> {
    let (vx, vy, vw, vh, pw, ph) = win::screen_metrics();
    let elevated = win::is_elevated();
    let uia_ok = uia::automation().is_ok();
    let recordings = std::fs::read_dir(util::ensure_data_dir().join("recordings"))
        .map(|d| d.count())
        .unwrap_or(0);
    let cfg = util::load_config();
    let (cx, cy) = input::cursor_pos();
    let browser_port = browser::port();
    let browser_daemon = browser::daemon_alive();
    let out = json!({
        "tool": "cua",
        "version": env!("CARGO_PKG_VERSION"),
        "platform": "windows",
        "elevated": elevated,
        "uia": if uia_ok { "ok" } else { "unavailable" },
        "screen": {"virtual": [vx, vy, vw, vh], "primary": [pw, ph]},
        "cursor": [cx, cy],
        "sandbox": sandbox::status(),
        "browser": {"backend": "browser", "port": browser_port, "daemon": browser_daemon},
        "safety": {
            "mode": if cfg.full_mode { "full" } else { "standard" },
            "full_mode": cfg.full_mode,
            "deny_processes_enforced": !cfg.full_mode,
            "deny_processes": cfg.deny_processes,
            "require_shot_id_for_coords": cfg.require_shot_id_for_coords,
            "levels": cfg.levels,
        },
        "receipt_schema": util::RECEIPT_SCHEMA,
        "data_dir": util::data_dir().to_string_lossy(),
        "config_path": util::config_path().to_string_lossy(),
        "session": util::session(),
        "recordings": recordings,
    });
    util::print_json(&out);
    Ok(0)
}

fn cmd_app_get(window: Option<&str>) -> Result<i32> {
    let v = object_request(json!({
        "op": "app_get",
        "window": window.unwrap_or(""),
    }))?;
    Ok(object_exit(&v))
}

fn cmd_app_window(window: Option<&str>) -> Result<i32> {
    let v = object_request(json!({
        "op": "app_window",
        "window": window.unwrap_or(""),
    }))?;
    Ok(object_exit(&v))
}

fn cmd_app_windows(app: &str) -> Result<i32> {
    let v = object_request(json!({"op": "app_windows", "app": app}))?;
    Ok(object_exit(&v))
}

fn cmd_app_handles(release: Option<&str>, clear: bool) -> Result<i32> {
    let request = if clear {
        json!({"op": "handles", "clear": true})
    } else if let Some(token) = release {
        json!({"op": "handles", "release": token})
    } else {
        json!({"op": "handles"})
    };
    let v = object_request(request)?;
    Ok(object_exit(&v))
}

/// Send a control-host request. Unlike an ordinary CLI call, app/window
/// handles must live in the host: a per-call process would forget them.
fn object_request(request: Value) -> Result<Value> {
    let info = host::ensure_host()?;
    host::request(&info, &request, std::time::Duration::from_secs(8))
}

fn object_exit(v: &Value) -> i32 {
    util::print_json(v);
    if v.get("ok").and_then(Value::as_bool).unwrap_or(false) {
        0
    } else {
        1
    }
}

fn cmd_perm(window: Option<String>, pid: Option<u32>) -> Result<i32> {
    let (target_pid, target_window) = if let Some(p) = pid {
        (p, Value::Null)
    } else {
        let t = match &window {
            Some(sel) => resolve_target(sel)?,
            None => {
                let h = win::foreground_hwnd();
                let info = win::snapshot_window(h).ok_or_else(|| anyhow!("no foreground window"))?;
                Target { info, hwnd: h }
            }
        };
        (t.info.pid, target_json(&t))
    };
    let executor_pid = crate::cli_host::resident_pid().unwrap_or_else(std::process::id);
    let mut out = perm::context_with_self(target_pid, executor_pid);
    out["schema"] = json!("cua-permission-v1");
    if !target_window.is_null() {
        out["window"] = target_window;
    }
    out["elevated"] = out["self"]["elevated"].clone();
    out["cli_elevated"] = json!(win::is_elevated());
    util::print_json(&out);
    Ok(if out["diagnosis"].as_str() == Some("ok") { 0 } else { 3 })
}

fn cmd_apps(all: bool, launchable: bool) -> Result<i32> {
    if launchable {
        let apps = startapps::list()?;
        util::print_json(&json!({
            "schema": "cua-apps-v1",
            "launchable": apps,
            "count": apps.len(),
        }));
        return Ok(0);
    }
    let wins = win::list_windows(all);
    let fg = win::foreground_hwnd();
    let fg_info = win::snapshot_window(fg);
    // Per-window reachability: agents should see UIPI blocks in the inventory
    // instead of learning them from a failed action. Tokens are cached per pid.
    let me = perm::process(std::process::id());
    let mut perm_cache: std::collections::HashMap<u32, Value> = std::collections::HashMap::new();
    let host_pid = util::mcp_host_pid();
    let mut win_json: Vec<Value> = Vec::with_capacity(wins.len());
    for w in wins {
        let target = perm_cache
            .entry(w.pid)
            .or_insert_with(|| if w.pid == 0 { json!({}) } else { perm::process(w.pid) });
        let uipi = if w.pid == 0 {
            "unknown"
        } else {
            match perm::blocked_reason(target, &me) {
                None => "ok",
                // Denied query means "cannot prove either way", not "blocked".
                Some("target_process_denied") => "unknown",
                Some(_) => "blocked",
            }
        };
        let mut wj = serde_json::to_value(&w).unwrap_or(Value::Null);
        wj["uipi"] = json!(uipi);
        wj["integrity"] = target["integrity"].clone();
        wj["elevated"] = target["elevated"].clone();
        if host_pid == Some(w.pid) {
            wj["mcp_host"] = json!(true);
        }
        win_json.push(wj);
    }
    let mut v = json!({
        "count": win_json.len(),
        "foreground_hwnd": fg.0 as isize,
        "foreground_title": fg_info.map(|w| w.title),
        "windows": win_json,
    });
    // Brief is an agent view, not a change to `cua apps --all`: keep only
    // visible, named top-level windows (or the foreground one) so Explorer
    // helper HWNDs do not drown the useful list.
    if util::brief_enabled() && !all {
        if let Some(arr) = v["windows"].as_array_mut() {
            arr.retain(|w| {
                w["visible"].as_bool().unwrap_or(true)
                    && (!w["title"].as_str().unwrap_or("").is_empty()
                        || w["foreground"].as_bool().unwrap_or(false))
            });
            v["count"] = json!(arr.len());
        }
    }
    util::print_json(&v);
    Ok(0)
}

fn node_key(ctype: &str, name: &str, class: &str, rect: [i32; 4]) -> String {
    format!(
        "{}\u{1}{}\u{1}{}\u{1}{},{},{},{}",
        ctype, name, class, rect[0], rect[1], rect[2], rect[3]
    )
}

fn node_key_json(n: &Value) -> Option<String> {
    let rect = n["rect"].as_array()?;
    let r: Vec<i32> = rect.iter().filter_map(|v| v.as_i64().map(|x| x as i32)).collect();
    if r.len() != 4 {
        return None;
    }
    Some(node_key(
        n["type"].as_str().or(n["ctype"].as_str()).unwrap_or(""),
        n["name"].as_str().unwrap_or(""),
        n["class"].as_str().unwrap_or(""),
        [r[0], r[1], r[2], r[3]],
    ))
}

/// Multiset diff between the previous observation of a window and the current tree:
/// added/removed (type|name) counts plus value changes keyed on type+name+class+rect.
pub(crate) fn diff_trees(prev_elems: &[Value], nodes: &[uia::Node], redact: bool) -> Value {
    let mut cur_counts: std::collections::BTreeMap<String, usize> =
        std::collections::BTreeMap::new();
    for n in nodes.iter() {
        *cur_counts
            .entry(format!("{}|{}", n.ctype, n.name))
            .or_insert(0) += 1;
    }
    let mut prev_counts: std::collections::BTreeMap<String, usize> =
        std::collections::BTreeMap::new();
    for n in prev_elems.iter() {
        *prev_counts
            .entry(format!(
                "{}|{}",
                n["type"].as_str().or(n["ctype"].as_str()).unwrap_or(""),
                n["name"].as_str().unwrap_or("")
            ))
            .or_insert(0)
            += 1;
    }
    let mut added: Vec<String> = Vec::new();
    let mut removed: Vec<String> = Vec::new();
    let mut added_n = 0usize;
    let mut removed_n = 0usize;
    for (k, c) in &cur_counts {
        let pc = prev_counts.get(k).copied().unwrap_or(0);
        if *c > pc {
            added_n += c - pc;
            added.push(format!("{k} x{c}"));
        }
    }
    for (k, c) in &prev_counts {
        let cc = cur_counts.get(k).copied().unwrap_or(0);
        if *c > cc {
            removed_n += c - cc;
            removed.push(format!("{k} x{c}"));
        }
    }
    let mut prev_values: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    for n in prev_elems {
        if let Some(key) = node_key_json(n) {
            prev_values.insert(key, n["value"].as_str().unwrap_or("").to_string());
        }
    }
    let mut value_changes = 0usize;
    let mut examples_values: Vec<Value> = Vec::new();
    if !redact {
        for n in nodes {
            let key = node_key(&n.ctype, &n.name, &n.class, n.rect);
            if let Some(pv) = prev_values.get(&key) {
                let cv = n.value.clone().unwrap_or_default();
                if pv != &cv {
                    value_changes += 1;
                    if examples_values.len() < 5 {
                        examples_values.push(json!({
                            "type": n.ctype, "name": n.name, "from": pv, "to": cv
                        }));
                    }
                }
            }
        }
    }
    json!({
        "added": added_n,
        "removed": removed_n,
        "value_changes": if redact { Value::Null } else { json!(value_changes) },
        "examples_added": added.iter().take(5).cloned().collect::<Vec<_>>(),
        "examples_removed": removed.iter().take(5).cloned().collect::<Vec<_>>(),
        "examples_value_changes": examples_values,
    })
}

fn cmd_state(
    sel: &str,
    depth: usize,
    max_nodes: usize,
    no_shot: bool,
    out: Option<String>,
    diff: bool,
    since: Option<&str>,
    redact: bool,
    patterns: bool,
    raw: bool,
) -> Result<i32> {
    if !(1..=10_000).contains(&max_nodes) {
        bail!("--max-nodes must be between 1 and 10000 (got {max_nodes})");
    }
    let t = resolve_target(sel)?;
    // Walk unredacted: the element cache must keep real names for actions.
    // Redaction is applied to the output copy only.
    let opts = uia::WalkOptions {
        max_depth: depth,
        max_nodes,
        redact: false,
        with_patterns: patterns,
        view: if raw { uia::WalkView::Raw } else { uia::WalkView::Control },
    };
    let mut tree = uia::walk_with_deadline(t.hwnd, opts, uia::read_timeout_ms())?;
    let mut warmup_retry = false;
    let root_class = tree.nodes.first().map(|n| n.class.clone()).unwrap_or_default();
    let chromium_shell = root_class.contains("Chrome_WidgetWin") && tree.nodes.len() < 40;
    if !raw && (tree.nodes.len() <= 3 || chromium_shell) {
        // Chromium/Electron only builds its UIA tree after the first client
        // query; the very first walk can come back as a small shell (even a
        // 14-node one). One warmup retry makes the first `cua state` on an
        // Electron app return the real tree.
        std::thread::sleep(std::time::Duration::from_millis(400));
        if let Ok(second) = uia::walk_with_deadline(t.hwnd, opts, uia::read_timeout_ms().min(5_000)) {
            if second.nodes.len() > tree.nodes.len() {
                tree = second;
                warmup_retry = true;
            }
        }
    }
    let out_nodes = if redact {
        uia::redacted_nodes(&tree.nodes)
    } else {
        tree.nodes.clone()
    };
    // Owned popups are separate top-level windows, so neither the tree nor the
    // screenshot of this window contains them: report them beside it.
    let (popups, modal) = popup_report(t.hwnd);
    // Revision check: the caller already knows this tree. Returning early is
    // the difference between 40 KB of identical nodes and a two-field answer.
    if let Some(prev) = since.filter(|s| !s.is_empty()) {
        if prev == tree.sig {
            let v = json!({
                "schema": "cua-observation-v1",
                "status": "no_change",
                "window": target_json(&t),
                "revision": tree.sig,
                "node_count": tree.nodes.len(),
                "truncated": tree.truncated,
                "hasUnreadableElements": tree.errors > 0,
                "since": prev,
                "popups": popups,
                "modal": modal,
            });
            util::print_json(&v);
            return Ok(0);
        }
    }
    let state_id = util::new_state_id();
    let mut prev_elems: Vec<Value> = util::load_observation_nodes(t.info.hwnd)
        .and_then(|e| serde_json::from_value::<Vec<Value>>(e).ok())
        .unwrap_or_default();
    if redact {
        // The cached snapshot may come from an unredacted observation. Redact it
        // with the same policy before it feeds diff examples, otherwise
        // `--redact --diff` can print names the user asked to hide.
        for n in prev_elems.iter_mut() {
            if let Some(s) = n["name"].as_str() {
                n["name"] = json!(uia::redact_text(s));
            }
            if let Some(s) = n["value"].as_str() {
                n["value"] = json!(uia::redact_text(s));
            }
        }
    }

    // diff against previous state of the same window
    let diff_v = if diff {
        let prev = util::load_last_state();
        match prev {
            Some(p) if p["hwnd"].as_i64() == Some(t.info.hwnd as i64) => {
                let mut d = diff_trees(&prev_elems, &out_nodes, redact);
                d["changed"] = Value::Bool(p["sig"] != Value::String(tree.sig.clone()));
                d
            }
            _ => json!({"changed": null, "note": "no previous state for this window"}),
        }
    } else {
        Value::Null
    };

    // elements registry for index-based actions (real names); the cache keeps the
    // full relocation payload, the printed copy is lean
    let cache_value = json!(uia::nodes_json(&tree.nodes));
    util::save_elements(t.info.hwnd, &cache_value);
    let elems = uia::nodes_json_lean(&out_nodes);
    util::save_last_state_ex(&state_id, t.info.hwnd, &tree.sig, Some(t.info.rect), None);

    // screenshot
    let mut frame_meta = Value::Null;
    let shot_path = if no_shot {
        None
    } else {
        let path = out.map(std::path::PathBuf::from).unwrap_or_else(|| {
            util::ensure_data_dir()
                .join("cache")
                .join(format!("shot-{}-{state_id}.png", t.info.hwnd))
        });
        let shot = capture::shot_window(t.hwnd, false);
        match shot {
            Ok(s) => {
                capture::save_png(&s, &path)?;
                let mut sj = json!({"path": path.to_string_lossy(), "width": s.width, "height": s.height, "rendered": s.rendered, "status": s.status, "source": s.source, "capture_route": if crate::capture_helper::last_used_helper() { "helper" } else { "inproc" }});
                if let Some(o) = crate::shot_index::fresh(&state_id, &path.to_string_lossy(), "window").as_object() {
                    for (k, val) in o {
                        sj[k] = val.clone();
                    }
                }
                if s.width > 0 && s.height > 0 {
                    frame_meta = json!({
                        "window_rect": t.info.rect,
                        "screen_origin": [t.info.rect[0], t.info.rect[1]],
                        "pixel_scale": t.info.rect[2] as f32 / s.width as f32,
                        "frame_size": [s.width, s.height],
                    });
                }
                Some(sj)
            }
            Err(e) => Some(json!({"error": format!("{e:#}")})),
        }
    };

    let obs_path = util::save_observation(
        &state_id,
        t.info.hwnd,
        &tree.sig,
        tree.truncated,
        &cache_value,
        shot_path.as_ref(),
    )?;
    if !frame_meta.is_null() {
        if let Ok(bytes) = std::fs::read(&obs_path) {
            if let Ok(mut obs) = serde_json::from_slice::<Value>(&bytes) {
                obs["frame"] = frame_meta;
                std::fs::write(&obs_path, serde_json::to_vec(&obs)?)?;
            }
        }
    }
    util::save_last_observation(t.info.hwnd, &state_id);

    let v = json!({
        "schema": "cua-observation-v1",
        "status": "ok",
        "state_id": state_id,
        "window": target_json(&t),
        "revision": tree.sig,
        "node_count": tree.nodes.len(),
        "truncated": tree.truncated,
        "hasUnreadableElements": tree.errors > 0,
        "errors": tree.errors,
        "last_error": tree.last_error,
        "view": if raw { "raw" } else { "control" },
        "warmup_retry": if warmup_retry { Value::Bool(true) } else { Value::Null },
        "sig": tree.sig,
        "nodes": elems,
        "screenshot": shot_path,
        "observation": obs_path.to_string_lossy(),
        "popups": popups,
        "modal": modal,
        "diff": diff_v,
    });
    util::print_json(&v);
    Ok(0)
}

fn save_jpeg(shot: &capture::Shot, path: &std::path::Path, quality: u8) -> Result<()> {
    let img = image::RgbaImage::from_raw(shot.width, shot.height, shot.rgba.clone())
        .ok_or_else(|| anyhow!("invalid RGBA frame"))?;
    let file = std::fs::File::create(path)?;
    let mut writer = std::io::BufWriter::new(file);
    let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut writer, quality.clamp(1, 100));
    encoder.encode_image(&image::DynamicImage::ImageRgba8(img))?;
    Ok(())
}

/// Downscale a capture to a pixel budget. Vision models bill by image tokens:
/// a 2560x1440 desktop shot is ~5x the tokens of a 1568-wide one with no extra
/// information for "where is the button". `scale` is returned so the caller can
/// map image pixels back to screen pixels.
fn fit_shot(mut shot: capture::Shot, max_size: u32, max_pixels: u32) -> (capture::Shot, f32) {
    let (w, h) = (shot.width as f32, shot.height as f32);
    if w <= 0.0 || h <= 0.0 {
        return (shot, 1.0);
    }
    let mut scale = 1.0f32;
    if max_size > 0 {
        scale = scale.min(max_size as f32 / w.max(h));
    }
    if max_pixels > 0 {
        scale = scale.min((max_pixels as f32 / (w * h)).sqrt());
    }
    if scale >= 0.999 {
        return (shot, 1.0);
    }
    let nw = ((w * scale).round() as u32).max(1);
    let nh = ((h * scale).round() as u32).max(1);
    let Some(img) = image::RgbaImage::from_raw(shot.width, shot.height, shot.rgba.clone()) else {
        return (shot, 1.0);
    };
    let resized = image::imageops::resize(&img, nw, nh, image::imageops::FilterType::Triangle);
    shot.width = nw;
    shot.height = nh;
    shot.rgba = resized.into_raw();
    (shot, nw as f32 / w)
}

fn crop_shot(shot: &capture::Shot, region: [f32; 4]) -> Result<(capture::Shot, [f32; 4])> {    let x = region[0].max(0.0) as u32;
    let y = region[1].max(0.0) as u32;
    let w = (region[2] as u32).min(shot.width.saturating_sub(x));
    let h = (region[3] as u32).min(shot.height.saturating_sub(y));
    if w == 0 || h == 0 {
        bail!("region is outside the captured frame ({}x{})", shot.width, shot.height);
    }
    let mut rgba = Vec::with_capacity((w * h * 4) as usize);
    for row in y..y + h {
        let start = ((row * shot.width + x) * 4) as usize;
        rgba.extend_from_slice(&shot.rgba[start..start + (w * 4) as usize]);
    }
    let actual = [x as f32, y as f32, w as f32, h as f32];
    Ok((
        capture::Shot {
            width: w,
            height: h,
            rgba,
            rendered: shot.rendered,
            status: shot.status,
            source: shot.source,
        },
        actual,
    ))
}

fn cmd_shot(
    window: Option<String>,
    screen: bool,
    region: Option<&str>,
    max_size: u32,
    max_pixels: u32,
    jpeg: bool,
    quality: u8,
    out: &str,
    b64: bool,
) -> Result<i32> {
    let (mut shot, hwnd, geom) = if screen {
        (capture::shot_screen(true)?, 0isize, None)
    } else {
        let sel = window.ok_or_else(|| anyhow!("--window or --screen required"))?;
        let t = resolve_target(&sel)?;
        (capture::shot_window(t.hwnd, false)?, t.info.hwnd, Some(t.info.rect))
    };
    let requested_region = region.map(parse_region_arg).transpose()?;
    let mut actual_region = requested_region;
    if let Some(r) = requested_region {
        let (cropped, actual) = crop_shot(&shot, r)?;
        shot = cropped;
        actual_region = Some(actual);
    }
    let source_size = [shot.width, shot.height];
    let (shot, scale) = fit_shot(shot, max_size, max_pixels);
    let region = actual_region;
    let path = std::path::PathBuf::from(out);
    let wants_jpeg = jpeg
        || path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.eq_ignore_ascii_case("jpg") || e.eq_ignore_ascii_case("jpeg"))
            .unwrap_or(false);
    if wants_jpeg {
        if !(1..=100).contains(&quality) {
            anyhow::bail!("--quality must be between 1 and 100");
        }
        save_jpeg(&shot, &path, quality)?;
    } else {
        capture::save_png(&shot, &path)?;
    }
    let state_id = util::new_state_id();
    util::save_last_state_ex(
        &state_id,
        hwnd,
        "",
        if region.is_some() { None } else { geom },
        Some([shot.width, shot.height]),
    );
    let v = json!({
        "state_id": state_id,
        "path": path.to_string_lossy(),
        "width": shot.width,
        "height": shot.height,
        "pixelWidth": shot.width,
        "pixelHeight": shot.height,
        "source_width": source_size[0],
        "source_height": source_size[1],
        "scale": scale,
        "format": if wants_jpeg { "jpeg" } else { "png" },
        "mimeType": if wants_jpeg { "image/jpeg" } else { "image/png" },
        "bounds": geom.map(|g| json!({"x": g[0], "y": g[1], "width": g[2], "height": g[3]})),
        "coordinateSpace": "screenshot-pixels",
        "region": region,
        "rendered": shot.rendered,
        "status": shot.status,
        "source": shot.source,
        "capture_route": if screen { "inproc" } else if crate::capture_helper::last_used_helper() { "helper" } else { "inproc" },
    });
    let mut v = v;
    if scale < 0.999 {
        v["note"] = json!(format!(
            "downscaled to {}x{} (source {}x{}); image pixels are not screen pixels — click with --x-pct/--y-pct or divide image pixels by {:.3}",
            shot.width, shot.height, source_size[0], source_size[1], scale
        ));
    }
    if let Some(o) = crate::shot_index::fresh(
        &state_id,
        &path.to_string_lossy(),
        if screen { "screen" } else { "window" },
    )
    .as_object()
    {
        for (k, val) in o {
            v[k] = val.clone();
        }
    }
    if b64 {
        let bytes = std::fs::read(&path)
            .map_err(|e| anyhow!("read screenshot {}: {e}", path.display()))?;
        v["image_b64"] = json!(base64::engine::general_purpose::STANDARD.encode(bytes));
        v["encoding"] = json!("base64");
        v["mime"] = json!(if wants_jpeg { "image/jpeg" } else { "image/png" });
    }
    util::print_json(&v);
    Ok(0)
}

fn cmd_grounding(sel: &str, query: &str) -> Result<i32> {
    let t = resolve_target(sel)?;
    let g = uia::ground_tree(t.hwnd, query)?;
    // Publish the exact tree the indices came from as an immutable observation.
    // State/shot stay untouched, so coordinate guards keep their last visual id.
    let elems = uia::nodes_json(&g.tree.nodes);
    let cache_value = json!(elems.clone());
    util::save_elements(t.info.hwnd, &cache_value);
    let obs_id = util::new_state_id();
    let obs_path = util::save_observation(
        &obs_id,
        t.info.hwnd,
        &g.tree.sig,
        g.tree.truncated,
        &cache_value,
        None,
    )?;
    util::save_last_observation(t.info.hwnd, &obs_id);
    let items: Vec<Value> = g
        .hits
        .iter()
        .map(|n| {
            let center = [
                n.rect[0] + n.rect[2] / 2,
                n.rect[1] + n.rect[3] / 2,
            ];
            json!({"i": n.i, "type": n.ctype, "name": n.name, "rect": n.rect, "center": center, "rid": n.rid})
        })
        .collect();
    let v = json!({
        "query": query,
        "found": !items.is_empty(),
        "matches": items,
        "node_count": g.tree.nodes.len(),
        "truncated": g.tree.truncated,
        "elements_cached": true,
        "observation_id": obs_id,
        "observation": obs_path.to_string_lossy(),
        "note": "local UIA grounding; the returned indices belong to the immutable observation saved by this call (state/shot are unchanged)"
    });
    util::print_json(&v);
    Ok(0)
}

/// One compact line per element, filtered before printing.
///
/// The tree is still walked whole (the provider has no server-side name
/// filter) and still published as the element cache, so `click --index` and
/// the act-time guard keep working exactly as after `state`.
#[allow(clippy::too_many_arguments)]
fn cmd_find(
    sel: &str,
    name: Option<String>,
    role: Option<String>,
    aid: Option<String>,
    class: Option<String>,
    text: Option<String>,
    interactive: bool,
    all: bool,
    offscreen: bool,
    limit: usize,
    depth: usize,
) -> Result<i32> {
    let t = resolve_target(sel)?;
    let query = finder::Query {
        name,
        role,
        aid,
        class,
        text,
        interactive,
        offscreen,
        all,
        limit: Some(limit),
    };
    let opts = uia::WalkOptions {
        max_depth: depth.clamp(1, 40),
        max_nodes: 4000,
        redact: false,
        with_patterns: false,
        view: uia::WalkView::Control,
    };
    let tree = uia::walk_with_deadline(t.hwnd, opts, uia::read_timeout_ms())?;
    let (matched, shown) = finder::select(&tree, &query);
    let cache_value = json!(uia::nodes_json(&tree.nodes));
    util::save_elements(t.info.hwnd, &cache_value);
    let obs_id = util::new_state_id();
    let obs_path = util::save_observation(&obs_id, t.info.hwnd, &tree.sig, tree.truncated, &cache_value, None)?;
    util::save_last_observation(t.info.hwnd, &obs_id);
    let lines: Vec<String> = shown.iter().map(|n| finder::line(n)).collect();
    let truncated = matched > lines.len();
    let (popups, modal) = popup_report(t.hwnd);
    let mut v = json!({
        "schema": "cua-find-v1",
        "window": target_json(&t),
        "matched": matched,
        "returned": lines.len(),
        "truncated": truncated,
        "elements": lines,
        "revision": tree.sig,
        "node_count": tree.nodes.len(),
        "elements_cached": true,
        "observation_id": obs_id,
        "observation": obs_path.to_string_lossy(),
        "note": "one line per element: i role \"name\" @[x,y,w,h]; act with click --index <i>",
    });
    if truncated {
        v["hint"] = json!(format!(
            "showing {} of {} matches; narrow --name/--role or raise --limit (max {})",
            lines.len(),
            matched,
            finder::MAX_LIMIT
        ));
    } else if matched == 0 {
        v["hint"] = json!("no match; try --all, --role, --offscreen, or `cua shot` for a picture");
    }
    if !popups.is_empty() {
        v["popups"] = json!(popups);
        v["modal"] = modal;
        let popup_hint = "a popup is open; actions on this window are refused while it is modal — target it with --window hwnd:<modal>";
        let merged = v
            .get("hint")
            .and_then(|h| h.as_str())
            .map(|h| format!("{h} {popup_hint}"))
            .unwrap_or_else(|| popup_hint.to_string());
        v["hint"] = json!(merged);
    }
    util::print_json(&v);
    Ok(0)
}

/// `cua find-text`: name a spot on screen instead of guessing its pixels.
///
/// The chain this serves: a Chromium/Electron window exposes one Document node,
/// so `find`/`state` cannot reach the composer, but its placeholder or label is
/// rendered text. OCR reads it, this command publishes the box in screen
/// coordinates and mints an observation id, and `--click` delivers the click at
/// the box's center. The caller never hardcodes a coordinate.
fn cmd_find_text(
    sel: &str,
    query: &str,
    nth: usize,
    click: bool,
    double: bool,
    record: Option<String>,
) -> Result<i32> {
    let t = resolve_target(sel)?;
    let cfg = util::load_config();
    safety_gate(&cfg, &t).map_err(|r| anyhow!(r))?;
    let (hits, frame) = ocr::locate_text(t.hwnd, query, 8)?;
    let state_id = util::new_state_id();
    util::save_last_state_ex(&state_id, t.info.hwnd, "", Some(t.info.rect), Some(frame));
    let mut v = json!({
        "schema": "cua-find-text-v1",
        "window": target_json(&t),
        "query": query,
        "matched": hits.len(),
        "frame": {"width": frame[0], "height": frame[1]},
        "coordinateSpace": "screen",
        "state_id": state_id,
        "hits": hits.iter().map(|h| json!({
            "text": h.text,
            "rect": h.rect,
            "center": h.center,
            "image_rect": h.image_rect,
            "whitespace_folded": h.whitespace_folded,
        })).collect::<Vec<_>>(),
    });
    if hits.iter().any(|h| h.whitespace_folded) {
        v["match"] = json!("whitespace-insensitive");
    }
    let Some(hit) = hits.get(nth) else {
        if hits.is_empty() {
            v["hint"] = json!("no on-screen text matches the query; widen it, or capture with `cua shot` and look first");
            util::print_json(&v);
            return Ok(2);
        }
        v["hint"] = json!(format!(
            "--nth {} out of range: {} match(es) found",
            nth,
            hits.len()
        ));
        util::print_json(&v);
        return Ok(2);
    };
    let (cx, cy) = (hit.center[0], hit.center[1]);
    v["chosen"] = json!({
        "nth": nth,
        "text": hit.text,
        "rect": hit.rect,
        "center": hit.center,
    });
    if !click {
        util::print_json(&v);
        return Ok(0);
    }
    // Print the resolution before the action: the click emits its own receipt
    // right after, and a caller that reads stdout line by line wants to know
    // which box the receipt's coordinates came from.
    v["click_at"] = json!({"x": cx, "y": cy, "double": double});
    util::print_json(&v);
    cmd_click(
        Some(sel.to_string()),
        None,
        Some(cx),
        Some(cy),
        None,
        None,
        Some(state_id.clone()),
        input::ClickBtn::Left,
        double,
        "auto",
        false,
        None,
        false,
        record,
        false,
    )
}
fn popup_report(hwnd: windows::Win32::Foundation::HWND) -> (Vec<Value>, Value) {
    let modal_hwnd = crate::win::blocking_modal(hwnd).map(|(h, _)| h.0 as isize);
    let popups: Vec<Value> = crate::win::owned_popups(hwnd)
        .into_iter()
        .map(|p| {
            json!({
                "hwnd": p.hwnd,
                "title": p.title,
                "class": p.class,
                "rect": p.rect,
                "modal": modal_hwnd == Some(p.hwnd),
            })
        })
        .collect();
    let modal = match modal_hwnd {
        Some(h) if h != 0 => json!({
            "hwnd": h,
            "title": crate::win::window_text(windows::Win32::Foundation::HWND(h as *mut _)),
        }),
        _ => Value::Null,
    };
    (popups, modal)
}

/// Classify the window and print the plan: cheaper than discovering the app's
/// nature through failed actions.
fn cmd_advise(sel: &str) -> Result<i32> {
    let t = resolve_target(sel)?;
    let framework = uia::framework_of(t.hwnd);
    let (popups, modal) = popup_report(t.hwnd);
    let opts = uia::WalkOptions {
        max_depth: 10,
        max_nodes: 1200,
        redact: false,
        with_patterns: false,
        view: uia::WalkView::Control,
    };
    let walked = uia::walk_with_deadline(t.hwnd, opts, uia::read_timeout_ms().min(8_000));
    let (stats, read_error) = match walked {
        Ok(mut tree) => {
            // Chromium/Electron builds its tree on the first client query; the
            // first answer can be a 20-node shell. One warm-up retry is the
            // difference between "accessible" and a bogus "no_tree" verdict.
            if tree.nodes.len() <= 3
                || (t.info.class.to_ascii_lowercase().contains("chrome_widgetwin") && tree.nodes.len() < 40)
            {
                std::thread::sleep(std::time::Duration::from_millis(400));
                if let Ok(second) = uia::walk_with_deadline(t.hwnd, opts, uia::read_timeout_ms().min(5_000)) {
                    if second.nodes.len() > tree.nodes.len() {
                        tree = second;
                    }
                }
            }
            let named = tree.nodes.iter().filter(|n| !n.name.trim().is_empty()).count();
            let interactive = tree.nodes.iter().filter(|n| finder::is_interactive(&n.ctype)).count();
            ((tree.nodes.len(), named, interactive), None)
        }
        Err(e) => ((0, 0, 0), Some(e.to_string())),
    };
    let target_perm = perm::process(t.info.pid);
    let me = perm::self_info();
    let blocked = perm::blocked_reason(&target_perm, &me);
    let base = json!({
        "schema": "cua-advise-v1",
        "window": target_json(&t),
        "framework": framework,
        "popups": popups,
        "modal": modal,
    });
    if let Some(err) = read_error {
        let mut v = base;
        v["kind"] = json!("unreadable");
        v["signals"] = json!({"class": t.info.class, "process": t.info.process, "read_error": err});
        v["plan"] = json!([
            "The provider did not answer the tree walk: the window may be hung, modal, or blocked by a higher-integrity process.",
            "Check `cua apps --all` for a hung flag, dismiss any popup listed above, then retry `cua state` once.",
            "If it stays unreadable, drive it as a picture: `cua shot --window W --max-size 1568` and coordinate clicks."
        ]);
        util::print_json(&v);
        return Ok(0);
    }
    let (elements, named, interactive) = stats;
    let advice = advise::classify(
        &t.info,
        &framework,
        elements,
        named,
        interactive,
        blocked,
        popups_count(&popups),
    );
    let mut v = base;
    v["kind"] = json!(advice.kind.as_str());
    v["signals"] = advice.signals;
    v["plan"] = json!(advice.plan);
    if let Some(reason) = blocked {
        v["blocked"] = json!(reason);
        v["remedy"] = json!(perm::advice(reason));
    }
    util::print_json(&v);
    Ok(0)
}

fn popups_count(popups: &[Value]) -> usize {
    popups.len()
}

fn cmd_set_text(
    sel: &str,
    index: Option<usize>,
    text: &str,
    verify: bool,
    record: Option<String>,
    sandbox: bool,
) -> Result<i32> {
    if sandbox {
        bail!("--sandbox is not supported for set-text: message delivery runs in the active session");
    }
    let argv = record_argv(&record);
    let text = text.to_string();
    guarded_action_req(
        ActionRequest::new("set-text", argv, &record, InputMode::Auto),
        || resolve_target(sel),
        |cfg, t| safety_gate(cfg, t),
        |t| {
            let target = match index {
                Some(i) => {
                    let rid = rid_for_index(t.info.hwnd, i)?;
                    let native = uia::native_hwnd_of(t.hwnd, &rid).ok_or_else(|| {
                        anyhow!(
                            "index {i} has no native window handle; WM_SETTEXT needs one — use `cua set-value` (ValuePattern) or `cua type --index {i}`"
                        )
                    })?;
                    windows::Win32::Foundation::HWND(native as *mut _)
                }
                None => input::find_input_target(t.hwnd),
            };
            if target == t.hwnd {
                bail!(
                    "no edit-like child control found in this window; pass --index <field> from `cua find --role edit`"
                );
            }
            let ok = input::set_text_message(target, &text)?;
            if !ok {
                bail!(
                    "WM_SETTEXT was refused by hwnd {:#x} (UIPI, a control that only accepts typing, or a destroyed handle)",
                    target.0 as isize
                );
            }
            let readback = input::get_text_message(target, text.chars().count().max(64) + 64);
            let matched = readback.as_deref() == Some(text.as_str());
            if verify && !matched {
                bail!(
                    "ACTION_FAILED: WM_SETTEXT reported success but the field reads {:?} (expected {:?})",
                    readback.as_deref().unwrap_or("<unreadable>"),
                    text
                );
            }
            let suffix = match (matched, readback.is_some()) {
                (true, _) => " (verified)",
                (false, true) => " (readback differs: the control normalized or truncated the text)",
                (false, false) => " (readback unavailable)",
            };
            Ok(ActionReport::new(
                format!(
                    "replaced text ({} chars) via WM_SETTEXT on hwnd {:#x}{suffix}",
                    text.chars().count(),
                    target.0 as isize
                ),
                Some(util::new_state_id()),
            )
            .with_route("wm_settext")
            .with_effect(if matched { "verified" } else { "unverifiable" }))
        },
    )
}

/// `cua element-at --x --y`: which UIA element is at this screen point?
/// Passive UIA only (ElementFromPoint refined to the innermost control across
/// control+raw views): never moves the pointer or touches focus, so it is safe
/// to run while a game owns the foreground.
fn cmd_element_at(x: i32, y: i32) -> Result<i32> {
    let hit = uia::element_at_point(x, y)?;
    // Map into the observation cache of the hit's own top-level window, so the
    // agent can go straight from "what is here?" to `click --index N`.
    let hwnd_isize = hit.root_hwnd;
    let rid_i64 = |rid: &[i32]| -> Vec<i64> { rid.iter().map(|v| *v as i64).collect() };
    let cache = (hwnd_isize != 0)
        .then(|| util::load_observation_nodes(hwnd_isize))
        .flatten();
    let find_index = |want: &[i32]| -> Option<usize> {
        cache.as_ref().and_then(|nodes| {
            nodes.as_array().and_then(|arr| {
                arr.iter().position(|n| {
                    n["rid"].as_array().map(|a| {
                        a.iter().filter_map(|v| v.as_i64()).collect::<Vec<i64>>() == rid_i64(want)
                    }).unwrap_or(false)
                })
            })
        })
    };
    // The refined hit is often an inner container of the observed element (e.g.
    // the icon label inside a TreeItem); fall back to the nearest cached ancestor.
    let exact = find_index(&hit.rid);
    let (index, via) = match exact {
        Some(i) => (Some(i), "exact-rid"),
        None => hit
            .ancestor_rids
            .iter()
            .find_map(|rid| find_index(rid).map(|i| (Some(i), "nearest-ancestor")))
            .unwrap_or((None, "unmapped")),
    };
    let v = json!({
        "schema": "cua-element-at-v1",
        "x": x,
        "y": y,
        "index": index,
        "via": via,
        "element": {
            "name": hit.name,
            "type": hit.ctype,
            "class": hit.class,
            "aid": hit.aid,
            "rect": hit.rect,
            "rid": hit.rid,
            "control": hit.control,
            "tab_item": hit.tab_item,
        },
        "center": [hit.rect[0] + hit.rect[2] / 2, hit.rect[1] + hit.rect[3] / 2],
        "observation_window": hwnd_isize,
        "ancestors": hit.ancestor_rids.len(),
        "note": "passive UIA probe (no pointer/focus change); index refers to the last state/grounding observation of the window that owns the point",
    });
    util::print_json(&v);
    Ok(0)
}

fn parse_region_arg(spec: &str) -> Result<[f32; 4]> {
    let parts: Vec<f32> = spec
        .split(',')
        .map(|p| p.trim().parse::<f32>().map_err(|_| anyhow!("bad region '{spec}' (expected x,y,w,h)")))
        .collect::<Result<Vec<_>>>()?;
    if parts.len() != 4 || parts[2] <= 0.0 || parts[3] <= 0.0 {
        bail!("bad region '{spec}' (expected x,y,w,h with positive w/h)");
    }
    Ok([parts[0], parts[1], parts[2], parts[3]])
}

fn element_confidence(e: &Value) -> f32 {
    let c = &e["confidence"];
    c["ocr"].as_f64()
        .or_else(|| c["detector"].as_f64())
        .or_else(|| c["uia"].as_f64())
        .or_else(|| c["actionability"].as_f64())
        .unwrap_or(1.0) as f32
}

fn rect_center_hits(rect: &Value, region: Option<[f32; 4]>) -> bool {
    let Some(r) = region else { return true };
    let Some(a) = rect.as_array() else { return false };
    let x = a.first().and_then(Value::as_f64).unwrap_or(0.0) as f32;
    let y = a.get(1).and_then(Value::as_f64).unwrap_or(0.0) as f32;
    let w = a.get(2).and_then(Value::as_f64).unwrap_or(0.0) as f32;
    let h = a.get(3).and_then(Value::as_f64).unwrap_or(0.0) as f32;
    let cx = x + w / 2.0;
    let cy = y + h / 2.0;
    cx >= r[0] && cx <= r[0] + r[2] && cy >= r[1] && cy <= r[1] + r[3]
}

fn write_debug_json(dir: &str, name: &str, value: &Value) -> Result<()> {
    let path = std::path::Path::new(dir).join(name);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&path, serde_json::to_vec_pretty(value)?)?;
    eprintln!("debug: {}", path.display());
    Ok(())
}

fn load_observation_json(id: &str) -> Result<Value> {
    let p = util::ensure_data_dir().join("cache").join(format!("obs-{id}.json"));
    let bytes = std::fs::read(&p)
        .map_err(|e| anyhow!("observation '{}' not found ({}): {e}", id, p.display()))?;
    serde_json::from_slice(&bytes).map_err(|e| anyhow!("observation '{}' is not valid JSON: {e}", id))
}

fn cmd_perception(op: PerceptionOp) -> Result<i32> {
    match op {
        PerceptionOp::Serve { stop, idle_minutes, quiet } => {
            if stop {
                let stopped = perception::serve::stop()?;
                util::print_json(&json!({
                    "schema": "cua-perception-serve-v1",
                    "stopped": stopped,
                }));
                return Ok(0);
            }
            perception::serve::serve(std::time::Duration::from_secs(idle_minutes.max(1) * 60), quiet)
        }
        PerceptionOp::Models { op: PerceptionModelsOp::Verify { deep } } => {
            let v = perception::models::verify_manifest(deep)?;
            util::print_json(&v);
            Ok(if v["ok"].as_bool().unwrap_or(false) { 0 } else { 1 })
        }
        PerceptionOp::Models { op: PerceptionModelsOp::Install { accept_license, force, groups } } => {
            let v = perception::download::install(accept_license, force, &groups)?;
            util::print_json(&v);
            Ok(if v["ok"].as_bool().unwrap_or(false) { 0 } else { 1 })
        }
        PerceptionOp::ClickElement { observation_id, element_id, background, right } => {
            let obs_path = util::ensure_data_dir().join("cache").join(format!("obs-{observation_id}.json"));
            let obs_age_ms = std::fs::metadata(&obs_path)
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.elapsed().ok())
                .map(|d| d.as_millis() as u64)
                .unwrap_or(u64::MAX);
            if obs_age_ms > 5000 {
                bail!("refusing click: observation '{}' is stale ({obs_age_ms}ms > 5000ms); re-observe the target", observation_id);
            }
            let obs = load_observation_json(&observation_id)?;
            let elements = obs["elements"].as_array().cloned().unwrap_or_else(|| {
                // State observations store the UIA tree under `nodes`; expose
                // the same `uia-<index>` ids that match-text returns so a
                // matched element can be clicked without a second vocabulary.
                obs["nodes"].as_array().map(|nodes| {
                    nodes.iter().filter_map(|n| {
                        let i = n["i"].as_i64()?;
                        let rid = n["rid"].as_array()?;
                        if rid.is_empty() {
                            return None;
                        }
                        Some(json!({
                            "element_id": format!("uia-{i}"),
                            "type": n["type"],
                            "text": n["name"],
                            "rect_px": n["rect"],
                            "uia_index": i,
                            "uia_rid": rid,
                            "provenance": "uia",
                        }))
                    }).collect()
                }).unwrap_or_default()
            });
            let e = elements.iter().find(|e| e["element_id"].as_str() == Some(element_id.as_str()))
                .ok_or_else(|| anyhow!("element '{}' not found in observation '{}'", element_id, observation_id))?;
            let hwnd = obs["hwnd"].as_i64().unwrap_or(0) as isize;
            if hwnd == 0 {
                bail!("observation has no hwnd");
            }
            let h = windows::Win32::Foundation::HWND(hwnd as *mut _);
            // A visual element is only a way to locate a click; the policy gate
            // is the same one every other action passes.
            let cfg = util::load_config();
            let live = crate::win::snapshot_window(crate::win::root_window(h))
                .ok_or_else(|| anyhow!("observation window no longer exists"))?;
            util::check_target_allowed(&cfg, live.pid, live.hwnd)
                .map_err(|reason| anyhow!(reason))?;
            let recorded_pid = obs["window"]["pid"].as_u64().unwrap_or(0) as u32;
            if recorded_pid != 0 {
                let cur = crate::win::snapshot_window(crate::win::root_window(h))
                    .ok_or_else(|| anyhow!("observation window no longer exists"))?;
                if cur.pid != recorded_pid {
                    bail!(
                        "refusing click: window pid changed since the snapshot ({} -> {}); re-observe",
                        recorded_pid, cur.pid
                    );
                }
            }
            let rid: Vec<i32> = e["uia_rid"].as_array()
                .map(|a| a.iter().filter_map(|v| v.as_i64().map(|n| n as i32)).collect())
                .unwrap_or_default();
            // The click is real input, so it meets the same gates as every other
            // action, in the CLI's order: the modal and self-target guards, app
            // approval, stale held-input recovery, the quiet window, then the
            // input lease, which is held until the click below has dispatched.
            let mode = if background {
                InputMode::Background
            } else if rid.is_empty() {
                InputMode::Event
            } else {
                InputMode::Auto
            };
            let gate_req = ActionRequest::new(
                "click",
                vec![
                    "perception".into(),
                    "click-element".into(),
                    format!("--observation-id={observation_id}"),
                    format!("--element-id={element_id}"),
                ],
                &None,
                mode,
            )
            .with_delivery(if background { Delivery::Background } else { Delivery::Auto });
            let gate_root = crate::win::root_window(h);
            let gate_target = Target {
                info: crate::win::snapshot_window(gate_root)
                    .ok_or_else(|| anyhow!("observation window no longer exists"))?,
                hwnd: gate_root,
            };
            let mut _gate_lease: Option<lease::Lease> = None;
            let gate = (|| -> Result<PreDispatch, ActionRefusal> {
                if let Some(r) = target_refusal(&gate_req.cmd, &gate_target) {
                    return Err(r);
                }
                let ctx = pre_dispatch(&gate_req, &gate_target)?;
                _gate_lease = acquire_lane(&gate_req, &gate_target, Some(&ctx))?;
                Ok(ctx)
            })();
            if let Err(r) = gate {
                let mut out = json!({
                    "schema": "cua-perception-click-v1",
                    "observation_id": observation_id,
                    "element_id": element_id,
                    "status": "refused",
                    "dispatched": false,
                    "method": Value::Null,
                    "point": Value::Null,
                    "code": r.code,
                    "detail": r.detail,
                    "suggestion": r.suggestion,
                });
                for (k, v) in &r.extra {
                    out[k.as_str()] = v.clone();
                }
                util::print_json(&out);
                return Ok(2);
            }
            let gate_ctx = gate.ok();
            let mut method;
            let mut point = Value::Null;
            let pbtn = if right { input::ClickBtn::Right } else { input::ClickBtn::Left };
            if !rid.is_empty() {
                method = if background {
                    uia::click_element_background(h, &rid, false, pbtn)?
                } else {
                    uia::click_element(h, &rid, false, pbtn)?
                };
            } else {
                // A visual/coordinate click needs a screenshot whose age and
                // window geometry still match the snapshot. The snapshot is
                // explicit authorization, but it is not a fresh-frame blanket.
                let shot_path = obs["screenshot"]["path"].as_str()
                    .ok_or_else(|| anyhow!("visual element needs an observation screenshot"))?;
                let age_ms = std::fs::metadata(shot_path)
                    .and_then(|m| m.modified())
                    .ok()
                    .and_then(|t| t.elapsed().ok())
                    .map(|d| d.as_millis() as u64)
                    .unwrap_or(u64::MAX);
                if age_ms > 5000 {
                    bail!("refusing visual click: frame is stale ({age_ms}ms > 5000ms); re-observe the target");
                }
                let rect = e["rect_px"].as_array().ok_or_else(|| anyhow!("element has no rect_px"))?;
                let fr = obs["frame"]["window_rect"].as_array()
                    .or_else(|| obs["window"]["rect"].as_array())
                    .ok_or_else(|| anyhow!("observation has no window_rect"))?;
                let cur = crate::win::window_rect(h)?;
                let same = fr.len() >= 4
                    && cur[0] == fr[0].as_i64().unwrap_or(i64::MIN) as i32
                    && cur[1] == fr[1].as_i64().unwrap_or(i64::MIN) as i32
                    && cur[2] == fr[2].as_i64().unwrap_or(i64::MIN) as i32
                    && cur[3] == fr[3].as_i64().unwrap_or(i64::MIN) as i32;
                if !same {
                    bail!("refusing visual click: window geometry changed since the snapshot (re-observe)");
                }
                let origin = obs["frame"]["screen_origin"].as_array()
                    .map(|a| [a.first().and_then(|v| v.as_i64()).unwrap_or(0) as f32, a.get(1).and_then(|v| v.as_i64()).unwrap_or(0) as f32])
                    .or_else(|| Some([fr.first()?.as_i64()? as f32, fr.get(1)?.as_i64()? as f32]))
                    .unwrap_or([0.0, 0.0]);
                let ox = origin[0];
                let oy = origin[1];
                let x = rect.first().and_then(|v| v.as_f64()).unwrap_or(0.0) as f32;
                let y = rect.get(1).and_then(|v| v.as_f64()).unwrap_or(0.0) as f32;
                let w = rect.get(2).and_then(|v| v.as_f64()).unwrap_or(0.0) as f32;
                let hh = rect.get(3).and_then(|v| v.as_f64()).unwrap_or(0.0) as f32;
                // DPI-unaware windows render at their own DPI inside a larger
                // surface; frame pixels are not window pixels for them.
                let scale = obs["frame"]["pixel_scale"].as_f64()
                    .or_else(|| {
                        let fw = obs["screenshot"]["width"].as_f64()?;
                        let ww = fr.get(2)?.as_f64()?;
                        (fw > 0.0).then_some(ww / fw)
                    })
                    .unwrap_or(1.0) as f32;
                let scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
                let cx = (ox + (x + w / 2.0) * scale).round() as i32;
                let cy = (oy + (y + hh / 2.0) * scale).round() as i32;
                if background {
                    if crate::win::snapshot_window(h).map(|w| w.minimized).unwrap_or(true) {
                        bail!("refusing background visual click: the target window is minimized");
                    }
                    let root = crate::win::root_window(h);
                    let btn = if right { input::ClickBtn::Right } else { input::ClickBtn::Left };
                    input::post_click(root, cx, cy, btn, false)?;
                    method = format!("visual click at ({cx},{cy}) via message-level input (background; no focus change); effect not verified");
                } else {
                    crate::win::ensure_point_hits(h, cx, cy)?;
                    let btn = if right { input::ClickBtn::Right } else { input::ClickBtn::Left };
                    input::click(cx, cy, btn, false)?;
                    method = format!("visual click at ({cx},{cy}) after freshness/hit-test checks; effect not verified");
                }
                point = json!([cx, cy]);
            }
            let mut out = json!({
                "schema": "cua-perception-click-v1",
                "observation_id": observation_id,
                "element_id": element_id,
                "status": "ok",
                "dispatched": true,
                "method": method,
                "point": point,
                "verified": false,
                "note": "a returned call is not proof of an effect; re-observe before retrying",
            });
            if let Some(ctx) = gate_ctx.as_ref() {
                if let Some(c) = &ctx.consent {
                    out["consent"] = c.to_json();
                }
                if let Some(a) = &ctx.admission {
                    out["admission"] = a.to_json();
                }
                if ctx.recovered > 0 {
                    out["held_recovered"] = json!(ctx.recovered);
                }
            }
            util::print_json(&out);
            Ok(0)
        }
        PerceptionOp::Visualize { image, window, observation_id, out, detail, ocr_profile } => {
            if observation_id.is_some() && (image.is_some() || window.is_some()) {
                bail!("--observation-id cannot be combined with --image/--window");
            }
            if let Some(id) = observation_id {
                let obs = load_observation_json(&id)?;
                let shot_path = obs["screenshot"]["path"].as_str()
                    .ok_or_else(|| anyhow!("observation '{}' has no screenshot", id))?;
                let img = image::open(shot_path)?.to_rgba8();
                let (w, h) = img.dimensions();
                let elements: Vec<perception::types::Element> =
                    serde_json::from_value(obs["elements"].clone())
                        .map_err(|e| anyhow!("observation elements: {e}"))?;
                let out_path = out
                    .map(std::path::PathBuf::from)
                    .unwrap_or_else(|| perception::visualize::default_output(None));
                let (canvas_w, canvas_h) = perception::visualize::render(
                    w,
                    h,
                    img.as_raw(),
                    &elements,
                    &out_path,
                )?;
                let sidecar = out_path.with_extension("json");
                let summary = json!({
                    "schema": "cua-perception-visualize-v1",
                    "source": format!("observation:{id}"),
                    "output": out_path.to_string_lossy(),
                    "json": sidecar.to_string_lossy(),
                    "width": w,
                    "height": h,
                    "annotated_width": canvas_w,
                    "annotated_height": canvas_h,
                    "detail": obs["perception"]["detail"],
                    "ocr_profile": obs["perception"]["ocr_profile"],
                    "counts": {"total": elements.len()},
                    "elements": elements,
                });
                std::fs::write(&sidecar, serde_json::to_vec_pretty(&summary)?)?;
                util::print_json(&summary);
                return Ok(0);
            }
            let image_for_default = image.clone();
            let (width, height, rgba, source_label) = match (image, window) {
                (Some(path), None) => {
                    let img = image::open(&path)?.to_rgba8();
                    let (w, h) = img.dimensions();
                    (w, h, img.into_raw(), path)
                }
                (None, Some(sel)) => {
                    let t = resolve_target(&sel)?;
                    let shot = capture::shot_window(t.hwnd, false)?;
                    if !shot.rendered {
                        bail!("capture produced no content (minimized/DRM window)");
                    }
                    (shot.width, shot.height, shot.rgba, format!("window:{}", t.info.title))
                }
                _ => bail!("provide exactly one of --image, --window or --observation-id"),
            };
            let analyzed = perception::visualize::analyze(width, height, &rgba, detail, ocr_profile)?;
            let out_path = out
                .map(std::path::PathBuf::from)
                .unwrap_or_else(|| perception::visualize::default_output(image_for_default.as_deref()));
            let (canvas_w, canvas_h) =
                perception::visualize::render(width, height, &rgba, &analyzed.elements, &out_path)?;
            let counts = analyzed.elements.iter().fold((0usize, 0usize, 0usize), |mut a, e| {
                match e.provenance {
                    perception::types::Source::Ocr => a.0 += 1,
                    perception::types::Source::Detector => a.1 += 1,
                    perception::types::Source::Fused | perception::types::Source::Caption => a.2 += 1,
                    perception::types::Source::Uia => {}
                }
                a
            });
            let sidecar = out_path.with_extension("json");
            let summary = json!({
                "schema": "cua-perception-visualize-v1",
                "source": source_label,
                "output": out_path.to_string_lossy(),
                "json": sidecar.to_string_lossy(),
                "width": width,
                "height": height,
                "annotated_width": canvas_w,
                "annotated_height": canvas_h,
                "ocr_backend": analyzed.ocr_backend,
                "detector_backend": analyzed.detector_backend,
                "caption_backend": analyzed.caption_backend,
                "detail": detail.as_str(),
                "ocr_profile": ocr_profile.as_str(),
                "elapsed_ms": analyzed.elapsed_ms,
                "counts": {"ocr": counts.0, "icons": counts.1, "captions": counts.2, "total": analyzed.elements.len()},
                "warnings": analyzed.warnings,
                "elements": analyzed.elements,
            });
            std::fs::write(&sidecar, serde_json::to_vec_pretty(&summary)?)?;
            util::print_json(&summary);
            Ok(0)
        }
        PerceptionOp::MatchText { observation_id, contains, regex, case_sensitive, max, region, min_confidence, all, debug } => {
            let obs = load_observation_json(&observation_id)?;
            let region = region.as_deref().map(parse_region_arg).transpose()?;
            let mode = if regex.is_some() { perception::text::MatchMode::Regex } else { perception::text::MatchMode::Contains };
            let query = regex.clone().or(contains.clone()).unwrap_or_default();
            if query.is_empty() {
                bail!("--contains or --regex is required");
            }
            let mut elements = obs["elements"].as_array().cloned().unwrap_or_default();
            if elements.is_empty() {
                // `state` observations store a UIA node tree, while perception
                // observations store fused elements. Support both so a caller
                // can match text from the normal state cache.
                let origin = obs["frame"]["screen_origin"].as_array()
                    .map(|a| [a.first().and_then(|v| v.as_i64()).unwrap_or(0) as i32, a.get(1).and_then(|v| v.as_i64()).unwrap_or(0) as i32])
                    .or_else(|| {
                        let a = obs["window"]["rect"].as_array()?;
                        Some([a.first()?.as_i64()? as i32, a.get(1)?.as_i64()? as i32])
                    })
                    .or_else(|| {
                        obs["hwnd"].as_i64().and_then(|h| {
                            crate::win::snapshot_window(windows::Win32::Foundation::HWND(h as *mut _))
                        }).map(|w| [w.rect[0], w.rect[1]])
                    })
                    .unwrap_or([0, 0]);
                for node in obs["nodes"].as_array().into_iter().flatten() {
                    let text = node["name"]
                        .as_str()
                        .or_else(|| node["value"].as_str())
                        .unwrap_or("");
                    if text.is_empty() {
                        continue;
                    }
                    let rect = node["rect"].as_array().cloned().unwrap_or_default();
                    if rect.len() < 4 {
                        continue;
                    }
                    let x = rect[0].as_f64().unwrap_or(0.0) as i32 - origin[0];
                    let y = rect[1].as_f64().unwrap_or(0.0) as i32 - origin[1];
                    let w = rect[2].as_f64().unwrap_or(0.0) as i32;
                    let h = rect[3].as_f64().unwrap_or(0.0) as i32;
                    elements.push(json!({
                        "element_id": format!("uia-{}", node["i"].as_i64().unwrap_or(0)),
                        "type": node["type"],
                        "text": text,
                        "rect_px": [x, y, w, h],
                        "uia_index": node["i"],
                        "uia_rid": node["rid"],
                        "target": {"channels": ["uia"]},
                        "provenance": "uia",
                        "confidence": 1.0,
                    }));
                }
            }
            let mut matches = Vec::new();
            let mut candidates = Vec::new();
            let limit = if all { usize::MAX } else { max.max(1) };
            for e in &elements {
                let text = e["text"].as_str().or_else(|| e["caption"].as_str()).unwrap_or("");
                if text.is_empty() {
                    continue;
                }
                let confidence = element_confidence(e);
                let region_hit = rect_center_hits(&e["rect_px"], region);
                let text_hit = perception::text::compare(text, &query, mode, case_sensitive);
                if text_hit && region_hit {
                    candidates.push(json!({
                        "element_id": e["element_id"],
                        "type": e["type"],
                        "text": text,
                        "rect_px": e["rect_px"],
                        "uia_index": e["uia_index"],
                        "uia_rid": e["uia_rid"],
                        "channels": e["target"]["channels"],
                        "provenance": e["provenance"],
                        "confidence": confidence,
                    }));
                }
                if text_hit && region_hit && confidence >= min_confidence {
                    matches.push(json!({
                        "element_id": e["element_id"],
                        "type": e["type"],
                        "text": text,
                        "rect_px": e["rect_px"],
                        "uia_index": e["uia_index"],
                        "uia_rid": e["uia_rid"],
                        "channels": e["target"]["channels"],
                        "provenance": e["provenance"],
                        "confidence": confidence,
                    }));
                    if matches.len() >= limit {
                        break;
                    }
                }
            }
            let best_score = matches
                .iter()
                .filter_map(|m| m["confidence"].as_f64())
                .fold(0.0f64, f64::max) as f32;
            if let Some(dir) = debug.as_deref() {
                write_debug_json(dir, "match-debug.json", &json!({
                    "schema": "cua-perception-match-debug-v1",
                    "observation_id": observation_id,
                    "query": query,
                    "region": region,
                    "min_confidence": min_confidence,
                    "all": all,
                    "max": max,
                    "candidates": candidates,
                    "matches": matches.clone(),
                }))?;
            }
            util::print_json(&json!({
                "schema": "cua-perception-match-v1",
                "observation_id": observation_id,
                "query": query,
                "match_mode": if regex.is_some() { "regex" } else { "contains" },
                "region": region,
                "min_confidence": min_confidence,
                "best_score": best_score,
                "returned": matches.len(),
                "matches": matches,
            }));
            Ok(0)
        }
        PerceptionOp::MatchTemplate { observation_id, template, threshold, scales, max_matches } => {
            let obs = load_observation_json(&observation_id)?;
            let path = obs["screenshot"]["path"].as_str()
                .ok_or_else(|| anyhow!("observation '{}' has no screenshot", observation_id))?;
            let img = image::open(path)?.to_rgba8();
            let (w, h) = img.dimensions();
            let gray = perception::template::Gray::from_rgba(w, h, img.as_raw());
            let tpl = perception::template::Template::load(std::path::Path::new(&template))?;
            let scales: Vec<f32> = scales.split(',').filter_map(|s| s.trim().parse().ok()).collect();
            let scales = if scales.is_empty() { vec![1.0] } else { scales };
            let found = perception::template::find(&gray, &tpl, threshold, &scales, max_matches);
            let origin = obs["frame"]["screen_origin"].as_array()
                .map(|a| [a.first().and_then(|v| v.as_i64()).unwrap_or(0) as i32, a.get(1).and_then(|v| v.as_i64()).unwrap_or(0) as i32])
                .or_else(|| {
                    let a = obs["window"]["rect"].as_array()?;
                    Some([a.first()?.as_i64()? as i32, a.get(1)?.as_i64()? as i32])
                })
                .unwrap_or([0, 0]);
            let px_scale = obs["frame"]["pixel_scale"].as_f64()
                .or_else(|| {
                    let fw = obs["screenshot"]["width"].as_f64()?;
                    let ww = obs["window"]["rect"].as_array()?.get(2)?.as_f64()?;
                    (fw > 0.0).then_some(ww / fw)
                })
                .unwrap_or(1.0) as f32;
            let matches: Vec<Value> = found.matches.iter().map(|m| json!({
                "rect_px": m.rect.to_array(),
                "rect_screen": [
                    origin[0] as f32 + m.rect.x * px_scale,
                    origin[1] as f32 + m.rect.y * px_scale,
                    m.rect.w * px_scale,
                    m.rect.h * px_scale,
                ],
                "score": m.score,
                "scale": m.scale,
            })).collect();
            util::print_json(&json!({
                "schema": "cua-perception-template-v1",
                "observation_id": observation_id,
                "ambiguous": found.ambiguous,
                "best_score": found.best_score,
                "best_seen": found.best_seen,
                "matches": matches,
            }));
            Ok(0)
        }
        PerceptionOp::WatchTemplate { window, template, threshold, confirm_frames, timeout_ms, interval_ms, region, debug } => {
            let mut t = resolve_target(&window)?;
            let region = region.as_deref().map(parse_region_arg).transpose()?;
            let tpl = perception::template::Template::load(std::path::Path::new(&template))?;
            let started = std::time::Instant::now();
            let mut streak = 0usize;
            let mut prev: Option<[f32; 4]> = None;
            let mut frames = 0u64;
            let mut best_score = 0f32;
            if let Some(dir) = debug.as_deref() {
                std::fs::create_dir_all(dir)?;
                let path = std::path::Path::new(dir).join("watch-debug.jsonl");
                let _ = std::fs::write(path, b"");
            }
            loop {
                if started.elapsed().as_millis() as u64 > timeout_ms {
                    util::print_json(&json!({
                        "schema": "cua-perception-watch-v1",
                        "window": target_json(&t), "matched": false, "frames": frames,
                        "elapsed_ms": started.elapsed().as_millis() as u64,
                        "reason": "timeout", "best_score": best_score,
                    }));
                    return Ok(1);
                }
                if !crate::win::is_window_alive(t.hwnd) {
                    t = resolve_target(&window)?;
                }
                let shot = match capture::shot_window(t.hwnd, false) {
                    Ok(s) => s,
                    Err(_) => {
                        // A replaced/recreated window is a new target, not a
                        // reason to silently keep using the old handle.
                        t = resolve_target(&window)?;
                        capture::shot_window(t.hwnd, false)?
                    }
                };
                frames += 1;
                let full = perception::template::Gray::from_rgba(shot.width, shot.height, &shot.rgba);
                let (gray, ox, oy) = match region {
                    Some(r) => match full.crop(r[0].max(0.0) as u32, r[1].max(0.0) as u32, r[2] as u32, r[3] as u32) {
                        Some(g) => (g, r[0] as i32, r[1] as i32),
                        None => (full, 0, 0),
                    },
                    None => (full, 0, 0),
                };
                let found = perception::template::find(&gray, &tpl, threshold, &[1.0], 2);
                best_score = best_score.max(found.best_seen);
                if let Some(dir) = debug.as_deref() {
                    let line = json!({
                        "frame": frames,
                        "best_score": found.best_seen,
                        "offset": [ox, oy],
                        "match": found.matches.first().map(|m| json!({
                            "rect_px": m.rect.to_array(), "score": m.score
                        })),
                    });
                    let path = std::path::Path::new(dir).join("watch-debug.jsonl");
                    let _ = std::fs::OpenOptions::new()
                        .create(true)
                        .append(true)
                        .open(path)
                        .and_then(|mut f| {
                            use std::io::Write;
                            writeln!(f, "{line}")
                        });
                }
                let hit = found.matches.first().filter(|m| m.score >= threshold);
                if let Some(m) = hit {
                    let mut r = m.rect.to_array();
                    r[0] += ox as f32;
                    r[1] += oy as f32;
                    let same = prev.map(|p| {
                        let pr = perception::coordinates::Rect::new(
                            p[0] - ox as f32, p[1] - oy as f32, p[2], p[3],
                        );
                        pr.iou(&m.rect) > 0.5
                    }).unwrap_or(false);
                    if same { streak += 1; } else { streak = 1; }
                    prev = Some(r);
                    if streak >= confirm_frames.max(1) {
                        let origin = crate::win::window_rect(t.hwnd)?;
                        // The watch frame is a window capture, so derive the
                        // capture->screen factor from the actual pixels rather
                        // than assuming a DPI convention.
                        let px_scale = if shot.width > 0 {
                            origin[2] as f32 / shot.width as f32
                        } else {
                            1.0
                        };
                        util::print_json(&json!({
                            "schema": "cua-perception-watch-v1",
                            "window": target_json(&t), "matched": true, "frames": frames,
                            "streak": streak, "elapsed_ms": started.elapsed().as_millis() as u64,
                            "score": m.score,
                            "best_score": best_score,
                            "rect_px": r,
                            "rect_screen": [
                                origin[0] as f32 + r[0] * px_scale,
                                origin[1] as f32 + r[1] * px_scale,
                                r[2] * px_scale,
                                r[3] * px_scale,
                            ],
                        }));
                        return Ok(0);
                    }
                } else {
                    streak = 0;
                    prev = None;
                }
                std::thread::sleep(std::time::Duration::from_millis(interval_ms.max(1)));
            }
        }
    }
}

fn cmd_ocr(
    window: Option<String>,
    screen: bool,
    file: Option<String>,
    max_lines: usize,
    regex: Option<String>,
    backend: &str,
    min_confidence: f32,
) -> Result<i32> {
    let max_lines = max_lines.clamp(1, 1000);
    let (width, height, rgba, source, window_json) = if let Some(path) = file {
        let img = image::open(&path)?.to_rgba8();
        (
            img.width(),
            img.height(),
            img.into_raw(),
            json!({"file": path}),
            Value::Null,
        )
    } else if screen {
        let s = capture::shot_screen(true)?;
        (s.width, s.height, s.rgba, json!({"screen": true}), Value::Null)
    } else {
        let sel = window.ok_or_else(|| anyhow!("--window, --screen or --file required"))?;
        let t = resolve_target(&sel)?;
        let cfg = util::load_config();
        safety_gate(&cfg, &t).map_err(|r| anyhow!(r))?;
        let s = capture::shot_window(t.hwnd, false)?;
        if !s.rendered {
            bail!("capture produced no content (minimized/DRM window)");
        }
        (s.width, s.height, s.rgba, json!({"window": target_json(&t)}), target_json(&t))
    };
    let (mut out, backend_used, confidence_available) = match backend {
        "windows" | "win" => (ocr::recognize(width, height, &rgba)?, "windows-ocr", false),
        "ppocr" | "paddle" | "paddleocr" => {
            let mut engine = perception::ocr_backend::AnyOcr::load(
                perception::types::OcrProfile::PaddleOcr,
            )?;
            let lines = engine.recognize(width, height, &rgba)?;
            let lines: Vec<Value> = lines
                .iter()
                .map(|l| json!({
                    "text": l.text,
                    "confidence": l.confidence,
                    "rect": [l.rect.x, l.rect.y, l.rect.w, l.rect.h],
                    "words": [],
                }))
                .collect();
            let n = lines.len();
            (
                json!({"lines": lines, "line_count": n}),
                engine.backend(),
                true,
            )
        }
        other => bail!("unknown OCR backend '{other}' (windows|ppocr)"),
    };
    let mut lines = out["lines"].as_array().cloned().unwrap_or_default();
    let re = regex
        .as_deref()
        .map(regex::Regex::new)
        .transpose()
        .map_err(|e| anyhow!("bad --regex: {e}"))?;
    for line in &mut lines {
        if !confidence_available {
            line["confidence"] = Value::Null;
        }
        let text = line["text"].as_str().unwrap_or("");
        let keep = re.as_ref().map(|r| r.is_match(text)).unwrap_or(true);
        if !keep {
            line["filtered"] = json!("regex");
        }
    }
    lines.retain(|line| {
        if line.get("filtered").is_some() {
            return false;
        }
        let conf = line["confidence"].as_f64();
        match conf {
            Some(c) => c >= min_confidence as f64,
            None => true,
        }
    });
    let text = lines
        .iter()
        .filter_map(|l| l["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n");
    out["lines"] = json!(lines);
    out["text"] = json!(text);
    out["line_count"] = json!(out["lines"].as_array().map(Vec::len).unwrap_or(0));
    out["confidence_available"] = json!(confidence_available);
    out["backend"] = json!(backend_used);
    if let Some(r) = regex {
        out["regex"] = json!(r);
    }
    out["min_confidence"] = json!(min_confidence);
    let mut out = ocr::limit_lines(out, max_lines);
    out["schema"] = json!("cua-ocr-v1");
    out["source"] = source;
    out["window"] = window_json;
    out["image"] = json!({"width": width, "height": height});
    util::print_json(&out);
    Ok(0)
}

fn cmd_cursor() -> Result<i32> {
    let (x, y) = input::cursor_pos();
    let win = window_from_point(x, y).ok().and_then(|h| {
        let root = win::root_window(h);
        win::snapshot_window(root).map(|info| {
            json!({
                "hwnd": info.hwnd, "title": info.title, "class": info.class,
                "pid": info.pid, "process": info.process, "rect": info.rect,
            })
        })
    });
    util::print_json(&json!({
        "schema": "cua-pointer-v1",
        "x": x,
        "y": y,
        "window": win,
    }));
    Ok(0)
}

fn cmd_hover(
    window: Option<String>,
    index: Option<usize>,
    x: Option<i32>,
    y: Option<i32>,
    shot_id: Option<String>,
    background: bool,
    record: Option<String>,
) -> Result<i32> {
    let argv = record_argv(&record);
    let mode = InputMode::from_background(background);
    guarded_action_req(
        ActionRequest::new("hover", argv, &record, mode)
            .with_delivery(if background { Delivery::Background } else { Delivery::Auto }),
        || {
            if let Some(sel) = &window {
                return resolve_target(sel);
            }
            if let (Some(px), Some(py)) = (x, y) {
                let h = window_from_point(px, py)?;
                let info =
                    win::snapshot_window(h).ok_or_else(|| anyhow!("cannot snapshot window under point"))?;
                return Ok(Target { info, hwnd: h });
            }
            bail!("--window (element mode) or --x/--y (coordinate mode) required")
        },
        |cfg, t| {
            safety_gate(cfg, t)?;
            if index.is_none() {
                require_shot_id(cfg, &shot_id, t)?;
            }
            Ok(())
        },
        |t| {
            let hover_at = |cx: i32, cy: i32, note: &str| -> Result<ActionReport> {
                if mode.is_background() {
                    let root = win::root_window(t.hwnd);
                    input::post_hover(root, cx, cy)?;
                    return Ok(ActionReport::new(
                        format!("{note}hovered ({cx},{cy}) via message-level input (background; pointer untouched)"),
                        None,
                    )
                    .with_route("window-message")
                    .with_extra("hoverRoute", json!("window-message"))
                    .with_extra("systemPointerMoved", json!(false)));
                }
                win::ensure_point_hits(t.hwnd, cx, cy)?;
                input::move_to(cx, cy)?;
                Ok(ActionReport::new(format!("{note}hovered at ({cx},{cy})"), None)
                    .with_route("system-pointer")
                    .with_extra("hoverRoute", json!("system-pointer"))
                    .with_extra("systemPointerMoved", json!(true)))
            };
            if let Some(idx) = index {
                match target_for_index(t.info.hwnd, idx)? {
                    ElementTarget::Rid(rid) => {
                        let (_rect, (cx, cy), name) = uia::element_center(t.hwnd, &rid)?;
                        hover_at(cx, cy, &format!("over '{}': ", name))
                    }
                    ElementTarget::Rect { rect, ctype, name } => {
                        let (cx, cy, via) = locate_rect(t.hwnd, &rect, &ctype, &name)?;
                        hover_at(cx, cy, &format!("no runtime id; {via}, "))
                    }
                }
            } else {
                // --window without --index and without a full --x/--y pair used
                // to reach an unwrap here; a missing half is a usage error.
                match (x, y) {
                    (Some(px), Some(py)) => hover_at(px, py, ""),
                    _ => bail!("hover needs --index, or both --x and --y"),
                }
            }
        },
    )
}

// ---------------- action commands ----------------

fn cmd_click(
    window: Option<String>,
    index: Option<usize>,
    x: Option<i32>,
    y: Option<i32>,
    x_pct: Option<i32>,
    y_pct: Option<i32>,
    shot_id: Option<String>,
    btn: input::ClickBtn,
    double: bool,
    strategy: &str,
    background: bool,
    delivery: Option<String>,
    consume_shot: bool,
    record: Option<String>,
    sandbox: bool,
) -> Result<i32> {
    // Percent coordinates are relative to the target window, so they require
    // --window: without it there is nothing to be relative to.
    let (x, y) = match (x_pct, y_pct) {
        (None, None) => (x, y),
        (xp, yp) => {
            let (xp, yp) = match (xp, yp) {
                (Some(a), Some(b)) => (a, b),
                _ => bail!("--x-pct and --y-pct must be given together"),
            };
            if !(0..=1000).contains(&xp) || !(0..=1000).contains(&yp) {
                bail!("--x-pct/--y-pct must be within 0..=1000");
            }
            let sel = window
                .as_ref()
                .ok_or_else(|| anyhow!("--x-pct/--y-pct require --window (percent coordinates are window-relative)"))?;
            let t = resolve_target(sel)?;
            let [rx, ry, rw, rh] = t.info.rect;
            let px = rx + (xp as i64 * rw as i64 / 1000) as i32;
            let py = ry + (yp as i64 * rh as i64 / 1000) as i32;
            (Some(px), Some(py))
        }
    };
    let requested = delivery.as_deref().map(Delivery::parse).transpose()?;
    if sandbox {
        if requested.is_some() {
            bail!("--delivery applies to the active desktop; --sandbox uses its own message-level/UIA contract");
        }
        let code = sandbox::cmd_click(window, index, x, y, shot_id, btn, double)?;
        return sandbox_recorded(code, "click", &record);
    }
    if background && requested.is_some_and(|d| d != Delivery::Background) {
        bail!("--background conflicts with --delivery {}", requested.unwrap().as_str());
    }
    let delivery = requested.unwrap_or(if background { Delivery::Background } else { Delivery::Auto });
    // The new UIA-pixel/pen ladder is opt-in: legacy --background keeps its
    // message-level contract, while --delivery background requests the stronger
    // background guarantee and its structured refusals.
    let use_background_ladder = requested == Some(Delivery::Background);
    let mode = if requested.is_none() {
        InputMode::parse(strategy, background)?
    } else {
        match delivery {
            Delivery::Auto => InputMode::parse(strategy, background)?,
            Delivery::Background => match strategy.to_ascii_lowercase().as_str() {
                "a11y" => InputMode::BackgroundA11y,
                "event" => bail!(
                    "--delivery background conflicts with strategy=event (event means real input); use --delivery foreground or strategy=auto"
                ),
                _ => InputMode::Background,
            },
            Delivery::Foreground => match strategy.to_ascii_lowercase().as_str() {
                "a11y" => InputMode::A11y,
                _ => InputMode::Event,
            },
        }
    };
    let consume_shot = consume_shot && index.is_none();
    let argv = record_argv(&record);
    guarded_action_req(
        ActionRequest::new("click", argv, &record, mode)
            .with_delivery(delivery)
            .with_consume_shot(consume_shot),
        || {
            if let Some(sel) = &window {
                return resolve_target(sel);
            }
            if let (Some(px), Some(py)) = (x, y) {
                let h = window_from_point(px, py)?;
                let info =
                    win::snapshot_window(h).ok_or_else(|| anyhow!("cannot snapshot window under point"))?;
                return Ok(Target { info, hwnd: h });
            }
            bail!("--window (element mode) or --x/--y (coordinate mode) required")
        },
        |cfg, t| {
            safety_gate(cfg, t)?;
            if index.is_some() {
                return Ok(());
            }
            require_shot_id(cfg, &shot_id, t)
        },
        |t| {
            if let Some(idx) = index {
                match target_for_index(t.info.hwnd, idx)? {
                    ElementTarget::Rid(rid) => {
                        let d = match mode {
                            InputMode::A11y | InputMode::BackgroundA11y => {
                                // strict: a missing pattern must not silently
                                // degrade to messages or the real pointer
                                uia::click_element_strict(t.hwnd, &rid, double, btn)?
                            }
                            InputMode::Background => {
                                uia::click_element_background(t.hwnd, &rid, double, btn)?
                            }
                            InputMode::Event => uia::click_element_event(t.hwnd, &rid, double, btn)?,
                            InputMode::Auto => uia::click_element(t.hwnd, &rid, double, btn)?,
                        };
                        Ok(ActionReport::new(d, Some(util::new_state_id()))
                            .with_route("uia")
                            .with_effect("unverifiable"))
                    }
                    ElementTarget::Rect { rect, ctype, name } => {
                        if mode.is_a11y_only() {
                            bail!("element {idx} has no runtime id for a11y actions (strategy=a11y forbids the rectangle/message fallback) — re-observe or use strategy=auto");
                        }
                        let (cx, cy, via) = locate_rect(t.hwnd, &rect, &ctype, &name)?;
                        if mode.is_background() {
                            let root = win::root_window(t.hwnd);
                            input::post_click(root, cx, cy, btn, double)?;
                            Ok(ActionReport::new(
                                format!("no runtime id; {via}, clicked ({cx},{cy}) via message-level input"),
                                Some(util::new_state_id()),
                            )
                            .with_delivery("background")
                            .with_route("post_message")
                            .with_effect("unverifiable"))
                        } else {
                            win::ensure_point_hits(t.hwnd, cx, cy)?;
                            input::click(cx, cy, btn, double)?;
                            Ok(ActionReport::new(
                                format!("no runtime id; {via}, clicked ({cx},{cy})"),
                                Some(util::new_state_id()),
                            )
                            .with_delivery("foreground")
                            .with_route("send_input")
                            .with_effect("unverifiable"))
                        }
                    }
                }
            } else {
                if mode.is_a11y_only() {
                    bail!("strategy=a11y cannot click raw coordinates (there is no element pattern to invoke) — use --index or strategy=auto/event");
                }
                let (x, y) = (x.ok_or_else(|| anyhow!("--index or --x/--y required"))?, y.ok_or_else(|| anyhow!("--y required"))?);
                if mode.is_background() {
                    background_click_coordinate(t, x, y, btn, double, use_background_ladder)
                } else {
                    win::ensure_point_hits(t.hwnd, x, y)?;
                    input::click(x, y, btn, double)?;
                    let suffix = if btn == input::ClickBtn::Left {
                        String::new()
                    } else {
                        format!(" ({})", btn.label())
                    };
                    Ok(ActionReport::new(
                        format!("clicked ({x},{y}) via event strategy{suffix}"),
                        Some(util::new_state_id()),
                    )
                    .with_delivery("foreground")
                    .with_route("send_input")
                    .with_effect("unverifiable"))
                }
            }
        },
    )
}

/// Coordinate background click. The explicit `--delivery background` contract
/// tries a UIA pixel hit-test, then a system-queue pen injection for classes
/// that silently drop posted input, and otherwise uses window messages. Legacy
/// `--background` keeps the message-level path unchanged.
fn background_click_coordinate(
    t: &Target,
    x: i32,
    y: i32,
    btn: input::ClickBtn,
    double: bool,
    use_ladder: bool,
) -> Result<ActionReport> {
    let root = win::root_window(t.hwnd);
    if !use_ladder {
        input::post_click(root, x, y, btn, double)?;
        return Ok(ActionReport::new(
            format!("clicked ({x},{y}) via message-level input (background; focus untouched)"),
            Some(util::new_state_id()),
        )
        .with_delivery("background")
        .with_route("post_message")
        .with_effect("unverifiable"));
    }

    let class = background::target_class(root);

    // a11y-first: a pixel click on an invokable control should use its pattern,
    // not a synthetic pointer. Right/middle/X and double have no pattern semantics.
    if btn == input::ClickBtn::Left && !double {
        match uia::click_at_point_background(root, x, y) {
            Ok(Some(detail)) => {
                return Ok(ActionReport::new(detail, Some(util::new_state_id()))
                    .with_delivery("background")
                    .with_route("uia_pixel")
                    .with_effect("unverifiable"));
            }
            Ok(None) => {}
            Err(e) => {
                return Err(anyhow!(ActionRefusal::new(
                    "background_unavailable",
                    format!(
                        "UIA pixel hit-test at ({x},{y}) failed for class '{class}': {e}"
                    )
                )
                .with_route("uia_pixel")
                .with_suggestion(
                    "retry with --delivery foreground after confirming the target is visible"
                )));
            }
        }
    }

    // the synthetic-pen fallback only has left/right semantics; middle/X drops
    // through to window messages, which carry every button
    if matches!(btn, input::ClickBtn::Left | input::ClickBtn::Right)
        && background::would_be_silently_dropped(root, background::EventKind::MouseClick)
    {
        return match background::inject_click(root, x, y, btn == input::ClickBtn::Right, double) {
            Ok(detail) => Ok(ActionReport::new(detail, Some(util::new_state_id()))
                .with_delivery("background")
                .with_route("pen")
                .with_effect("unverifiable")),
            Err(e) => Err(anyhow!(ActionRefusal::new(
                "background_unavailable",
                format!(
                    "class '{class}' drops posted mouse input; synthetic pen injection at ({x},{y}) failed: {e}"
                )
            )
            .with_route("pen")
            .with_suggestion(
                "retry with --delivery foreground; if the target is elevated, run cua elevated"
            ))),
        };
    }

    input::post_click(root, x, y, btn, double)?;
    Ok(ActionReport::new(
        format!(
            "clicked ({x},{y}) via message-level input (background; focus untouched; class '{class}')"
        ),
        Some(util::new_state_id()),
    )
    .with_delivery("background")
    .with_route("post_message")
    .with_effect("unverifiable"))
}

/// What a cached element index can be re-resolved to. Some providers (QQ Music's
/// TXGuiFoundation) hand out an empty runtime id, leaving the rectangle as the only handle.
pub enum ElementTarget {
    Rid(Vec<i32>),
    Rect { rect: [i32; 4], ctype: String, name: String },
}

fn cached_node(hwnd: isize, idx: usize) -> Result<serde_json::Value> {
    if let Some(id) = util::observation_override() {
        // an explicit binding must fail loudly instead of falling back
        match util::load_observation_nodes(hwnd) {
            Some(cache) => return node_from_cache(&cache, idx),
            None => bail!(
                "observation '{id}' not found or not of this window (--observation-id binding is strict; drop the flag or re-observe)"
            ),
        }
    }
    let cache = util::load_observation_nodes(hwnd)
        .ok_or_else(|| anyhow!("no state for this window — run 'cua state --window ...' first"))?;
    node_from_cache(&cache, idx)
}

fn node_from_cache(cache: &serde_json::Value, idx: usize) -> Result<serde_json::Value> {
    let arr = cache.as_array().ok_or_else(|| anyhow!("corrupt element cache"))?;
    arr.iter()
        .find(|n| n["i"].as_u64() == Some(idx as u64))
        .cloned()
        .ok_or_else(|| anyhow!("index {idx} not in last state (count {}) — re-observe", arr.len()))
}

pub fn target_for_index(hwnd: isize, idx: usize) -> Result<ElementTarget> {
    let node = cached_node(hwnd, idx)?;
    // Act-time guard: the cached node is the caller's claim; verify it still
    // describes the live element before any input is delivered.
    crate::guard::check(hwnd, idx, &node).map_err(|r| anyhow!(r))?;
    let rid: Vec<i32> = node["rid"]
        .as_array()
        .map(|a| a.iter().filter_map(|v| v.as_i64().map(|x| x as i32)).collect())
        .unwrap_or_default();
    if !rid.is_empty() {
        return Ok(ElementTarget::Rid(rid));
    }
    let rect: Vec<i64> = node["rect"]
        .as_array()
        .map(|a| a.iter().filter_map(|v| v.as_i64()).collect())
        .unwrap_or_default();
    if rect.len() == 4 && rect[2] > 0 && rect[3] > 0 {
        return Ok(ElementTarget::Rect {
            rect: [rect[0] as i32, rect[1] as i32, rect[2] as i32, rect[3] as i32],
            ctype: node["type"].as_str().unwrap_or_default().to_string(),
            name: node["name"].as_str().unwrap_or_default().to_string(),
        });
    }
    bail!("index {idx} has neither a runtime id nor a usable rectangle — re-observe");
}

/// Without a runtime id an index cannot be re-resolved by identity, and a churning tree
/// (QQ Music renumbers its nodes constantly) would silently send the click elsewhere.
/// Re-walk and relocate the element by name+type; use the cached rectangle only when the
/// element carries no name to search for.
pub fn locate_rect(hwnd: windows::Win32::Foundation::HWND, rect: &[i32; 4], ctype: &str, name: &str) -> Result<(i32, i32, String)> {
    let cached = (rect[0] + rect[2] / 2, rect[1] + rect[3] / 2);
    if name.trim().is_empty() {
        return Ok((cached.0, cached.1, "cached rect (unnamed element)".into()));
    }
    let hits = uia::ground(hwnd, name).unwrap_or_default();
    let mut best: Option<&uia::Node> = None;
    for n in hits.iter() {
        let exact_name = n.name == name;
        let same_type = n.ctype.eq_ignore_ascii_case(ctype);
        if !exact_name && !same_type {
            continue;
        }
        match best {
            Some(b) => {
                let better = (exact_name && b.name != name) || (same_type && b.ctype != ctype);
                if better {
                    best = Some(n);
                }
            }
            None => best = Some(n),
        }
    }
    match best {
        Some(n) => Ok((
            n.rect[0] + n.rect[2] / 2,
            n.rect[1] + n.rect[3] / 2,
            format!("re-located '{}' by name+type", n.name),
        )),
        None => bail!(
            "index has no runtime id and '{}' is no longer in the tree — re-observe before acting",
            name
        ),
    }
}

pub fn rid_for_index(hwnd: isize, idx: usize) -> Result<Vec<i32>> {
    match target_for_index(hwnd, idx)? {
        ElementTarget::Rid(rid) => Ok(rid),
        ElementTarget::Rect { .. } => bail!(
            "index {idx} has no runtime id: this app's UIA provider does not expose one, so pattern \
             actions cannot target it — use 'click --index' (falls back to its rectangle) or --x/--y"
        ),
    }
}

fn cmd_type(
    text: &str,
    window: Option<String>,
    index: Option<usize>,
    interval_ms: u64,
    background: bool,
    replace: bool,
    submit: bool,
    paste: bool,
    verify: bool,
    no_clipboard_restore: bool,
    record: Option<String>,
    sandbox: bool,
) -> Result<i32> {
    if interval_ms > 500 {
        bail!("--interval-ms must be between 0 and 500");
    }
    let interval = std::time::Duration::from_millis(interval_ms);
    if sandbox {
        if paste || verify {
            bail!("--paste/--verify are not available in the sandbox (no shared clipboard/focused UIA)");
        }
        let code = sandbox::cmd_type(&text, window, index)?;
        return sandbox_recorded(code, "type", &record);
    }
    if verify && !paste {
        bail!("--verify only applies to --paste (per-character typing has no atomic readback point)");
    }
    if no_clipboard_restore && !paste {
        bail!("--no-clipboard-restore only applies to --paste");
    }
    if paste && background {
        bail!("--paste delivers a real Ctrl+V and needs the foreground; drop --background");
    }
    let argv = record_argv(&record);
    let text = text.to_string();
    // These two need real key state (select-all, Enter), which the message-level
    // route cannot produce faithfully.
    if background && (replace || submit) {
        bail!("--replace/--submit need real input; drop --background or drop those flags");
    }
    let mode = InputMode::from_background(background);
    guarded_action_req(
        ActionRequest::new("type", argv, &record, mode)
            .with_delivery(if background { Delivery::Background } else { Delivery::Auto }),
        || match &window {
            Some(sel) => resolve_target(sel),
            None => {
                let h = win::foreground_hwnd();
                let info = win::snapshot_window(h).ok_or_else(|| anyhow!("no foreground window"))?;
                Ok(Target { info, hwnd: h })
            }
        },
        |cfg, t| safety_gate(cfg, t),
        |t| -> Result<ActionReport> {
            if mode.is_background() {
                let root = win::root_window(t.hwnd);
                match index {
                    Some(idx) => {
                        // aim the WM_CHAR stream at this element's field
                        let (cx, cy) = match target_for_index(t.info.hwnd, idx)? {
                            ElementTarget::Rid(rid) => uia::element_center(t.hwnd, &rid)?.1,
                            ElementTarget::Rect { rect, ctype, name } => {
                                let (cx, cy, _via) = locate_rect(t.hwnd, &rect, &ctype, &name)?;
                                (cx, cy)
                            }
                        };
                        let n = input::post_type_at_point(root, cx, cy, &text)?;
                        return Ok((
                            format!("typed {n} units into element {idx} via message-level input (background; focus untouched)"),
                            None,
                        )
                            .into());
                    }
                    None => {
                        let target = input::find_input_target(root);
                        let n = input::post_type(target, &text)?;
                        return Ok((
                            format!("typed {n} units via message-level input (background; focus untouched)"),
                            None,
                        )
                            .into());
                    }
                }
            }
            if window.is_some() {
                require_foreground(t.hwnd)?;
            }
            if !win::is_foreground(t.hwnd) {
                bail!("focus moved away from the target before typing; nothing was typed — re-focus it or use --background");
            }
            if let Some(idx) = index {
                // Foreground typing goes to the focused control; move focus to
                // the requested element first so `--index` works in both modes.
                let rid = rid_for_index(t.info.hwnd, idx)?;
                uia::focus_element(t.hwnd, &rid)?;
                std::thread::sleep(std::time::Duration::from_millis(30));
            }
            if replace {
                // Select-all then overwrite: the natural meaning of "replace".
                let select_all = input::parse_combo("ctrl+a")?;
                input::press_combo(&select_all)?;
                std::thread::sleep(std::time::Duration::from_millis(30));
            }
            if paste {
                let mut clip: Option<clipboard::PrivatePaste> = if no_clipboard_restore {
                    clipboard_set(&text)?;
                    None
                } else {
                    match clipboard::PrivatePaste::begin(&text) {
                        Ok(c) => Some(c),
                        Err(e) => {
                            let msg = format!("{e:#}");
                            if msg.contains("CLIPBOARD_") {
                                return Err(anyhow!(ActionRefusal::new(
                                    "clipboard_unavailable",
                                    msg
                                )
                                .with_suggestion(
                                    "free the clipboard (or close the app holding it) and retry, or pass --no-clipboard-restore"
                                )));
                            }
                            return Err(e);
                        }
                    }
                };
                std::thread::sleep(std::time::Duration::from_millis(30));
                if let Some(c) = &clip {
                    if let Err(code) = c.verify_ours() {
                        let detail = match code {
                            "clipboard_preempted" => {
                                "the clipboard changed after the private transaction started (a user or app copied something); Ctrl+V was NOT sent"
                            }
                            "clipboard_busy" => {
                                "the clipboard is held by another process; Ctrl+V was NOT sent"
                            }
                            _ => "private clipboard ownership was lost; Ctrl+V was NOT sent",
                        };
                        return Err(anyhow!(ActionRefusal::new(code, detail).with_suggestion(
                            "retry when the clipboard is free, or pass --no-clipboard-restore"
                        )));
                    }
                }
                let paste_combo = input::parse_combo("ctrl+v")?;
                input::press_combo(&paste_combo)?;
                // Give the target's paste handler time to update its UIA value.
                std::thread::sleep(std::time::Duration::from_millis(160));
                if input::escape_down() {
                    let clip_status = finish_clipboard(&mut clip);
                    bail!("user pressed Esc during paste; clipboard {clip_status}");
                }
                let chars = text.chars().count();
                if verify {
                    let check = paste_readback(&text, t.info.pid);
                    let matched = check["match"].as_bool().unwrap_or(false);
                    let clip_status = finish_clipboard(&mut clip);
                    if !matched {
                        return Ok(
                            ActionReport::new(
                                format!(
                                    "pasted {chars} chars via clipboard but readback did not match; clipboard {clip_status}"
                                ),
                                None,
                            )
                            .with_route("send_input")
                            .with_extra("paste_verify", check)
                            .with_extra("clipboard_restore", json!(clip_status))
                            .failed_after_dispatch(
                                "paste_verify_failed",
                                "readback mismatch — Enter was NOT sent; check focus/clipboard contents, or drop --verify and inspect with get-value",
                            ),
                        );
                    }
                    if submit {
                        std::thread::sleep(std::time::Duration::from_millis(30));
                        let enter = input::parse_combo("enter")?;
                        input::press_combo(&enter)?;
                    }
                    let method = check["method"].as_str().unwrap_or("uia");
                    return Ok(ActionReport::new(
                        format!(
                            "pasted {chars} chars via clipboard (Ctrl+V), verified via {method}{}; clipboard {clip_status}",
                            if submit { ", submitted" } else { "" }
                        ),
                        None,
                    )
                    .with_route("send_input")
                    .with_effect("verified")
                    .with_extra("paste_verify", check)
                    .with_extra("clipboard_restore", json!(clip_status)));
                }
                if submit {
                    std::thread::sleep(std::time::Duration::from_millis(30));
                    let enter = input::parse_combo("enter")?;
                    input::press_combo(&enter)?;
                }
                let clip_status = finish_clipboard(&mut clip);
                return Ok(ActionReport::new(
                    format!(
                        "pasted {chars} chars via clipboard (Ctrl+V){}; clipboard {clip_status}",
                        if submit { ", submitted" } else { "" }
                    ),
                    None,
                )
                .with_route("send_input")
                .with_effect("unverifiable")
                .with_extra("paste_verify", json!({"requested": false}))
                .with_extra("clipboard_restore", json!(clip_status)));
            }
            input::type_text_with_interval(&text, interval)?;
            if submit {
                std::thread::sleep(std::time::Duration::from_millis(30));
                let enter = input::parse_combo("enter")?;
                input::press_combo(&enter)?;
            }
            let how = match (replace, submit) {
                (true, true) => " (replaced, submitted)",
                (true, false) => " (replaced)",
                (false, true) => " (submitted)",
                (false, false) => "",
            };
            let where_ = index
                .map(|i| format!(" into element {i}"))
                .unwrap_or_default();
            Ok((format!("typed {} chars{where_}{how}", text.chars().count()), None).into())
        },
    )
}

fn normalize_newlines(s: &str) -> String {
    s.replace("\r\n", "\n").replace('\r', "\n")
}

fn finish_clipboard(clip: &mut Option<clipboard::PrivatePaste>) -> String {
    match clip {
        Some(c) => c.restore(),
        None => "kept".into(),
    }
}

/// Compare the text a paste intended with what the focused control reports.
/// Controls that rewrite line endings are matched after normalization; a
/// different process owning the focus is called out instead of blamed on paste.
fn paste_readback(expected: &str, target_pid: u32) -> Value {
    match uia::focused_value(200_000) {
        Ok((pid, ctype, method, actual)) => {
            if pid != target_pid {
                return json!({
                    "requested": true,
                    "match": false,
                    "reason": "focus_elsewhere",
                    "focused_pid": pid,
                    "target_pid": target_pid,
                    "method": method,
                    "control_type": ctype,
                });
            }
            let e = normalize_newlines(expected);
            let a = normalize_newlines(&actual);
            let exact = e == a;
            let trailing_ok = !exact && e.trim_end_matches('\n') == a.trim_end_matches('\n');
            json!({
                "requested": true,
                "match": exact || trailing_ok,
                "normalized_trailing_newline": trailing_ok && !exact,
                "method": method,
                "control_type": ctype,
                "expected_chars": e.chars().count(),
                "actual_chars": a.chars().count(),
            })
        }
        Err(e) => json!({
            "requested": true,
            "match": false,
            "reason": "unreadable",
            "error": e.to_string(),
        }),
    }
}

fn cmd_key(
    keys: &str,
    window: Option<String>,
    confirm: bool,
    background: bool,
    raw: bool,
    record: Option<String>,
    sandbox: bool,
) -> Result<i32> {
    if sandbox {
        let code = sandbox::cmd_key(&keys, window, confirm)?;
        return sandbox_recorded(code, "key", &record);
    }
    let argv = record_argv(&record);
    let combo = input::parse_combo(keys)?;
    let keys = keys.to_string();
    // Bare printable keys are text by default (an active IME would otherwise
    // swallow the letter). --raw keeps them as keycode gestures for targets
    // that read event.keycode instead of characters.
    let text = if raw { None } else { combo.text.clone() };
    let mode = InputMode::from_background(background);
    guarded_action_req(
        ActionRequest::new("key", argv, &record, mode)
            .with_delivery(if background { Delivery::Background } else { Delivery::Auto }),
        || match &window {
            Some(sel) => resolve_target(sel),
            None => {
                let h = win::foreground_hwnd();
                let info = win::snapshot_window(h).ok_or_else(|| anyhow!("no foreground window"))?;
                Ok(Target { info, hwnd: h })
            }
        },
        |cfg, t| {
            safety_gate(cfg, t)?;
            // Always-Confirm: alt+f4 matched on the parsed combo (order/spacing-proof)
            if input::is_alt_f4(&combo) && !confirm {
                return Err("refused: 'alt+f4' is Always-Confirm level — pass --confirm".into());
            }
            Ok(())
        },
        |t| {
            if mode.is_background() {
                let root = win::root_window(t.hwnd);
                let target = input::find_input_target(root);
                if let Some(text) = &text {
                    let n = input::post_type(target, text)?;
                    return Ok((
                        format!("typed {n} printable units for key '{keys}' via message-level input (background)"),
                        None,
                    ));
                }
                input::post_key(target, &combo, raw)?;
                let detail = if raw {
                    format!("pressed {keys} as a keycode via message-level input (background; raw, no WM_CHAR, shortcuts reading raw key state need foreground)")
                } else {
                    format!("pressed {keys} via message-level input (background; shortcuts reading raw key state need foreground)")
                };
                return Ok((detail, None));
            }
            if window.is_some() {
                require_foreground(t.hwnd)?;
            }
            if !win::is_foreground(t.hwnd) {
                bail!("focus moved away from the target before sending keys; nothing was typed — re-focus it or use --background");
            }
            if let Some(text) = &text {
                input::type_text(text)?;
                return Ok((
                    format!("typed printable key '{keys}' as text (IME-safe; use --raw for a keycode, or ctrl/alt combos for shortcuts)"),
                    None,
                ));
            }
            input::press_combo(&combo)?;
            let detail = if raw && combo.ch.is_some() {
                format!("pressed '{keys}' as a physical key (raw; keycode delivered, no text inserted)")
            } else {
                format!("pressed {keys}")
            };
            Ok((detail, None))
        },
    )
}

fn scroll_probe(hwnd: windows::Win32::Foundation::HWND) -> (Option<String>, Option<(f64, f64)>) {
    let frame = crate::capture::shot_window(hwnd, false)
        .ok()
        .map(|s| util::frame_fingerprint(&s));
    let offsets = uia::scroll_offsets(hwnd);
    (frame, offsets)
}

fn scroll_evidence(
    before: &(Option<String>, Option<(f64, f64)>),
    after: &(Option<String>, Option<(f64, f64)>),
) -> Value {
    let frame_changed = match (&before.0, &after.0) {
        (Some(a), Some(b)) => Some(a != b),
        _ => None,
    };
    let delta = match (before.1, after.1) {
        (Some((h1, v1)), Some((h2, v2))) => Some(json!({
            "h": h2 - h1,
            "v": v2 - v1,
        })),
        _ => None,
    };
    let uia_moved = delta
        .as_ref()
        .map(|d| {
            d["h"].as_f64().unwrap_or(0.0).abs() > 0.01
                || d["v"].as_f64().unwrap_or(0.0).abs() > 0.01
        });
    let moved = match (frame_changed, uia_moved) {
        (Some(true), _) | (_, Some(true)) => Some(true),
        (Some(false), Some(false)) => Some(false),
        (Some(false), None) | (None, Some(false)) => Some(false),
        _ => None,
    };
    let evidence = match (frame_changed.is_some(), uia_moved.is_some()) {
        (true, true) => "frame+uia",
        (true, false) => "frame",
        (false, true) => "uia",
        _ => "none",
    };
    json!({
        "moved": moved,
        "evidence": evidence,
        "frame_changed": frame_changed,
        "uia_delta": delta,
    })
}

fn cmd_scroll(
    dx: i32,
    dy: i32,
    x: Option<i32>,
    y: Option<i32>,
    window: Option<String>,
    shot_id: Option<String>,
    background: bool,
    record: Option<String>,
    sandbox: bool,
) -> Result<i32> {
    if sandbox {
        let code = sandbox::cmd_scroll(dx, dy, x, y, window, shot_id)?;
        return sandbox_recorded(code, "scroll", &record);
    }
    let argv = record_argv(&record);
    let mode = InputMode::from_background(background);
    guarded_action_req(
        ActionRequest::new("scroll", argv, &record, mode)
            .with_delivery(if background { Delivery::Background } else { Delivery::Auto }),
        || {
            let t = match &window {
                Some(sel) => Some(resolve_target(sel)?),
                None => None,
            };
            // need a Target even when window omitted: use point/foreground
            match t {
                Some(t) => Ok(t),
                None => {
                    let (px, py) = match (x, y) {
                        (Some(a), Some(b)) => (a, b),
                        _ => input::cursor_pos(),
                    };
                    // find window under point for receipt/safety
                    let h = window_from_point(px, py)?;
                    let info = win::snapshot_window(h).ok_or_else(|| anyhow!("cannot snapshot window under point"))?;
                    Ok(Target { info, hwnd: h })
                }
            }
        },
        |cfg, t| {
            safety_gate(cfg, t)?;
            // explicit coordinates are a coordinate action: same screenshotId guard
            if x.is_some() && y.is_some() {
                require_shot_id(cfg, &shot_id, t)?;
            }
            Ok(())
        },
        |t| {
            let (px, py) = match (x, y) {
                (Some(a), Some(b)) => (a, b),
                _ => {
                    let r = t.info.rect;
                    (r[0] + r[2] / 2, r[1] + r[3] / 2)
                }
            };
            let before = scroll_probe(t.hwnd);
            if mode.is_background() {
                let root = win::root_window(t.hwnd);
                input::post_scroll(root, px, py, dx, dy)?;
                std::thread::sleep(std::time::Duration::from_millis(140));
                let ev = scroll_evidence(&before, &scroll_probe(t.hwnd));
                let moved = ev["moved"].as_bool() == Some(true);
                return Ok(ActionReport::new(
                    format!("scrolled dx={dx} dy={dy} at ({px},{py}) via message-level input (background; focus untouched)"),
                    None,
                )
                .with_effect(if moved { "verified" } else { "unverifiable" })
                .with_extra("scroll_evidence", ev));
            }
            // best effort: wheel messages follow the pointer on Win10+, so raising is
            // only needed for "scroll inactive windows = off"; never fail the scroll on it
            if window.is_some() {
                let _ = win::activate_window(t.hwnd);
            }
            win::ensure_point_hits(t.hwnd, px, py)?;
            input::scroll(px, py, dx, dy)?;
            std::thread::sleep(std::time::Duration::from_millis(140));
            let ev = scroll_evidence(&before, &scroll_probe(t.hwnd));
            let moved = ev["moved"].as_bool() == Some(true);
            Ok(ActionReport::new(format!("scrolled dx={dx} dy={dy} at ({px},{py})"), None)
                .with_effect(if moved { "verified" } else { "unverifiable" })
                .with_extra("scroll_evidence", ev))
        },
    )
}

/// Keyboard input goes to whatever the OS has focused, so a window we could not raise means
/// the keystrokes would land in the user's application. Refuse instead of misfiring.
fn require_foreground(hwnd: windows::Win32::Foundation::HWND) -> Result<()> {
    if win::activate_window(hwnd)? {
        return Ok(());
    }
    bail!(
        "cannot bring this window to the foreground (Windows focus-steal protection), so nothing \
         was typed — use --background, an a11y action (set-value/toggle/click --index), or ask \
         the user to click it first"
    )
}

fn window_from_point(x: i32, y: i32) -> Result<windows::Win32::Foundation::HWND> {
    use windows::Win32::Foundation::POINT;
    use windows::Win32::UI::WindowsAndMessaging::WindowFromPoint;
    let h = unsafe { WindowFromPoint(POINT { x, y }) };
    if h.is_invalid() {
        bail!("no window at point");
    }
    Ok(h)
}

fn cmd_drag(x1: i32, y1: i32, x2: i32, y2: i32, shot_id: Option<String>, background: bool, record: Option<String>, sandbox: bool) -> Result<i32> {
    if sandbox {
        let code = sandbox::cmd_drag(x1, y1, x2, y2, None, shot_id)?;
        return sandbox_recorded(code, "drag", &record);
    }
    let argv = record_argv(&record);
    let mode = InputMode::from_background(background);
    guarded_action_req(
        ActionRequest::new("drag", argv, &record, mode)
            .with_delivery(if background { Delivery::Background } else { Delivery::Auto }),
        || {
            // target = window under start point
            let h = window_from_point(x1, y1)?;
            let info = win::snapshot_window(h).ok_or_else(|| anyhow!("cannot snapshot window"))?;
            Ok(Target { info, hwnd: h })
        },
        |cfg, t| {
            safety_gate(cfg, t)?;
            require_shot_id(cfg, &shot_id, t)
        },
        |t| {
            if mode.is_background() {
                let root = win::root_window(t.hwnd);
                input::post_drag(root, x1, y1, x2, y2)?;
                return Ok((
                    format!("dragged ({x1},{y1})->({x2},{y2}) via message-level input (background; cursor untouched)"),
                    Some(util::new_state_id()),
                ));
            }
            input::drag(x1, y1, x2, y2)?;
            Ok((format!("dragged ({x1},{y1})->({x2},{y2})"), Some(util::new_state_id())))
        },
    )
}

fn parse_points(raw: &str) -> Result<Vec<(i32, i32)>> {
    let v: Value = serde_json::from_str(raw).map_err(|e| anyhow!("--points must be JSON: {e}"))?;
    let arr = v.as_array().ok_or_else(|| anyhow!("--points must be a JSON array"))?;
    let mut pts = Vec::new();
    if arr.iter().all(Value::is_array) {
        for p in arr {
            let pair = p.as_array().filter(|a| a.len() == 2).ok_or_else(|| {
                anyhow!("each point must be [x,y]; got {p}")
            })?;
            let x = pair[0].as_i64().ok_or_else(|| anyhow!("point x is not an integer"))? as i32;
            let y = pair[1].as_i64().ok_or_else(|| anyhow!("point y is not an integer"))? as i32;
            pts.push((x, y));
        }
    } else {
        let nums: Vec<i64> = arr
            .iter()
            .map(|n| n.as_i64().ok_or_else(|| anyhow!("flat point list contains a non-integer")))
            .collect::<Result<_>>()?;
        if nums.len() % 2 != 0 {
            bail!("flat point list needs an even number of coordinates");
        }
        for c in nums.chunks(2) {
            pts.push((c[0] as i32, c[1] as i32));
        }
    }
    if pts.len() < 2 {
        bail!("drag-path needs at least 2 points (got {})", pts.len());
    }
    if pts.len() > 1024 {
        bail!("drag-path accepts at most 1024 points (got {})", pts.len());
    }
    Ok(pts)
}

fn cmd_drag_path(
    points: &str,
    shot_id: Option<String>,
    start_delay: u64,
    press_delay: u64,
    step_delay: u64,
    release_delay: u64,
    record: Option<String>,
) -> Result<i32> {
    let pts = parse_points(points)?;
    let argv = record_argv(&record);
    let timing = input::DragTiming {
        start_ms: start_delay,
        press_ms: press_delay,
        step_ms: step_delay,
        release_ms: release_delay,
    };
    guarded_action_req(
        ActionRequest::new("drag-path", argv, &record, InputMode::Auto),
        || {
            let h = window_from_point(pts[0].0, pts[0].1)?;
            let info = win::snapshot_window(h).ok_or_else(|| anyhow!("cannot snapshot window"))?;
            Ok(Target { info, hwnd: h })
        },
        |cfg, t| {
            safety_gate(cfg, t)?;
            require_shot_id(cfg, &shot_id, t)
        },
        |_t| {
            input::drag_path(&pts, &timing)?;
            Ok((
                format!(
                    "dragged through {} points from ({},{}) to ({},{})",
                    pts.len(),
                    pts[0].0,
                    pts[0].1,
                    pts[pts.len() - 1].0,
                    pts[pts.len() - 1].1
                ),
                Some(util::new_state_id()),
            ))
        },
    )
}

fn cmd_set_value(sel: &str, index: usize, value: &str, record: Option<String>, sandbox: bool) -> Result<i32> {
    if sandbox {
        let code = sandbox::cmd_set_value(sel, index, &value)?;
        return sandbox_recorded(code, "set-value", &record);
    }
    let argv = record_argv(&record);
    let value = value.to_string();
    guarded_action(
        "set-value",
        argv,
        &record,
        || resolve_target(sel),
        |cfg, t| safety_gate(cfg, t),
        |t| {
            let rid = rid_for_index(t.info.hwnd, index)?;
            let d = uia::set_value_element(t.hwnd, &rid, &value)?;
            Ok((d, Some(util::new_state_id())))
        },
    )
}

fn cmd_get_value(sel: &str, index: usize, sandbox: bool) -> Result<i32> {
    if sandbox {
        return sandbox::cmd_get_value(sel, index);
    }
    let t = resolve_target(sel)?;
    let rid = rid_for_index(t.info.hwnd, index)?;
    let v = uia::get_value_element(t.hwnd, &rid)?;
    util::print_json(&json!({
        "schema": "cua-value-v1",
        "window": target_json(&t),
        "index": index,
        "value": v,
    }));
    Ok(0)
}

fn cmd_toggle(sel: &str, index: usize, desired: Option<bool>, record: Option<String>, sandbox: bool) -> Result<i32> {
    if sandbox {
        if desired.is_some() {
            bail!("--on/--off applies to the active desktop; sandbox toggle uses the current state");
        }
        let code = sandbox::cmd_toggle(sel, index)?;
        return sandbox_recorded(code, "toggle", &record);
    }
    let argv = record_argv(&record);
    guarded_action(
        "toggle",
        argv,
        &record,
        || resolve_target(sel),
        |cfg, t| safety_gate(cfg, t),
        |t| {
            let rid = rid_for_index(t.info.hwnd, index)?;
            let (d, state) = match desired {
                Some(on) => {
                    let (d, state, _) = uia::set_toggle_element(t.hwnd, &rid, on)?;
                    (d, state)
                }
                None => uia::toggle_element(t.hwnd, &rid)?,
            };
            Ok((format!("{d} (now {state})"), Some(util::new_state_id())))
        },
    )
}

fn cmd_select(sel: &str, index: usize, record: Option<String>, sandbox: bool) -> Result<i32> {
    if sandbox {
        let code = sandbox::cmd_select(sel, index)?;
        return sandbox_recorded(code, "select", &record);
    }
    let argv = record_argv(&record);
    guarded_action(
        "select",
        argv,
        &record,
        || resolve_target(sel),
        |cfg, t| safety_gate(cfg, t),
        |t| {
            let rid = rid_for_index(t.info.hwnd, index)?;
            let (d, selected) = uia::select_element(t.hwnd, &rid)?;
            Ok((format!("{d} (selected={selected})"), Some(util::new_state_id())))
        },
    )
}

fn cmd_select_many(
    sel: &str,
    index: usize,
    record: Option<String>,
    sandbox: bool,
    add: bool,
) -> Result<i32> {
    let cmd = if add { "select-add" } else { "select-remove" };
    if sandbox {
        let code = sandbox::cmd_select_many(sel, index, add)?;
        return sandbox_recorded(code, cmd, &record);
    }
    let argv = record_argv(&record);
    guarded_action(
        cmd,
        argv,
        &record,
        || resolve_target(sel),
        |cfg, t| safety_gate(cfg, t),
        |t| {
            let rid = rid_for_index(t.info.hwnd, index)?;
            let d = if add {
                uia::select_add_element(t.hwnd, &rid)?
            } else {
                uia::select_remove_element(t.hwnd, &rid)?
            };
            Ok((d, Some(util::new_state_id())))
        },
    )
}

fn cmd_expand(sel: &str, index: usize, record: Option<String>, sandbox: bool) -> Result<i32> {
    if sandbox {
        let code = sandbox::cmd_expand(sel, index)?;
        return sandbox_recorded(code, "expand", &record);
    }
    let argv = record_argv(&record);
    guarded_action(
        "expand",
        argv,
        &record,
        || resolve_target(sel),
        |cfg, t| safety_gate(cfg, t),
        |t| {
            let rid = rid_for_index(t.info.hwnd, index)?;
            let (d, state) = uia::expand_element(t.hwnd, &rid)?;
            Ok((format!("{d} (now {state})"), Some(util::new_state_id())))
        },
    )
}

fn cmd_collapse(sel: &str, index: usize, record: Option<String>, sandbox: bool) -> Result<i32> {
    if sandbox {
        let code = sandbox::cmd_collapse(sel, index)?;
        return sandbox_recorded(code, "collapse", &record);
    }
    let argv = record_argv(&record);
    guarded_action(
        "collapse",
        argv,
        &record,
        || resolve_target(sel),
        |cfg, t| safety_gate(cfg, t),
        |t| {
            let rid = rid_for_index(t.info.hwnd, index)?;
            let (d, state) = uia::collapse_element(t.hwnd, &rid)?;
            Ok((format!("{d} (now {state})"), Some(util::new_state_id())))
        },
    )
}

fn cmd_actions(sel: &str, index: usize) -> Result<i32> {
    let t = resolve_target(sel)?;
    let rid = rid_for_index(t.info.hwnd, index)?;
    let names = actions::names(t.info.hwnd, &rid)?;
    util::print_json(&json!({
        "schema": "cua-actions-v1",
        "window": target_json(&t),
        "index": index,
        "actions": names,
    }));
    Ok(0)
}

fn cmd_action_schema(name: &str) -> Result<i32> {
    let schema = actions::schema(name)?;
    util::print_json(&schema);
    Ok(0)
}

fn cmd_action(
    sel: &str,
    index: usize,
    name: &str,
    argument: Option<&str>,
    confirm: bool,
    record: Option<String>,
) -> Result<i32> {
    if name == "Close" && !confirm {
        let r = Receipt::new("action").refused(
            json!({"window": sel, "index": index, "action": name}),
            "refused: 'Close' is Always-Confirm level — pass --confirm",
        );
        r.print();
        return Ok(r.exit_code());
    }
    let arg = match argument {
        None => None,
        Some(raw) => {
            let body = if let Some(path) = raw.strip_prefix('@') {
                std::fs::read_to_string(path)
                    .with_context(|| format!("read action argument {path}"))?
            } else {
                raw.to_string()
            };
            let value: Value = serde_json::from_str(&body)
                .with_context(|| format!("--argument must be JSON: {body}"))?;
            Some(value)
        }
    };
    let argv = record_argv(&record);
    guarded_action_req(
        ActionRequest::new("action", argv, &record, InputMode::A11y),
        || resolve_target(sel),
        |cfg, t| safety_gate(cfg, t),
        |t| {
            let rid = rid_for_index(t.info.hwnd, index)?;
            let d = actions::perform(t.info.hwnd, &rid, name, arg.as_ref())?;
            Ok((d, Some(util::new_state_id())))
        },
    )
}

fn cmd_select_text(
    sel: &str,
    index: usize,
    text: &str,
    prefix: Option<&str>,
    suffix: Option<&str>,
    selection_type: &str,
    record: Option<String>,
) -> Result<i32> {
    let argv = record_argv(&record);
    guarded_action_req(
        ActionRequest::new("select-text", argv, &record, InputMode::A11y),
        || resolve_target(sel),
        |cfg, t| safety_gate(cfg, t),
        |t| {
            let rid = rid_for_index(t.info.hwnd, index)?;
            uia::select_text_element(t.hwnd, &rid, text, prefix, suffix, selection_type)
        },
    )
}

fn cmd_set_range(sel: &str, index: usize, value: f64, record: Option<String>, sandbox: bool) -> Result<i32> {
    if sandbox {
        let code = sandbox::cmd_set_range(sel, index, value)?;
        return sandbox_recorded(code, "set-range", &record);
    }
    let argv = record_argv(&record);
    guarded_action(
        "set-range",
        argv,
        &record,
        || resolve_target(sel),
        |cfg, t| safety_gate(cfg, t),
        |t| {
            let rid = rid_for_index(t.info.hwnd, index)?;
            let d = uia::set_range_element(t.hwnd, &rid, value)?;
            Ok((d, Some(util::new_state_id())))
        },
    )
}

pub(crate) fn parse_pair(spec: &str) -> Result<(f64, f64)> {
    let mut it = spec.split([',', 'x', ' ']).filter(|p| !p.is_empty());
    let a: f64 = it.next().ok_or_else(|| anyhow!("expected \"a,b\""))?.parse()?;
    let b: f64 = it.next().ok_or_else(|| anyhow!("expected \"a,b\""))?.parse()?;
    Ok((a, b))
}

fn cmd_grid(sel: &str, index: usize, row: Option<i32>, col: Option<i32>, invoke: bool, max_cells: usize) -> Result<i32> {
    let t = resolve_target(sel)?;
    let cfg = util::load_config();
    if let Err(reason) = safety_gate(&cfg, &t) {
        let r = Receipt::new("grid").refused(target_json(&t), &reason);
        r.print();
        return Ok(r.exit_code());
    }
    let rid = rid_for_index(t.info.hwnd, index)?;
    let name = t
        .info
        .title
        .clone();
    let out = match (row, col) {
        (Some(r), Some(c)) => uia::grid_cell(t.hwnd, &rid, r, c, invoke, false)?,
        _ => uia::grid_dump(t.hwnd, &rid, max_cells)?,
    };
    util::print_json(&json!({
        "schema": "cua-grid-v1",
        "window": target_json(&t),
        "index": index,
        "element": name,
        "grid": out,
    }));
    Ok(0)
}

fn cmd_transform(
    sel: &str,
    index: usize,
    move_to: Option<String>,
    size: Option<String>,
    zoom: Option<f64>,
    record: Option<String>,
) -> Result<i32> {
    let argv = record_argv(&record);
    let mov = move_to.as_deref().map(parse_pair).transpose()?;
    let sz = size.as_deref().map(parse_pair).transpose()?;
    guarded_action(
        "transform",
        argv,
        &record,
        || resolve_target(sel),
        |cfg, t| safety_gate(cfg, t),
        |t| {
            let rid = rid_for_index(t.info.hwnd, index)?;
            if mov.is_none() && sz.is_none() && zoom.is_none() {
                let caps = uia::transform_report(t.hwnd, &rid)?;
                return Ok((format!("capabilities: {}", caps), None));
            }
            let d = uia::transform_do(t.hwnd, &rid, mov, sz, zoom)?;
            Ok((d, None))
        },
    )
}

fn cmd_realize(sel: &str, index: usize) -> Result<i32> {
    let t = resolve_target(sel)?;
    let cfg = util::load_config();
    if let Err(reason) = safety_gate(&cfg, &t) {
        let r = Receipt::new("realize").refused(target_json(&t), &reason);
        r.print();
        return Ok(r.exit_code());
    }
    let rid = rid_for_index(t.info.hwnd, index)?;
    let d = uia::realize(t.hwnd, &rid)?;
    util::print_json(&json!({
        "schema": "cua-realize-v1",
        "window": target_json(&t),
        "index": index,
        "detail": d,
    }));
    Ok(0)
}

fn cmd_table(sel: &str, index: usize, max_headers: usize, sandbox: bool) -> Result<i32> {
    if sandbox {
        return sandbox::cmd_table(sel, index, max_headers);
    }
    let t = resolve_target(sel)?;
    let rid = rid_for_index(t.info.hwnd, index)?;
    let table = uia::table_element(t.hwnd, &rid, max_headers)?;
    util::print_json(&json!({
        "schema": "cua-table-v1",
        "window": target_json(&t),
        "index": index,
        "table": table,
    }));
    Ok(0)
}

fn cmd_find_item(
    sel: &str,
    index: usize,
    property: &str,
    value: &str,
    sandbox: bool,
) -> Result<i32> {
    if sandbox {
        return sandbox::cmd_find_item(sel, index, property, value);
    }
    let t = resolve_target(sel)?;
    let rid = rid_for_index(t.info.hwnd, index)?;
    let item = uia::find_item_element(t.hwnd, &rid, property, value)?;
    util::print_json(&json!({
        "schema": "cua-item-v1",
        "window": target_json(&t),
        "index": index,
        "property": property,
        "value": value,
        "found": true,
        "element": item,
    }));
    Ok(0)
}

fn cmd_text(
    sel: &str,
    index: Option<usize>,
    max_chars: usize,
    depth: usize,
    sandbox: bool,
) -> Result<i32> {
    if sandbox {
        let idx = index.ok_or_else(|| {
            anyhow!("--sandbox text needs --index (whole-window UIA walks run in the active session)")
        })?;
        return sandbox::cmd_text(sel, idx, max_chars);
    }
    let t = resolve_target(sel)?;
    if let Some(index) = index {
        let rid = rid_for_index(t.info.hwnd, index)?;
        let (text, source, truncated) = uia::text_element_with_source(t.hwnd, &rid, max_chars)?;
        util::print_json(&json!({
            "schema": "cua-text-v1",
            "window": target_json(&t),
            "index": index,
            "source": source,
            "chars": text.chars().count(),
            "truncated": truncated,
            "text": text,
        }));
    } else {
        let (text, source, node_count, truncated, tree_truncated) =
            uia::window_text(t.hwnd, max_chars, depth)?;
        util::print_json(&json!({
            "schema": "cua-text-v1",
            "window": target_json(&t),
            "index": Value::Null,
            "source": source,
            "node_count": node_count,
            "chars": text.chars().count(),
            "truncated": truncated,
            "tree_truncated": tree_truncated,
            "text": text,
        }));
    }
    Ok(0)
}

fn cmd_scroll_item(
    sel: &str,
    index: usize,
    align_top: bool,
    record: Option<String>,
    sandbox: bool,
) -> Result<i32> {
    if sandbox {
        let code = sandbox::cmd_scroll_item(sel, index, align_top)?;
        return sandbox_recorded(code, "scroll-item", &record);
    }
    let argv = record_argv(&record);
    guarded_action(
        "scroll-item",
        argv,
        &record,
        || resolve_target(sel),
        |cfg, t| safety_gate(cfg, t),
        |t| {
            let rid = rid_for_index(t.info.hwnd, index)?;
            let d = uia::scroll_item_element(t.hwnd, &rid, align_top)?;
            Ok((d, None))
        },
    )
}

fn cmd_get_range(sel: &str, index: usize, sandbox: bool) -> Result<i32> {
    if sandbox {
        return sandbox::cmd_get_range(sel, index);
    }
    let t = resolve_target(sel)?;
    let rid = rid_for_index(t.info.hwnd, index)?;
    let v = uia::get_range_element(t.hwnd, &rid)?;
    util::print_json(&json!({
        "schema": "cua-range-v1",
        "window": target_json(&t),
        "index": index,
        "range": v,
    }));
    Ok(0)
}

fn cmd_clipboard(op: ClipOp) -> Result<i32> {
    match op {
        ClipOp::Get { child } => {
            if child {
                let text = crate::session::child_clipboard_get()?;
                util::print_json(&json!({
                    "schema": "cua-clipboard-v1",
                    "text": text,
                    "source": "child",
                }));
                return Ok(0);
            }
            let text = clipboard_get()?;
            util::print_json(&json!({"schema": "cua-clipboard-v1", "text": text}));
            Ok(0)
        }
        ClipOp::Set { text, record } => {
            let argv = record_argv(&record);
            let len = text.chars().count();
            guarded_action(
                "clipboard",
                argv,
                &record,
                || {
                    let h = win::foreground_hwnd();
                    let info = win::snapshot_window(h).unwrap_or(WinInfo {
                        hwnd: 0,
                        title: "(no window)".into(),
                        class: String::new(),
                        pid: 0,
                        process: String::new(),
                        exe_path: String::new(),
                        visible: false,
                        minimized: false,
                        maximized: false,
                        foreground: false,
                        rect: [0, 0, 0, 0],
                        desktop_area: false,
                        cloaked: false,
                        hung: false,
                        z_order: 0,
                    });
                    Ok(Target { info, hwnd: h })
                },
                |_, _| Ok(()),
                |_t| {
                    clipboard_set(&text)?;
                    // restore the documented shared-clipboard semantics: a set in
                    // this session reaches the child too. Best-effort — the mirror
                    // result is reported, never fatal.
                    let mirrored = if std::env::var("CUA_CHILD_SESSION").as_deref() == Ok("1") {
                        "skipped_in_child"
                    } else {
                        match crate::session::child_clipboard_set(&text) {
                            Ok(true) => "true",
                            Ok(false) => "no_session",
                            Err(e) => {
                                eprintln!("warning: child clipboard mirror failed: {e}");
                                "failed"
                            }
                        }
                    };
                    Ok((
                        format!("clipboard set ({len} chars); mirrored_to_child={mirrored}"),
                        None,
                    ))
                },
            )
        }
    }
}

pub fn clipboard_get() -> Result<String> {
    use windows::Win32::System::DataExchange::{GetClipboardData, OpenClipboard, CloseClipboard};
    use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
    use windows::Win32::System::Ole::CF_UNICODETEXT;
    unsafe {
        OpenClipboard(None).map_err(|e| anyhow!("OpenClipboard: {e}"))?;
        let result = (|| -> Result<String> {
            let h = GetClipboardData(CF_UNICODETEXT.0 as u32).map_err(|e| anyhow!("GetClipboardData: {e}"))?;
            let hg = windows::Win32::Foundation::HGLOBAL(h.0);
            // Bound the UTF-16 scan by the real allocation size before touching
            // the pointer: the byte count is authoritative, not a 1 MiB guess.
            let bytes = GlobalSize(hg) as usize;
            if bytes < 2 {
                bail!("clipboard object too small ({bytes} bytes)");
            }
            let ptr = GlobalLock(hg) as *const u16;
            if ptr.is_null() {
                bail!("GlobalLock failed");
            }
            let max_units = bytes / 2;
            let mut len = 0usize;
            while len < max_units && *ptr.add(len) != 0 {
                len += 1;
            }
            let s = String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len));
            let _ = GlobalUnlock(hg);
            Ok(s)
        })();
        let _ = CloseClipboard();
        result
    }
}

pub fn clipboard_set(text: &str) -> Result<()> {
    use windows::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
    };
    use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
    use windows::Win32::System::Ole::CF_UNICODETEXT;
    use windows::Win32::Foundation::HANDLE;
    unsafe {
        OpenClipboard(None).map_err(|e| anyhow!("OpenClipboard: {e}"))?;
        let result = (|| -> Result<()> {
            EmptyClipboard().map_err(|e| anyhow!("EmptyClipboard: {e}"))?;
            let mut wide: Vec<u16> = text.encode_utf16().collect();
            wide.push(0);
            let bytes = wide.len() * 2;
            let h = GlobalAlloc(GMEM_MOVEABLE, bytes).map_err(|e| anyhow!("GlobalAlloc: {e}"))?;
            let ptr = GlobalLock(h) as *mut u16;
            if ptr.is_null() {
                // ownership never left us: free instead of leaking
                let _ = windows::Win32::Foundation::GlobalFree(h);
                bail!("GlobalLock failed");
            }
            std::ptr::copy_nonoverlapping(wide.as_ptr(), ptr, wide.len());
            let _ = GlobalUnlock(h);
            SetClipboardData(CF_UNICODETEXT.0 as u32, HANDLE(h.0))
                .map_err(|e| {
                    // SetClipboardData failed: the system did not take ownership,
                    // so the allocation must be returned or it leaks
                    let _ = windows::Win32::Foundation::GlobalFree(h);
                    anyhow!("SetClipboardData: {e}")
                })?;
            Ok(())
        })();
        let _ = CloseClipboard();
        result
    }
}

fn cmd_launch_aumid(
    query: &str,
    args: Option<String>,
    background: bool,
    ack_existing: bool,
    record: Option<String>,
    sandbox: bool,
) -> Result<i32> {
    if sandbox {
        bail!("--aumid launches through the shell in the interactive session; it is not available in the sandbox");
    }
    let resolved = aliases::resolve(query)?;
    let query = resolved
        .as_ref()
        .map(|r| r.target.strip_prefix("shell:AppsFolder\\").unwrap_or(&r.target).to_string())
        .unwrap_or_else(|| query.to_string());
    let query = query.as_str();
    let resolved = startapps::resolve(query)?;
    let app = &resolved["match"];
    if app.is_null() {
        let candidates = resolved["candidates"].clone();
        let empty = candidates.as_array().map(|a| a.is_empty()).unwrap_or(true);
        let mut r = Receipt::new("launch").refused(
            json!({"aumid": query}),
            if empty {
                "no Start-menu app matches that name or AUMID"
            } else {
                "more than one Start-menu app matches; refusing to guess"
            },
        );
        r.code = Some(if empty { "app_not_found" } else { "ambiguous_aumid" }.into());
        r.suggestion = Some(if empty {
            "run `cua apps --launchable` and pass --aumid with the exact AppID".into()
        } else {
            "run `cua apps --launchable`, then pass --aumid with one exact AppID from the candidates".into()
        });
        r.extra.insert("candidates".into(), candidates);
        r.print();
        return Ok(r.exit_code());
    }
    let aumid = app["aumid"].as_str().unwrap_or("").to_string();
    let name = app["name"].as_str().unwrap_or("").to_string();
    if !ack_existing {
        if let Some(risk) = apprisk::check_label(&name) {
            let mut r = Receipt::new("launch").refused(
                json!({"aumid": aumid, "name": name}),
                &format!(
                    "{} is already running (pid {}, hwnd {}, \"{}\"); a second launch usually raises the existing window. Reuse the current window or pass --ack-existing.",
                    risk.app, risk.pid, risk.hwnd, risk.title
                ),
            );
            r.code = Some("APP_SINGLETON_RISK".into());
            r.suggestion = Some(format!(
                "run `cua state --window {}` to use the existing window, or add --ack-existing",
                risk.hwnd
            ));
            r.extra.insert("risk".into(), serde_json::to_value(&risk)?);
            r.print();
            return Ok(r.exit_code());
        }
    }
    if !aumid.contains('!') {
        let mut r = Receipt::new("launch").refused(
            json!({"aumid": aumid, "name": name}),
            "this Start-menu entry is a desktop app, not a packaged AUMID",
        );
        r.code = Some("not_packaged".into());
        r.suggestion = Some(format!(
            "launch it as an executable instead: cua launch --exe \"{}\"",
            aumid
        ));
        r.print();
        return Ok(r.exit_code());
    }
    let argv = record_argv(&record);
    let aumid2 = aumid.clone();
    let name2 = name.clone();
    guarded_action(
        "launch",
        argv,
        &record,
        || {
            Ok(Target {
                info: WinInfo {
                    hwnd: 0,
                    title: name2.clone(),
                    class: String::new(),
                    pid: 0,
                    process: aumid2.clone(),
                    exe_path: String::new(),
                    visible: false,
                    minimized: false,
                    maximized: false,
                    foreground: false,
                    rect: [0, 0, 0, 0],
                    desktop_area: false,
                    cloaked: false,
                    hung: false,
                    z_order: 0,
                },
                hwnd: windows::Win32::Foundation::HWND::default(),
            })
        },
        |cfg, t| {
            // An AUMID is not an executable path, so also test the display name
            // and a substring pass: packaged terminals and shells must not slip
            // past a deny token just because their AppID is opaque.
            let probes = [t.info.process.as_str(), t.info.title.as_str()];
            for probe in probes {
                if let Some(d) = util::denied_token(cfg, probe) {
                    return Err(format!(
                        "refused by safety policy: launching '{}' matches the deny token '{d}'",
                        t.info.title
                    ));
                }
            }
            if !cfg.full_mode {
                let hay = format!("{} {}", t.info.process, t.info.title).to_ascii_lowercase();
                if let Some(d) = cfg
                    .deny_processes
                    .iter()
                    .find(|d| hay.contains(&d.to_ascii_lowercase()))
                {
                    return Err(format!(
                        "refused by safety policy: launching '{}' matches the deny token '{d}'",
                        t.info.title
                    ));
                }
            }
            if let Some(reason) = crate::edge::child_launch_guard(&t.info.process) {
                return Err(reason);
            }
            Ok(())
        },
        |_t| {
            let pid = startapps::activate(&aumid, args.as_deref())?;
            let mut detail = format!("launched '{name}' via AUMID {aumid} (pid {pid})");
            if background {
                detail.push_str("; packaged-app activation brings its window up — background was not honoured");
            }
            Ok((detail, None))
        },
    )
}

fn cmd_launch(
    exe: &str,
    args: Option<String>,
    cwd: Option<String>,
    clean_env: bool,
    background: bool,
    minimized: bool,
    ack_existing: bool,
    record: Option<String>,
    sandbox: bool,
) -> Result<i32> {
    if sandbox {
        if let Some(reason) = crate::edge::child_launch_guard(exe) {
            let r = Receipt::new("launch").refused(json!({ "exe": exe }), &reason);
            r.print();
            return Ok(r.exit_code());
        }
        let code = sandbox::cmd_launch(exe, args)?;
        return sandbox_recorded(code, "launch", &record);
    }
    let argv = record_argv(&record);
    let exe = exe.to_string();
    let args = args.clone();
    let cwd2 = cwd.clone();
    guarded_action_req(
        ActionRequest::new("launch", argv, &record, InputMode::Auto),
        || Ok(Target {
            info: WinInfo {
                hwnd: 0, title: exe.clone(), class: String::new(), pid: 0,
                process: exe.clone(), exe_path: exe.clone(), visible: false, minimized: false, maximized: false,
                foreground: false, rect: [0, 0, 0, 0], desktop_area: false, cloaked: false, hung: false, z_order: 0,
            },
            hwnd: windows::Win32::Foundation::HWND::default(),
        }),
        |cfg, t| {
            // safety: launching a denied binary/URI (cmd.exe, ms-settings:...) is refused
            if let Some(d) = util::denied_token(cfg, &t.info.process) {
                return Err(format!(
                    "refused by safety policy: launching '{}' is on the no-negotiable deny list (matched '{d}')",
                    t.info.process
                ));
            }
            if let Some(reason) = crate::edge::child_launch_guard(&t.info.process) {
                return Err(reason);
            }
            if !ack_existing {
                if let Some(risk) = crate::apprisk::check(&t.info.process) {
                    return Err(format!(
                        "APP_SINGLETON_RISK: {} is already running (pid {}, hwnd {}); \
                         use the existing window or pass --ack-existing to launch anyway",
                        risk.app, risk.pid, risk.hwnd
                    ));
                }
            }
            Ok(())
        },
        |_t| {
            let stripped = if clean_env { util::stripped_env_keys() } else { Vec::new() };
            let prev = crate::win::foreground_hwnd();
            let before = crate::win::top_level_hwnds();
            let pid = spawn_process_opts(&exe, args.as_deref(), None, cwd2.as_deref(), clean_env, background, minimized)?;
            let mut detail = format!("launched pid {pid}");
            if let Some(c) = &cwd {
                detail.push_str(&format!(" (cwd {c})"));
            }
            if !stripped.is_empty() {
                detail.push_str(&format!("; env sanitized, stripped {}", stripped.join(",")));
            }
            if minimized {
                detail.push_str("; started minimized");
            }
            if background {
                detail.push_str(&background_outcome(pid, prev, &before));
            }
            // Structured launch metadata: the first new top-level window (or an
            // existing window for a single-instance app), plus focus evidence.
            let started = std::time::Instant::now();
            let mut found: Option<WinInfo> = None;
            while started.elapsed() < std::time::Duration::from_millis(1200) {
                let mut fallback: Option<WinInfo> = None;
                for h in crate::win::top_level_hwnds() {
                    let Some(info) = crate::win::snapshot_window(windows::Win32::Foundation::HWND(h as *mut _)) else {
                        continue;
                    };
                    if !info.visible || info.desktop_area {
                        continue;
                    }
                    if info.pid == pid {
                        found = Some(info);
                        break;
                    }
                    if !before.contains(&h) && fallback.is_none() {
                        fallback = Some(info);
                    }
                }
                if found.is_none() {
                    found = fallback;
                }
                if found.is_some() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            let after = crate::win::foreground_hwnd();
            let focus_unchanged = !background || after == prev;
            let window_id = found.as_ref().map(|w| w.hwnd);
            let report = ActionReport::new(detail, None).with_extra(
                "launch",
                json!({
                    "pid": pid,
                    "window_id": window_id,
                    "window": found.as_ref().map(|w| serde_json::to_value(w).unwrap_or(Value::Null)),
                    "waited_ms": started.elapsed().as_millis() as u64,
                    "focus_guard": {
                        "requested": if background { "background" } else { "foreground" },
                        "foreground_before": prev.0 as isize,
                        "foreground_after": after.0 as isize,
                        "focus_unchanged": focus_unchanged,
                        "focus_stolen": background && !focus_unchanged,
                    }
                }),
            );
            Ok(report)
        },
    )
}

pub fn spawn_process(exe: &str, args: Option<&str>, desktop: Option<&str>) -> Result<u32> {
    spawn_process_opts(exe, args, desktop, None, true, false, false)
}

/// Launch a process. `clean_env` strips automation-shell variables that break other
/// apps' startup (see util::sanitized_env_block); `cwd` sets their working directory.
pub fn spawn_process_opts(
    exe: &str,
    args: Option<&str>,
    desktop: Option<&str>,
    cwd: Option<&str>,
    clean_env: bool,
    background: bool,
    minimized: bool,
) -> Result<u32> {
    use windows::core::PCWSTR;
    use windows::Win32::System::Threading::{
        CreateProcessW, CREATE_NEW_CONSOLE, CREATE_UNICODE_ENVIRONMENT, PROCESS_INFORMATION,
        STARTUPINFOW,
    };
    let mut cmd: Vec<u16> = if exe.contains('\\') || exe.contains('/') {
        format!("\"{exe}\" {}", args.unwrap_or("")).trim_end().encode_utf16().collect()
    } else {
        format!("{exe} {}", args.unwrap_or("")).trim_end().encode_utf16().collect()
    };
    cmd.push(0);
    let mut si = STARTUPINFOW {
        cb: std::mem::size_of::<STARTUPINFOW>() as u32,
        ..Default::default()
    };
    if background || minimized {
        // SW_SHOWNOACTIVATE / SW_SHOWMINNOACTIVE: honoured by classic apps;
        // WinUI/Electron ignore them and are handled by the watcher afterwards.
        use windows::Win32::System::Threading::STARTF_USESHOWWINDOW;
        use windows::Win32::UI::WindowsAndMessaging::{SW_SHOWMINNOACTIVE, SW_SHOWNOACTIVATE};
        si.dwFlags = STARTF_USESHOWWINDOW;
        si.wShowWindow = if minimized {
            SW_SHOWMINNOACTIVE.0 as u16
        } else {
            SW_SHOWNOACTIVATE.0 as u16
        };
    }
    let mut desktop_w: Option<Vec<u16>> = None;
    if let Some(d) = desktop {
        let mut w: Vec<u16> = d.encode_utf16().collect();
        w.push(0);
        si.lpDesktop = windows::core::PWSTR(w.as_mut_ptr());
        desktop_w = Some(w);
    }
    let env_block = if clean_env { Some(util::sanitized_env_block()) } else { None };
    let cwd_w: Option<Vec<u16>> = cwd.map(|c| c.encode_utf16().chain(std::iter::once(0)).collect());
    let cwd_arg = match &cwd_w {
        Some(v) => PCWSTR(v.as_ptr()),
        None => PCWSTR::null(),
    };
    let mut pi = PROCESS_INFORMATION::default();
    unsafe {
        CreateProcessW(
            PCWSTR::null(),
            windows::core::PWSTR(cmd.as_mut_ptr()),
            None,
            None,
            false,
            CREATE_NEW_CONSOLE | CREATE_UNICODE_ENVIRONMENT,
            env_block.as_ref().map(|b| b.as_ptr() as *const _),
            cwd_arg,
            &si,
            &mut pi,
        )
        .map_err(|e| anyhow!("CreateProcessW('{exe}'): {e}"))?;
    }
    let _ = (desktop_w, cwd_w, env_block);
    unsafe {
        let _ = windows::Win32::Foundation::CloseHandle(pi.hThread);
        let _ = windows::Win32::Foundation::CloseHandle(pi.hProcess);
    }
    Ok(pi.dwProcessId)
}

/// Wait out the launch and report whether the user's focus survived it.
fn background_outcome(
    pid: u32,
    prev: windows::Win32::Foundation::HWND,
    before: &std::collections::HashSet<isize>,
) -> String {
    let (restored, win) = crate::win::keep_launched_background(
        pid,
        prev,
        before,
        std::time::Duration::from_millis(3000),
    );
    let fg_now = crate::win::foreground_hwnd();
    match (win, restored, fg_now == prev) {
        (Some(_), true, _) => "; opened in the background (app raised itself briefly, focus restored)".to_string(),
        (Some(_), false, true) => "; opened in the background (focus unchanged)".to_string(),
        (Some(_), false, false) => "; window opened but the app kept the focus".to_string(),
        (None, _, _) => "; no top-level window appeared within 3s (focus unchanged)".to_string(),
    }
}

fn cmd_open(name: &str, background: bool, ack_existing: bool, record: Option<String>) -> Result<i32> {
    if !ack_existing {
        if let Some(risk) = apprisk::check_label(name) {
            let mut r = Receipt::new("open").refused(
                json!({"name": name}),
                &format!(
                    "{} is already running (pid {}, hwnd {}, \"{}\"); a second open usually raises the existing window. Reuse the current window or pass --ack-existing.",
                    risk.app, risk.pid, risk.hwnd, risk.title
                ),
            );
            r.code = Some("APP_SINGLETON_RISK".into());
            r.suggestion = Some(format!(
                "run `cua state --window {}` to use the existing window, or add --ack-existing",
                risk.hwnd
            ));
            r.extra.insert("risk".into(), serde_json::to_value(&risk)?);
            r.print();
            return Ok(r.exit_code());
        }
    }
    let argv = record_argv(&record);
    let resolved = aliases::resolve(name)?;
    let resolved_by = resolved
        .as_ref()
        .map(|r| r.resolved_by)
        .unwrap_or("raw");
    let name = resolved.as_ref().map(|r| r.target.clone()).unwrap_or_else(|| name.to_string());
    guarded_action_req(
        ActionRequest::new("open", argv, &record, InputMode::from_background(background)),
        || Ok(Target {
            info: WinInfo {
                hwnd: 0, title: name.clone(), class: String::new(), pid: 0,
                process: String::new(), exe_path: String::new(), visible: false, minimized: false, maximized: false,
                foreground: false, rect: [0, 0, 0, 0], desktop_area: false, cloaked: false, hung: false, z_order: 0,
            },
            hwnd: windows::Win32::Foundation::HWND::default(),
        }),
        |cfg, t| {
            // safety: ShellExecute of a denied binary/alias/scheme is refused.
            // http/https are not deny-listed, so ordinary URLs still open.
            if let Some(d) = util::denied_token(cfg, &t.info.title) {
                return Err(format!(
                    "refused by safety policy: opening '{}' is on the no-negotiable deny list (matched '{d}')",
                    t.info.title
                ));
            }
            Ok(())
        },
        |t| {
            // An .exe target goes through CreateProcess so we can hand it a clean
            // environment and its own directory as cwd, like a shell launch does.
            if name.to_ascii_lowercase().ends_with(".exe") && std::path::Path::new(&name).exists() {
                let stripped = util::stripped_env_keys();
                let cwd = std::path::Path::new(&name)
                    .parent()
                    .map(|p| p.to_string_lossy().to_string());
                let prev = crate::win::foreground_hwnd();
                let before = if background { crate::win::top_level_hwnds() } else { std::collections::HashSet::new() };
                let pid = spawn_process_opts(&name, None, None, cwd.as_deref(), true, background, false)?;
                let mut detail = format!("opened '{name}' (pid {pid}) with a sanitized environment");
                if !stripped.is_empty() {
                    detail.push_str(&format!("; stripped {}", stripped.join(",")));
                }
                if let Some(c) = &cwd {
                    detail.push_str(&format!("; cwd {c}"));
                }
                if background {
                    detail.push_str(&background_outcome(pid, prev, &before));
                }
                return Ok(ActionReport::new(detail, None)
                    .with_extra("resolved_by", json!(resolved_by)));
            }
            let _ = t;
            use windows::core::PCWSTR;
            use windows::Win32::System::Threading::GetProcessId;
            use windows::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW};
            use windows::Win32::UI::WindowsAndMessaging::{SW_SHOWNORMAL, SW_SHOWNOACTIVATE};
            let prev = crate::win::foreground_hwnd();
            let before = if background { crate::win::top_level_hwnds() } else { std::collections::HashSet::new() };
            let mut verb_w: Vec<u16> = "open\0".encode_utf16().collect();
            let mut file_w: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
            let mut sei = SHELLEXECUTEINFOW {
                cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
                fMask: if background { SEE_MASK_NOCLOSEPROCESS } else { Default::default() },
                lpVerb: PCWSTR(verb_w.as_mut_ptr()),
                lpFile: PCWSTR(file_w.as_mut_ptr()),
                nShow: if background { SW_SHOWNOACTIVATE.0 } else { SW_SHOWNORMAL.0 },
                ..Default::default()
            };
            unsafe { ShellExecuteExW(&mut sei) }
                .map_err(|e| anyhow!("ShellExecuteExW failed for '{name}': {e}"))?;
            let pid = unsafe { GetProcessId(sei.hProcess) };
            let _ = unsafe { windows::Win32::Foundation::CloseHandle(sei.hProcess) };
            if background {
                return Ok(ActionReport::new(
                    format!("opened '{name}' via ShellExecute{}", background_outcome(pid, prev, &before)),
                    None,
                )
                .with_extra("resolved_by", json!(resolved_by)));
            }
            Ok(ActionReport::new(format!("opened '{name}' via ShellExecute"), None)
                .with_extra("resolved_by", json!(resolved_by)))
        },
    )
}

fn cmd_window_op(sel: &str, op: &str, record: Option<String>, confirm: bool) -> Result<i32> {
    let argv = record_argv(&record);
    let op = op.to_string();
    let confirm_flag = confirm;
    guarded_action(
        &op,
        argv,
        &record,
        || resolve_target(sel),
        |cfg, t| {
            safety_gate(cfg, t)?;
            if op == "close" && !confirm_flag {
                return Err("refused: 'close' is Always-Confirm level — pass --confirm".into());
            }
            Ok(())
        },
        |t| {
            use windows::Win32::UI::WindowsAndMessaging::{
                PostMessageW, ShowWindow, SW_MAXIMIZE, SW_MINIMIZE, SW_RESTORE, WM_CLOSE,
            };
            unsafe {
                match op.as_str() {
                    "activate" => {
                        let ok = win::activate_window(t.hwnd)?;
                        if !ok {
                            bail!("SetForegroundWindow was blocked (focus-steal protection); retry once");
                        }
                        Ok(("window activated".into(), None))
                    }
                    "minimize" => {
                        let _ = ShowWindow(t.hwnd, SW_MINIMIZE);
                        Ok(("window minimized".into(), None))
                    }
                    "maximize" => {
                        let _ = ShowWindow(t.hwnd, SW_MAXIMIZE);
                        Ok(("window maximized".into(), None))
                    }
                    "restore" => {
                        let _ = ShowWindow(t.hwnd, SW_RESTORE);
                        Ok(("window restored".into(), None))
                    }
                    "close" => {
                        let _ = PostMessageW(t.hwnd, WM_CLOSE, WPARAM(0), LPARAM(0));
                        // wait for the window to die (graceful), force-kill as fallback
                        for _ in 0..30 {
                            if !win::is_window_alive(t.hwnd) {
                                return Ok(("window closed gracefully".into(), None));
                            }
                            std::thread::sleep(std::time::Duration::from_millis(100));
                        }
                        let mut pid = 0u32;
                        windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId(
                            t.hwnd,
                            Some(&mut pid),
                        );
                        // Only a window that still belongs to the process that was
                        // asked may be force-closed: the handle value can pass to a
                        // new window the moment the old one is destroyed.
                        if pid == 0 || pid != t.info.pid {
                            return Ok(("window closed gracefully".into(), None));
                        }
                        let killed = win::kill_process_tree(pid);
                        Ok((format!("window did not close in 3s; force-terminated {killed} process(es)"), None))
                    }
                    _ => bail!("unknown op"),
                }
            }
        },
    )
}

fn cmd_resize(
    sel: &str,
    width: Option<i32>,
    height: Option<i32>,
    x: Option<i32>,
    y: Option<i32>,
    record: Option<String>,
) -> Result<i32> {
    let argv = record_argv(&record);
    guarded_action(
        "resize",
        argv,
        &record,
        || resolve_target(sel),
        |cfg, t| safety_gate(cfg, t),
        |t| {
            use windows::Win32::UI::WindowsAndMessaging::{SetWindowPos, SWP_NOACTIVATE, SWP_NOZORDER};
            let cur = t.info.rect;
            let nx = x.unwrap_or(cur[0]);
            let ny = y.unwrap_or(cur[1]);
            let nw = width.unwrap_or(cur[2]);
            let nh = height.unwrap_or(cur[3]);
            if nw < 50 || nh < 50 {
                bail!("refusing resize below 50x50 (got {nw}x{nh})");
            }
            unsafe {
                SetWindowPos(t.hwnd, None, nx, ny, nw, nh, SWP_NOZORDER | SWP_NOACTIVATE)
                    .map_err(|e| anyhow!("SetWindowPos: {e}"))?;
            }
            Ok((
                format!(
                    "window resized from {}x{} at ({},{}) to {nw}x{nh} at ({nx},{ny})",
                    cur[2], cur[3], cur[0], cur[1]
                ),
                None,
            ))
        },
    )
}

struct WaitElement {
    index: usize,
    value: Option<String>,
    toggle: Option<String>,
    selected: Option<bool>,
    expanded: Option<String>,
    enabled: bool,
}

#[allow(clippy::too_many_arguments)]
fn wait_report(
    sel: &str,
    gone: bool,
    foreground: bool,
    element: &Option<WaitElement>,
    satisfied: bool,
    elapsed: u128,
    last: Value,
    error: Option<String>,
) -> Result<i32> {
    let found = if element.is_none() { last.clone() } else { Value::Null };
    util::print_json(&json!({
        "schema": "cua-wait-v1",
        "window": sel,
        "gone": gone,
        "foreground": foreground,
        "element": element.as_ref().map(|e| json!({"index": e.index})),
        "satisfied": satisfied,
        "elapsed_ms": elapsed,
        "found": found,
        "last": last,
        "error": error,
    }));
    Ok(if satisfied { 0 } else { 1 })
}

fn cmd_wait(
    sel: &str,
    gone: bool,
    foreground: bool,
    element: Option<WaitElement>,
    timeout_ms: u64,
    interval_ms: u64,
) -> Result<i32> {
    let started = std::time::Instant::now();
    let interval = std::time::Duration::from_millis(interval_ms.max(20));
    let timeout = std::time::Duration::from_millis(timeout_ms.max(50));
    let in_child = std::env::var("CUA_CHILD_SESSION")
        .map(|v| v == "1")
        .unwrap_or(false);

    if let Some(el) = &element {
        if gone || foreground {
            bail!("--index cannot be combined with --gone/--foreground");
        }
        let has_cond = el.value.is_some()
            || el.toggle.is_some()
            || el.selected.is_some()
            || el.expanded.is_some()
            || el.enabled;
        if !has_cond {
            bail!("--index requires at least one of --value/--toggle/--selected/--expanded/--enabled");
        }
        if let Some(t) = &el.toggle {
            let t = t.to_ascii_lowercase();
            if !["on", "off", "indeterminate"].contains(&t.as_str()) {
                bail!("--toggle expects on|off|indeterminate");
            }
        }
        if let Some(x) = &el.expanded {
            let x = x.to_ascii_lowercase();
            if !["expanded", "collapsed"].contains(&x.as_str()) {
                bail!("--expanded expects expanded|collapsed");
            }
        }
    }

    // Resolve the element once: the cache is an observation snapshot, so polling
    // a missing index would never start working on its own.
    let mut target: Option<(isize, Vec<i32>)> = None;
    if let Some(el) = &element {
        let t = resolve_target(sel)?;
        match target_for_index(t.info.hwnd, el.index)? {
            ElementTarget::Rid(rid) => target = Some((t.info.hwnd, rid)),
            ElementTarget::Rect { .. } => {
                let elapsed = started.elapsed().as_millis();
                return wait_report(
                    sel,
                    gone,
                    foreground,
                    &element,
                    false,
                    elapsed,
                    Value::Null,
                    Some(format!(
                        "element {} has no runtime id; wait needs a stable a11y element — re-observe or use a window condition",
                        el.index
                    )),
                );
            }
        }
    }

    let mut last;
    loop {
        let satisfied;
        if let Some(el) = &element {
            let (hwnd_i, rid) = target.as_ref().unwrap();
            let hwnd = windows::Win32::Foundation::HWND(*hwnd_i as *mut _);
            let mut ok = true;
            let mut readings = serde_json::Map::new();
            let read_err = |e: anyhow::Error| format!("{e:#}");

            if let Some(want) = &el.value {
                match uia::value_any_element(hwnd, rid) {
                    Ok(cur) => {
                        readings.insert("value".into(), json!(cur));
                        if &cur != want {
                            ok = false;
                        }
                    }
                    Err(e) => {
                        readings.insert("value_error".into(), json!(read_err(e)));
                        ok = false;
                    }
                }
            }
            if let Some(want) = &el.toggle {
                match uia::toggle_of_element(hwnd, rid) {
                    Ok(cur) => {
                        readings.insert("toggle".into(), json!(cur));
                        if !cur.eq_ignore_ascii_case(want) {
                            ok = false;
                        }
                    }
                    Err(e) => {
                        readings.insert("toggle_error".into(), json!(read_err(e)));
                        ok = false;
                    }
                }
            }
            if let Some(want) = el.selected {
                match uia::selected_of_element(hwnd, rid) {
                    Ok(cur) => {
                        readings.insert("selected".into(), json!(cur));
                        if cur != want {
                            ok = false;
                        }
                    }
                    Err(e) => {
                        readings.insert("selected_error".into(), json!(read_err(e)));
                        ok = false;
                    }
                }
            }
            if let Some(want) = &el.expanded {
                match uia::expanded_of_element(hwnd, rid) {
                    Ok(cur) => {
                        readings.insert("expanded".into(), json!(cur));
                        if !cur.eq_ignore_ascii_case(want) {
                            ok = false;
                        }
                    }
                    Err(e) => {
                        readings.insert("expanded_error".into(), json!(read_err(e)));
                        ok = false;
                    }
                }
            }
            if el.enabled {
                match uia::enabled_of_element(hwnd, rid) {
                    Ok(cur) => {
                        readings.insert("enabled".into(), json!(cur));
                        if !cur {
                            ok = false;
                        }
                    }
                    Err(e) => {
                        readings.insert("enabled_error".into(), json!(read_err(e)));
                        ok = false;
                    }
                }
            }
            satisfied = ok;
            last = Value::Object(readings);
        } else {
            let found = win::resolve_window(sel).ok().and_then(win::snapshot_window);
            satisfied = if gone {
                found.is_none()
            } else {
                match &found {
                    Some(w) => !foreground || w.foreground,
                    None => false,
                }
            };
            last = found
                .map(|w| serde_json::to_value(w).unwrap_or(Value::Null))
                .unwrap_or(Value::Null);
        }

        if satisfied {
            let elapsed = started.elapsed().as_millis();
            return wait_report(sel, gone, foreground, &element, true, elapsed, last, None);
        }
        if started.elapsed() >= timeout {
            let elapsed = started.elapsed().as_millis();
            return wait_report(sel, gone, foreground, &element, false, elapsed, last, None);
        }
        // A wait can be the longest single command in a control sequence.
        // A generic click pauses it; the pill's "continue" clears the marker,
        // and this loop keeps waiting. The pill's stop button is a hard stop.
        if !in_child && control::interrupted() {
            if control::stopped() || !control::flags().center_tip {
                bail!("用户点击打断了控制");
            }
            eprintln!("控制已暂停：点击顶部胶囊的「继续代理」继续，或等待 30 秒自动停止");
            let pause_deadline = std::time::Instant::now()
                + std::time::Duration::from_secs(30);
            while control::interrupted() && std::time::Instant::now() < pause_deadline {
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            if control::interrupted() || control::interrupt_marker_present() {
                bail!("用户点击打断了控制");
            }
        }
        std::thread::sleep(interval);
    }
}

use windows::Win32::Foundation::{LPARAM, WPARAM};

struct BatchStep {
    argv: Vec<String>,
    capture: Option<String>,
}

fn valid_var_name(s: &str) -> bool {
    let mut it = s.chars();
    match it.next() {
        Some(c) if c.is_ascii_alphabetic() || c == '_' => {}
        _ => return false,
    }
    s.len() <= 64 && it.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn parse_steps(v: &Value) -> Result<Vec<BatchStep>> {
    let arr = v
        .as_array()
        .or_else(|| v["steps"].as_array())
        .ok_or_else(|| anyhow!("batch file must be a JSON array of argv arrays or {{\"steps\": [...]}}"))?;
    arr.iter()
        .map(|item| {
            if let Some(a) = item.as_array() {
                let argv = a
                    .iter()
                    .map(|x| x.as_str().map(|s| s.to_string()).ok_or_else(|| anyhow!("argv entries must be strings")))
                    .collect::<Result<Vec<_>>>()?;
                return Ok(BatchStep { argv, capture: None });
            }
            if let Some(o) = item.as_object() {
                let a = o
                    .get("argv")
                    .or_else(|| o.get("args"))
                    .and_then(|x| x.as_array())
                    .ok_or_else(|| anyhow!("step object needs an argv array"))?;
                let argv = a
                    .iter()
                    .map(|x| x.as_str().map(|s| s.to_string()).ok_or_else(|| anyhow!("argv entries must be strings")))
                    .collect::<Result<Vec<_>>>()?;
                let capture = o
                    .get("as")
                    .or_else(|| o.get("capture"))
                    .and_then(|x| x.as_str())
                    .map(|s| s.to_string());
                if let Some(name) = &capture {
                    if !valid_var_name(name) {
                        bail!("batch variable name '{name}' must match [A-Za-z_][A-Za-z0-9_]{{0,63}}");
                    }
                }
                return Ok(BatchStep { argv, capture });
            }
            bail!("step must be an argv array or {{\"argv\": [...], \"as\": \"name\"}}");
        })
        .collect()
}

fn batch_var<'a>(vars: &'a std::collections::HashMap<String, Value>, expr: &str) -> Result<&'a Value> {
    let (name, path) = match expr.split_once('.') {
        Some((n, p)) => (n, p),
        None => (expr, ""),
    };
    let mut cur = vars
        .get(name)
        .ok_or_else(|| anyhow!("batch variable '{name}' is not bound yet"))?;
    if path.is_empty() {
        return Ok(cur);
    }
    for seg in path.split('.') {
        if seg.is_empty() {
            bail!("bad batch path '{expr}'");
        }
        let (field, index) = if let Some(open) = seg.find('[') {
            if !seg.ends_with(']') {
                bail!("bad array index in batch path '{expr}'");
            }
            let idx: usize = seg[open + 1..seg.len() - 1]
                .parse()
                .map_err(|_| anyhow!("bad array index in batch path '{expr}'"))?;
            (&seg[..open], Some(idx))
        } else {
            (seg, None)
        };
        if !field.is_empty() {
            cur = cur
                .get(field)
                .ok_or_else(|| anyhow!("batch path '{expr}' has no field '{field}'"))?;
        }
        if let Some(i) = index {
            cur = cur
                .get(i)
                .ok_or_else(|| anyhow!("batch path '{expr}' index {i} is out of range"))?;
        }
    }
    Ok(cur)
}

fn scalar_text(v: &Value, expr: &str) -> Result<String> {
    match v {
        Value::String(s) => Ok(s.clone()),
        Value::Number(n) => Ok(n.to_string()),
        Value::Bool(b) => Ok(b.to_string()),
        Value::Null => bail!("batch path '{expr}' is null"),
        _ => bail!("batch path '{expr}' is not a scalar"),
    }
}

/// Expand `${var}` / `${var.path[0].field}` from captured step results. No
/// evaluation, loops, or shell: only field/array lookup and scalar stringification.
fn expand_arg(s: &str, vars: &std::collections::HashMap<String, Value>) -> Result<String> {
    let mut out = String::new();
    let mut rest = s;
    while let Some(start) = rest.find("${") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let end = after
            .find('}')
            .ok_or_else(|| anyhow!("unterminated ${{...}} in '{s}'"))?;
        let expr = &after[..end];
        out.push_str(&scalar_text(batch_var(vars, expr)?, expr)?);
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

/// Launch the GPUI settings window detached (cua-settings.exe next to cua.exe).
fn cmd_settings() -> Result<i32> {
    let exe = std::env::current_exe()
        .map_err(|e| anyhow!("current_exe: {e}"))?
        .parent()
        .ok_or_else(|| anyhow!("cua.exe has no parent directory"))?
        .join("cua-settings.exe");
    if !exe.is_file() {
        bail!("cua-settings.exe not found next to cua.exe ({}) — run install.ps1", exe.display());
    }
    let launched = cua_browser_bridge::spawn_detached_process(&exe.display().to_string(), "");
    if !launched {
        bail!("could not spawn {}", exe.display());
    }
    Ok(0)
}

fn env_off(name: &str) -> bool {
    matches!(
        std::env::var(name).as_deref(),
        Ok("0") | Ok("false") | Ok("off")
    )
}

/// Validate every statically-known step before the first one can mutate the
/// desktop. Steps that read batch variables (`${...}`) cannot be parsed yet and
/// pre-clap proxies (`child`, native hosts) have their own argument grammar.
fn preflight_batch(steps: &[BatchStep]) -> Vec<Value> {
    let mut errors = Vec::new();
    for (i, step) in steps.iter().enumerate() {
        if step.argv.is_empty() {
            errors.push(json!({"step": i, "argv": step.argv, "error": "empty argv"}));
            continue;
        }
        if step.argv.iter().any(|a| a.contains("${")) {
            continue;
        }
        let first = step.argv[0].as_str();
        if matches!(
            first,
            "child" | "__uia-invoke" | "__capture-helper" | "rfb" | "vnc"
        ) || first.starts_with("chrome-extension://")
        {
            continue;
        }
        let mut argv = Vec::with_capacity(step.argv.len() + 1);
        argv.push("cua.exe".to_string());
        argv.extend(step.argv.iter().cloned());
        if let Err(e) = Cli::try_parse_from(argv) {
            use clap::error::ErrorKind;
            if matches!(e.kind(), ErrorKind::DisplayHelp | ErrorKind::DisplayVersion) {
                continue;
            }
            errors.push(json!({"step": i, "argv": step.argv, "error": e.to_string()}));
        }
    }
    errors
}

fn cmd_batch(
    file: &str,
    continue_on_error: bool,
    preflight: bool,
    abort_on_mouse: bool,
) -> Result<i32> {
    let raw = std::fs::read_to_string(file)?.trim_start_matches('\u{feff}').to_string();
    let v: Value = serde_json::from_str(&raw)?;
    let steps = parse_steps(&v)?;
    if preflight {
        let errors = preflight_batch(&steps);
        if !errors.is_empty() {
            util::print_json(&json!({
                "schema": "cua-batch-result-v1",
                "ok": false,
                "validated": false,
                "preflight_errors": errors,
                "steps": [],
            }));
            return Ok(1);
        }
    }
    let watch = if abort_on_mouse {
        user_watch::MoveWatch::start()
    } else {
        None
    };
    let watch_status = if abort_on_mouse {
        if watch.is_some() { "armed" } else { "unavailable" }
    } else {
        "off"
    };
    let mut interrupted = false;
    let mut vars: std::collections::HashMap<String, Value> = std::collections::HashMap::new();
    let mut results = Vec::new();
    let mut codes = Vec::new();
    for (i, step) in steps.iter().enumerate() {
        if watch.as_ref().map(|w| w.moved()).unwrap_or(false) {
            interrupted = true;
            codes.push(1);
            results.push(json!({
                "step": i,
                "argv": step.argv,
                "skipped": true,
                "reason": "user moved the physical mouse",
            }));
            break;
        }
        let argv: Vec<String> = match step.argv.iter().map(|a| expand_arg(a, &vars)).collect::<Result<Vec<_>>>() {
            Ok(a) => a,
            Err(e) => {
                codes.push(1);
                results.push(json!({"step": i, "argv": step.argv, "exit": 1, "error": format!("{e:#}")}));
                if !continue_on_error {
                    break;
                }
                continue;
            }
        };
        eprintln!("[batch {}/{}] {:?}", i + 1, steps.len(), argv);
        let (code, parsed) = run_argv(&argv)?;
        let mut entry = json!({"step": i, "argv": argv, "exit": code});
        if let Some(name) = &step.capture {
            if code == 0 {
                match parsed {
                    Some(value) => {
                        vars.insert(name.clone(), value);
                        entry["captured"] = json!(name);
                    }
                    None => {
                        entry["error"] = json!("step produced no JSON result to capture");
                        codes.push(1);
                        results.push(entry);
                        if !continue_on_error {
                            break;
                        }
                        continue;
                    }
                }
            } else {
                entry["error"] = json!("step failed; variable was not bound");
            }
        }
        codes.push(code);
        results.push(entry);
        if code != 0 && !continue_on_error {
            break;
        }
    }
    // Movement during the final step has no remaining work to stop; the step
    // itself already completed, so a finished batch is not turned red.
    let ok = !interrupted && codes.iter().all(|c| *c == 0);
    let mut out = json!({
        "schema": "cua-batch-result-v1",
        "steps": results,
        "variables": vars.keys().collect::<Vec<_>>(),
        "ok": ok,
        "preflight": if preflight { "passed" } else { "skipped" },
        "user_move_watch": watch_status,
    });
    if interrupted {
        out["interrupted_by_user"] = json!(true);
        out["code"] = json!("interrupted_by_user");
        out["detail"] = json!("user moved the physical mouse; remaining steps were not run");
    }
    util::print_json(&out);
    Ok(if ok { 0 } else { 1 })
}

fn run_argv(argv: &[String]) -> Result<(i32, Option<Value>)> {
    let exe = std::env::current_exe()?;
    let out = std::process::Command::new(exe).args(argv).output()?;
    // do NOT forward child stdout (it is a separate JSON doc); echo to stderr for humans
    let parsed = serde_json::from_slice::<Value>(&out.stdout).ok();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    if !stdout.trim().is_empty() {
        eprintln!("[step] {}", stdout.trim_end());
    }
    if !stderr.trim().is_empty() {
        eprintln!("{}", stderr.trim_end());
    }
    Ok((out.status.code().unwrap_or(1), parsed))
}

fn cmd_replay(name: &str, verify: bool) -> Result<i32> {
    let path = util::ensure_data_dir().join("recordings").join(format!("{}.jsonl", util::sanitize(name)));
    let raw = std::fs::read_to_string(&path)
        .map_err(|_| anyhow!("recording '{name}' not found at {}", path.display()))?;
    let mut results = Vec::new();
    let mut all_ok = true;
    let mut all_verified = true;
    let mut verified_steps = 0usize;
    let mut unverified_steps = 0usize;
    for (i, line) in raw.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let rec: Value = serde_json::from_str(line)?;
        let cmd = rec["cmd"].as_str().unwrap_or("").to_string();
        let sig_before = rec["state_sig_after"].as_str().map(|s| s.to_string());
        let mut argv: Vec<String> = rec["args"]
            .as_array()
            .map(|a| a.iter().filter_map(|x| x.as_str().map(|s| s.to_string())).collect())
            .unwrap_or_default();
        if argv.first().map(|a| a.as_str()) != Some(cmd.as_str()) {
            argv.insert(0, cmd.clone());
        }
        eprintln!("[replay {}/{}] {:?}", i + 1, cmd, argv);
        let out = std::process::Command::new(std::env::current_exe()?)
            .args(&argv)
            .output()?;
        let code = out.status.code().unwrap_or(1);
        let step_ok = code == 0;
        let mut verified: Option<bool> = None;
        if verify {
            match &sig_before {
                Some(expected) => {
                    // recompute fingerprint of the target window after replayed action
                    let hwnd = rec["args"]
                        .as_array()
                        .and_then(|a| {
                            a.iter().position(|x| x == "--window").and_then(|p| a.get(p + 1)).and_then(|v| v.as_str().map(|s| s.to_string()))
                        });
                    if let Some(sel) = hwnd {
                        if let Ok(t) = resolve_target(&sel) {
                            if let Ok(cur) = util::state_fingerprint(t.info.hwnd) {
                                verified = Some(cur == *expected);
                            }
                        }
                    }
                    if verified == Some(true) {
                        verified_steps += 1;
                    } else {
                        // Missing fingerprint or unresolved target is not evidence
                        // of success; count it as unverified rather than skipping.
                        unverified_steps += 1;
                        all_verified = false;
                    }
                }
                None => {
                    verified = None;
                    unverified_steps += 1;
                    all_verified = false;
                }
            }
        }
        if !step_ok {
            all_ok = false;
        }
        results.push(json!({
            "step": i, "cmd": cmd, "exit": code, "ok": step_ok,
            "stdout_tail": String::from_utf8_lossy(&out.stdout).lines().last().unwrap_or(""),
            "verified": verified,
        }));
        if !step_ok {
            break; // stop on first failure, like batch
        }
    }
    util::print_json(&json!({
        "schema": "cua-replay-result-v1",
        "recording": name,
        "steps": results,
        "ok": all_ok,
        "verified": if verify { Value::Bool(all_verified) } else { Value::Null },
        "verified_steps": verified_steps,
        "unverified_steps": unverified_steps,
        "coverage": if verify {
            format!("{verified_steps}/{}", verified_steps + unverified_steps)
        } else {
            String::new()
        },
    }));
    Ok(if all_ok && (!verify || all_verified) { 0 } else { 1 })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_pair_accepts_the_documented_separators() {
        assert_eq!(parse_pair("10,20").unwrap(), (10.0, 20.0));
        assert_eq!(parse_pair("10x20").unwrap(), (10.0, 20.0));
        assert_eq!(parse_pair("-1.5 2.5").unwrap(), (-1.5, 2.5));
        assert!(parse_pair("10").is_err());
        assert!(parse_pair("a,b").is_err());
    }


    #[test]
    fn strip_record_args_removes_both_record_forms() {
        let args: Vec<String> = [
            "click", "--record", "trace", "--index", "3", "--record=other", "--window", "x",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        assert_eq!(
            strip_record_args(&args),
            vec!["click", "--index", "3", "--window", "x"]
                .iter()
                .map(|s| s.to_string())
                .collect::<Vec<_>>()
        );
    }
}

#[cfg(test)]
mod batch_tests {
    use super::*;
    use std::collections::HashMap;

    fn vars() -> HashMap<String, Value> {
        let mut m = HashMap::new();
        m.insert(
            "st".to_string(),
            serde_json::json!({
                "nodes": [
                    {"i": 0, "name": "root"},
                    {"i": 1, "name": "edit"}
                ],
                "state_id": "s-1",
                "ok": true
            }),
        );
        m
    }

    #[test]
    fn placeholders_resolve_fields_and_arrays() {
        let m = vars();
        assert_eq!(expand_arg("${st.nodes[1].i}", &m).unwrap(), "1");
        assert_eq!(expand_arg("id=${st.state_id}", &m).unwrap(), "id=s-1");
        assert_eq!(expand_arg("${st.ok}", &m).unwrap(), "true");
        assert_eq!(expand_arg("no-placeholder", &m).unwrap(), "no-placeholder");
    }

    #[test]
    fn placeholders_reject_unknown_paths_and_objects() {
        let m = vars();
        assert!(expand_arg("${missing}", &m).is_err());
        assert!(expand_arg("${st.nodes[9].i}", &m).is_err());
        assert!(expand_arg("${st.nodes}", &m).is_err());
        assert!(expand_arg("${st.state_id", &m).is_err());
    }

    #[test]
    fn batch_variable_names_are_restricted() {
        assert!(valid_var_name("st"));
        assert!(valid_var_name("_step1"));
        assert!(!valid_var_name("1st"));
        assert!(!valid_var_name("a.b"));
        assert!(!valid_var_name("a b"));
    }

    #[test]
    fn step_objects_and_legacy_arrays_parse() {
        let v = serde_json::json!({
            "steps": [
                ["state", "--window", "App"],
                {"argv": ["click", "--index", "${st.nodes[1].i}"], "as": "st2"}
            ]
        });
        let steps = parse_steps(&v).unwrap();
        assert_eq!(steps.len(), 2);
        assert!(steps[0].capture.is_none());
        assert_eq!(steps[1].capture.as_deref(), Some("st2"));
        assert_eq!(steps[1].argv[2], "${st.nodes[1].i}");
    }
}

#[cfg(test)]
mod effect_receipt_tests {
    use super::*;

    #[test]
    fn pixel_change_keeps_wire_type_and_needs_semantic_confirmation() {
        let mut report = ActionReport::new("ok", None);
        attach_effect_evidence(&mut report, json!({"verdict": "verified", "changed_px": 70}));
        let mut r = Receipt::new("click").ok(Value::Null, "delivered");
        r.effect = report.effect;
        r.extra.extend(report.extra);
        let wire = serde_json::to_value(&r).unwrap();
        assert_eq!(wire["effect"], "verified");
        assert_eq!(wire["effect_evidence"]["changed_px"], 70);
        assert_eq!(classify_outcome(&r), "unverifiable");
        r.verification = "passed".into();
        assert_eq!(classify_outcome(&r), "confirmed");
        let mut semantic = ActionReport::new("read back", None).with_effect("verified");
        attach_effect_evidence(&mut semantic, json!({"verdict": "suspected_noop"}));
        r.verification = "not_requested".into();
        r.effect = semantic.effect;
        r.extra.extend(semantic.extra);
        assert_eq!(classify_outcome(&r), "confirmed");
    }
}
