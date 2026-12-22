// util.rs — receipts, cache/state-ids, and safety policy.
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::io::Write as _;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

pub const RECEIPT_SCHEMA: &str = "cua-action-receipt-v1";

/// Agent-facing output switch. The full CLI surface and full JSON stay
/// available; this only selects a smaller rendering for model consumption.
static BRIEF: AtomicBool = AtomicBool::new(false);

pub fn set_brief(enabled: bool) {
    BRIEF.store(enabled, Ordering::Relaxed);
}

pub fn env_truthy(name: &str) -> bool {
    std::env::var(name)
        .ok()
        .map(|v| {
            matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            )
        })
        .unwrap_or(false)
}

/// `--brief` wins; otherwise `CUA_BRIEF=1` enables the same view for a whole
/// shell, including resident-host and child-session dispatch.
pub fn apply_brief_flag(flag: bool) {
    set_brief(flag || env_truthy("CUA_BRIEF"));
}

/// `--no-activity`: skip the desktop input observer for this process. The
/// observer is a detached helper; a driver that cannot afford it (or wants a
/// self-contained process) turns it off here instead of exporting the env var.
pub fn apply_no_activity() {
    std::env::set_var("CUA_ACTIVITY", "0");
}

static VERIFY_EFFECT: AtomicBool = AtomicBool::new(false);

pub fn set_verify_effect(enabled: bool) {
    VERIFY_EFFECT.store(enabled, Ordering::Relaxed);
}

pub fn verify_effect() -> bool {
    VERIFY_EFFECT.load(Ordering::Relaxed) || env_truthy("CUA_VERIFY_EFFECT")
}

/// Milliseconds an action is allowed to settle before the effect probe reads
/// the window back. Short on purpose: a slow read would make the receipt lag
/// the action it describes. Capped so a bad env value cannot stall a command.
pub fn effect_settle_ms() -> u64 {
    std::env::var("CUA_EFFECT_SETTLE_MS")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(120)
        .clamp(0, 500)
}

/// The full-mode warning used to print on every invocation, which trained
/// drivers to ignore stderr. Print it once per session instead; the receipt
/// carries `policy` on every command, so the state stays visible without the
/// repeated line.
pub fn warn_full_mode_once() {
    let p = ensure_data_dir()
        .join("cache")
        .join(scoped("full-mode-warned", "json"));
    if p.exists() {
        return;
    }
    eprintln!(
        "warning: cua full mode is active — the application deny list is NOT enforced (prints once per session)"
    );
    let _ = std::fs::write(
        p,
        serde_json::to_vec(&serde_json::json!({"session": session(), "ts": now_iso()}))
            .unwrap_or_default(),
    );
}

pub fn brief_enabled() -> bool {
    BRIEF.load(Ordering::Relaxed) || env_truthy("CUA_BRIEF")
}

fn empty_json(v: &serde_json::Value) -> bool {
    match v {
        serde_json::Value::Null => true,
        serde_json::Value::String(s) => s.is_empty(),
        serde_json::Value::Array(a) => a.is_empty(),
        serde_json::Value::Object(o) => o.is_empty(),
        _ => false,
    }
}

fn drop_key(key: &str, value: &serde_json::Value) -> bool {
    match key {
        // Audit / transport fields: the full receipt is one command away, but
        // these do not help the next action.
        "receipt_schema" | "tool" | "ts" | "dispatched" | "elapsed_ms"
        | "input_mode" | "delivery" | "actual_delivery" | "route" | "effect" | "sig"
        | "observation" | "config_path" | "data_dir" => true,
        // Keep only exceptional values; absent means the normal case.
        "verification" => value.as_str() == Some("not_requested"),
        "evidence" => value.as_str() == Some("complete"),
        "safety_mode" => value.as_str() == Some("standard"),
        "warmup_retry" => value.is_null() || value == &serde_json::Value::Bool(false),
        "truncated" => value == &serde_json::Value::Bool(false),
        "errors" => value.as_i64() == Some(0),
        "rendered" => value == &serde_json::Value::Bool(true),
        "desktop_area" => value == &serde_json::Value::Bool(false),
        "disabled" | "offscreen" => value == &serde_json::Value::Bool(false),
        "ctl" => value == &serde_json::Value::Bool(true),
        _ => false,
    }
}

/// Strip audit fields, empty values and redundant false flags recursively.
/// Arrays keep their order; objects keep their insertion order. This is a
/// rendering transform only: callers still exit with their original status.
pub fn compact_json(v: &serde_json::Value) -> serde_json::Value {
    compact_json_inner(v, true)
}

fn compact_json_inner(v: &serde_json::Value, top: bool) -> serde_json::Value {
    match v {
        serde_json::Value::Object(map) => {
            // Node class names are useful for diagnosis but not for choosing an
            // action: `i`/type/name/rect/state already identify the element.
            let is_node = map.contains_key("i") && map.contains_key("type");
            let mut out = serde_json::Map::new();
            for (k, val) in map {
                if is_node && k == "class" {
                    continue;
                }
                // Keep the top-level schema so an agent can tell receipt and
                // observation versions apart; nested schemas stay audit noise.
                if k == "schema" && !top {
                    continue;
                }
                if drop_key(k, val) {
                    continue;
                }
                let compacted = if k == "detail" {
                    val.as_str()
                        .and_then(|s| serde_json::from_str::<serde_json::Value>(s).ok())
                        .map(|v| compact_json_inner(&v, false))
                        .unwrap_or_else(|| compact_json_inner(val, false))
                } else {
                    compact_json_inner(val, false)
                };
                if empty_json(&compacted) {
                    continue;
                }
                out.insert(k.clone(), compacted);
            }
            serde_json::Value::Object(out)
        }
        serde_json::Value::Array(a) => serde_json::Value::Array(
            a.iter().map(|v| compact_json_inner(v, false)).collect(),
        ),
        other => other.clone(),
    }
}

/// The single JSON output path for commands and receipts. Full output is
/// byte-for-byte the old pretty JSON; `--brief`/`CUA_BRIEF=1` selects the
/// compact view.
pub fn print_json(v: &serde_json::Value) {
    // Trajectory capture must see the full payload before --brief compacts it;
    // a recorder that only saw the agent view would lose audit fields.
    crate::traj::capture_output(v);
    let mut out = std::io::stdout();
    if brief_enabled() {
        let mut compacted = compact_json(v);
        // The wait receipt repeats the last snapshot as `found` when no
        // element condition was used. Keep one copy in the agent view.
        if v.get("schema").and_then(|s| s.as_str()) == Some("cua-wait-v1") {
            if let Some(o) = compacted.as_object_mut() {
                if o.get("found").is_some() && o.get("found") == o.get("last") {
                    o.remove("last");
                }
            }
        }
        // Agent view is machine-first: one JSON document per command, no
        // pretty-print whitespace. Full mode keeps the historical layout.
        let _ = serde_json::to_writer(&mut out, &compacted);
    } else {
        let _ = serde_json::to_writer_pretty(&mut out, v);
    }
    let _ = out.write_all(b"\n");
    let _ = out.flush();
}

/// The fixed bootstrap directory. `config.json` stays here so the CLI can
/// read `data_root` before it knows where the movable data lives. Tests and
/// isolated agent sessions set `CUA_DATA_DIR`, which pins the data root; a
/// config written inside that root is used by them as before.
pub fn base_data_dir() -> std::path::PathBuf {
    if let Ok(d) = std::env::var("CUA_DATA_DIR") {
        if !d.trim().is_empty() {
            return std::path::PathBuf::from(d);
        }
    }
    default_base_dir()
}

fn default_base_dir() -> std::path::PathBuf {
    let base = std::env::var("LOCALAPPDATA")
        .unwrap_or_else(|_| std::env::var("USERPROFILE").unwrap_or_else(|_| ".".into()));
    std::path::Path::new(&base).join("cua")
}

/// Where config.json lives. `CUA_CONFIG_DIR` is used by child sessions to
/// keep the bootstrap settings while `CUA_DATA_DIR` points at the movable tree.
fn config_root() -> std::path::PathBuf {
    if let Ok(d) = std::env::var("CUA_CONFIG_DIR") {
        let d = d.trim();
        if !d.is_empty() {
            return std::path::PathBuf::from(d);
        }
    }
    if let Ok(d) = std::env::var("CUA_DATA_DIR") {
        let d = d.trim();
        if !d.is_empty() {
            return std::path::PathBuf::from(d);
        }
    }
    default_base_dir()
}

/// The bootstrap config directory, independent of `CUA_DATA_DIR`. Child
/// sessions use this when their inherited data root has no bootstrap config.
pub fn default_config_dir() -> std::path::PathBuf {
    default_base_dir()
}

/// Pick the config a child command should read: the isolated config when the
/// data dir carries one, else the real bootstrap config.
pub fn config_dir_for_data(data: &std::path::Path) -> std::path::PathBuf {
    if data.join("config.json").is_file() {
        data.to_path_buf()
    } else {
        default_config_dir()
    }
}

/// The movable data root: cache, recordings, sandbox/session state, browser
/// profiles and the default model directory. `CUA_DATA_DIR` still wins for
/// isolated runs; otherwise `data_root` in config.json is honoured, with the
/// bootstrap directory as the default.
pub fn data_dir() -> std::path::PathBuf {
    if let Ok(d) = std::env::var("CUA_DATA_DIR") {
        if !d.trim().is_empty() {
            return std::path::PathBuf::from(d);
        }
    }
    if let Some(root) = configured_data_root() {
        return root;
    }
    base_data_dir()
}

fn configured_data_root() -> Option<std::path::PathBuf> {
    let raw = load_config_json()
        .get("data_root")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(std::path::PathBuf::from)?;
    Some(raw)
}

pub fn ensure_data_dir() -> std::path::PathBuf {
    let d = data_dir();
    let _ = std::fs::create_dir_all(d.join("recordings"));
    let _ = std::fs::create_dir_all(d.join("cache"));
    d
}

pub fn now_iso() -> String {
    let d = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let secs = d.as_secs();
    let ms = d.subsec_millis();
    // civil-from-days (Howard Hinnant algorithm)
    let days = (secs / 86400) as i64;
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z.rem_euclid(146097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let dd = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    let sod = secs % 86400;
    let (hh, mm, ss) = (sod / 3600, (sod % 3600) / 60, sod % 60);
    format!("{y:04}-{m:02}-{dd:02}T{hh:02}:{mm:02}:{ss:02}.{ms:03}Z")
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Receipt {
    pub schema: String,
    pub tool: String,
    pub cmd: String,
    pub ts: String,
    pub target: serde_json::Value,
    pub dispatched: bool,
    pub status: String, // ok | refused | failed
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub elapsed_ms: Option<u128>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state_id: Option<String>,
    /// not_requested | passed | failed | unknown
    #[serde(default = "verification_default")]
    pub verification: String,
    /// complete | incomplete (e.g. the action ran but its record could not be written)
    #[serde(default = "evidence_default")]
    pub evidence: String,
    /// auto | a11y | event | background | background-a11y (when the action has a mode)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_mode: Option<String>,
    /// auto | background | foreground (requested delivery contract)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delivery: Option<String>,
    /// background | foreground | a11y (what actually delivered the action)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub actual_delivery: Option<String>,
    /// uia_pixel | uia | pen | post_message | send_input | none
    #[serde(skip_serializing_if = "Option::is_none")]
    pub route: Option<String>,
    /// verified | suspected_noop | unverifiable
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effect: Option<String>,
    /// Five-state outcome for agent escalation:
    /// confirmed | partial | unverifiable | suspected_noop | refused
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outcome: Option<String>,
    /// true when the desktop foreground window changed during dispatch
    #[serde(rename = "foregroundChanged", skip_serializing_if = "Option::is_none")]
    pub foreground_changed: Option<bool>,
    /// machine-readable refusal code (e.g. background_unavailable)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    /// true when the user physically held Esc and the input sequence stopped
    #[serde(default, skip_serializing_if = "is_false")]
    pub interrupted_by_user: bool,
    /// concrete next step for a refusal
    #[serde(skip_serializing_if = "Option::is_none")]
    pub suggestion: Option<String>,
    /// standard | full; full records that the application deny list was not enforced
    #[serde(skip_serializing_if = "Option::is_none")]
    pub safety_mode: Option<String>,
    /// Command-specific evidence (permission_context, scroll_evidence, paste_verify, ...).
    /// Flattened so new evidence does not need a schema change per feature.
    #[serde(flatten)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

fn verification_default() -> String {
    "not_requested".into()
}

fn evidence_default() -> String {
    "complete".into()
}

fn is_false(v: &bool) -> bool {
    !*v
}

pub struct ActionMeta {
    pub cmd: String,
    pub argv: Vec<String>,
    pub record: Option<String>,
}

impl ActionMeta {
    pub fn new(cmd: &str, argv: Vec<String>, record: &Option<String>) -> Self {
        ActionMeta {
            cmd: cmd.to_string(),
            argv,
            record: record.clone(),
        }
    }
}

/// Shared tail for normal and sandbox actions: persist the recording and make a
/// failure visible as incomplete evidence instead of pretending it was recorded.
pub fn finish_action(meta: &ActionMeta, mut r: Receipt, sig_after: Option<&str>) -> Receipt {
    if let Some(name) = &meta.record {
        match record_append(
            name,
            &meta.cmd,
            &serde_json::json!(meta.argv),
            &r,
            sig_after,
        ) {
            Ok(()) => {
                if r.status == "ok" {
                    r.detail = Some(format!(
                        "{}; recorded to '{}'",
                        r.detail.clone().unwrap_or_default(),
                        name
                    ));
                }
            }
            Err(e) => {
                r.evidence = "incomplete".into();
                r.detail = Some(format!(
                    "{}; action ran but recording to '{}' failed: {e:#}",
                    r.detail.clone().unwrap_or_default(),
                    name
                ));
            }
        }
    }
    r
}

impl Receipt {
    pub fn new(cmd: &str) -> Self {
        let full = load_config().full_mode;
        let mut extra = serde_json::Map::new();
        // One line that says what the run was actually allowed to do, instead
        // of leaving a caller to infer enforcement from `safety_mode`.
        extra.insert(
            "policy".into(),
            serde_json::json!({
                "mode": if full { "full" } else { "standard" },
                "deny_processes_enforced": !full,
            }),
        );
        Receipt {
            schema: RECEIPT_SCHEMA.to_string(),
            tool: "cua".into(),
            cmd: cmd.into(),
            ts: now_iso(),
            target: serde_json::Value::Null,
            dispatched: false,
            status: "failed".into(),
            detail: None,
            elapsed_ms: None,
            state_id: None,
            verification: "not_requested".into(),
            evidence: "complete".into(),
            input_mode: None,
            delivery: None,
            actual_delivery: None,
            route: None,
            effect: None,
            outcome: None,
            foreground_changed: None,
            code: None,
            interrupted_by_user: false,
            suggestion: None,
            safety_mode: Some(if full { "full".into() } else { "standard".into() }),
            extra,
        }
    }
    pub fn ok(mut self, target: serde_json::Value, detail: &str) -> Self {
        self.target = target;
        self.dispatched = true;
        self.status = "ok".into();
        self.detail = Some(detail.into());
        self
    }
    pub fn refused(mut self, target: serde_json::Value, detail: &str) -> Self {
        self.target = target;
        self.dispatched = false;
        self.status = "refused".into();
        self.detail = Some(detail.into());
        self
    }
    pub fn fail(mut self, target: serde_json::Value, detail: &str) -> Self {
        self.target = target;
        self.dispatched = false;
        self.status = "failed".into();
        self.detail = Some(detail.into());
        self
    }
    pub fn print(&self) {
        // Route all receipts through print_json so --brief applies to action
        // results as well as state/app/check output.
        if let Ok(mut v) = serde_json::to_value(self) {
            redact_diagnostics(&mut v, &[]);
            print_json(&v);
        }
    }
    pub fn exit_code(&self) -> i32 {
        match self.status.as_str() {
            "ok" => 0,
            "refused" => 2,
            _ => 1,
        }
    }
}

// ---------------- state-id / cache ----------------

pub fn new_state_id() -> String {
    let d = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let mut h: u64 = 0xcbf29ce484222325;
    for b in format!("{}-{:?}", d.as_nanos(), std::process::id()).bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    format!("s-{:x}", h)
}

/// Observation cache namespace. A second agent/session sets CUA_SESSION so its
/// last-state and element indices cannot overwrite another session's. The
/// default keeps the historical filenames for compatibility.
pub fn session() -> String {
    std::env::var("CUA_SESSION")
        .ok()
        .map(|s| sanitize(&s))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "default".to_string())
}

fn scoped(name: &str, ext: &str) -> String {
    let s = session();
    if s == "default" {
        format!("{name}.{ext}")
    } else {
        format!("{name}-{s}.{ext}")
    }
}

pub fn save_last_state(state_id: &str, hwnd: isize, tree_sig: &str) {
    save_last_state_ex(state_id, hwnd, tree_sig, None, None);
}

/// Extended form: also records the observed window geometry and frame size so a
/// later action can tell whether the observation is still spatially valid.
/// `geom` is the window rect in screen coordinates ``[x, y, w, h]``; `frame` is
/// the captured pixel size ``[w, h]``.
pub fn save_last_state_ex(
    state_id: &str,
    hwnd: isize,
    tree_sig: &str,
    geom: Option<[i32; 4]>,
    frame: Option<[u32; 2]>,
) {
    let p = ensure_data_dir()
        .join("cache")
        .join(scoped("last-state", "json"));
    let mut v = serde_json::json!({"state_id": state_id, "hwnd": hwnd, "sig": tree_sig, "session": session(), "ts": now_iso(), "ts_ms": now_ms()});
    if let Some(g) = geom {
        v["geom"] = serde_json::json!(g);
    }
    if let Some(f) = frame {
        v["frame"] = serde_json::json!(f);
    }
    let _ = std::fs::write(p, serde_json::to_vec(&v).unwrap_or_default());
}

/// Unix epoch milliseconds, used by the shot_id TTL. The ISO `ts` field stays
/// for humans and older readers.
pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub fn load_last_state() -> Option<serde_json::Value> {
    let p = ensure_data_dir()
        .join("cache")
        .join(scoped("last-state", "json"));
    std::fs::read(p)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
}

/// How old the last observation is, in milliseconds. Falls back to the state
/// file's mtime for a state written by an older build that has no `ts_ms`.
pub fn last_state_age_ms() -> Option<u64> {
    let v = load_last_state()?;
    if let Some(ms) = v["ts_ms"].as_u64() {
        return Some(now_ms().saturating_sub(ms));
    }
    let p = ensure_data_dir()
        .join("cache")
        .join(scoped("last-state", "json"));
    let mtime = std::fs::metadata(p).ok()?.modified().ok()?;
    let at = mtime.duration_since(std::time::UNIX_EPOCH).ok()?.as_millis() as u64;
    Some(now_ms().saturating_sub(at))
}

/// How long a capture may still authorize coordinates for a second action.
/// `CUA_SHOT_TTL_MS` overrides; 0 disables the grace window (one-shot capture).
pub fn shot_ttl_ms() -> u64 {
    std::env::var("CUA_SHOT_TTL_MS")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(10_000)
        .clamp(0, 60_000)
}

/// Invalidate the freshness token after a successful coordinate action. The
/// window, geometry and observation time are kept so the next action can still
/// be scoped and can still fall inside the TTL; only the state_id that
/// authorizes coordinates is cleared.
pub fn consume_last_state() {
    let mut v = load_last_state().unwrap_or(serde_json::Value::Null);
    if !v.is_object() {
        save_last_state("", 0, "");
        return;
    }
    v["state_id"] = serde_json::json!("");
    v["consumed"] = serde_json::json!(true);
    let p = ensure_data_dir()
        .join("cache")
        .join(scoped("last-state", "json"));
    let _ = std::fs::write(p, serde_json::to_vec(&v).unwrap_or_default());
}

pub fn save_elements(hwnd: isize, elements: &serde_json::Value) -> std::path::PathBuf {
    let p = ensure_data_dir()
        .join("cache")
        .join(scoped(&format!("elements-{hwnd}"), "json"));
    let _ = std::fs::write(&p, serde_json::to_vec(elements).unwrap_or_default());
    p
}

pub fn load_elements(hwnd: isize) -> Option<serde_json::Value> {
    let p = ensure_data_dir()
        .join("cache")
        .join(scoped(&format!("elements-{hwnd}"), "json"));
    std::fs::read(p)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
}

/// Runtime-id overrides recorded by successful attribute relocations.
/// Observations are immutable snapshots, so a relocated element is recorded
/// here (old rid -> live rid) instead of rewriting the observation; index
/// actions keep their original indices and resolve through this map.
pub fn save_rid_override(hwnd: isize, old: &[i32], new: &[i32]) {
    let p = ensure_data_dir()
        .join("cache")
        .join(scoped(&format!("rid-fix-{hwnd}"), "json"));
    let mut map: std::collections::HashMap<String, Vec<i32>> = std::fs::read(&p)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default();
    let key = serde_json::to_string(old).unwrap_or_default();
    if !key.is_empty() {
        map.insert(key, new.to_vec());
        let _ = std::fs::write(&p, serde_json::to_vec(&map).unwrap_or_default());
    }
}

pub fn load_rid_override(hwnd: isize, old: &[i32]) -> Option<Vec<i32>> {
    let p = ensure_data_dir()
        .join("cache")
        .join(scoped(&format!("rid-fix-{hwnd}"), "json"));
    let map: std::collections::HashMap<String, Vec<i32>> = std::fs::read(&p)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())?;
    let key = serde_json::to_string(old).ok()?;
    map.get(&key).cloned()
}

fn write_atomic(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    let name = path
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "obs".into());
    let tmp = path.with_file_name(format!(".{name}.tmp-{}", std::process::id()));
    std::fs::write(&tmp, bytes)?;
    if std::fs::rename(&tmp, path).is_err() {
        let _ = std::fs::remove_file(path);
        std::fs::rename(&tmp, path)?;
    }
    Ok(())
}

/// An observation is immutable: nodes, signature, truncation flag and screenshot
/// metadata are written once under its id. The last-observation pointer selects
/// which immutable snapshot index actions resolve against.
pub fn save_observation(
    id: &str,
    hwnd: isize,
    sig: &str,
    truncated: bool,
    nodes: &serde_json::Value,
    screenshot: Option<&serde_json::Value>,
) -> Result<std::path::PathBuf> {
    let p = ensure_data_dir()
        .join("cache")
        .join(format!("obs-{id}.json"));
    let v = serde_json::json!({
        "schema": "cua-observation-v1",
        "id": id,
        "session": session(),
        "hwnd": hwnd,
        "sig": sig,
        "truncated": truncated,
        "created": now_iso(),
        "nodes": nodes,
        "screenshot": screenshot,
    });
    write_atomic(&p, &serde_json::to_vec(&v)?)?;
    prune_observations_in(&ensure_data_dir().join("cache"), OBS_RETAIN);
    Ok(p)
}

/// Persist a complete v2 snapshot. The immutable cache keeps the full UIA
/// nodes under `nodes` (index actions resolve against that exact tree) and the
/// v2 `elements` alongside it.
pub fn save_observation_value(
    id: &str,
    hwnd: isize,
    value: &serde_json::Value,
) -> Result<std::path::PathBuf> {
    let p = ensure_data_dir()
        .join("cache")
        .join(format!("obs-{id}.json"));
    let mut v = value.clone();
    if let Some(obj) = v.as_object_mut() {
        obj.insert("schema".into(), serde_json::json!("cua-observation-v2"));
        obj.insert("id".into(), serde_json::json!(id));
        obj.insert("hwnd".into(), serde_json::json!(hwnd));
        obj.entry("created")
            .or_insert_with(|| serde_json::json!(now_iso()));
    }
    write_atomic(&p, &serde_json::to_vec(&v)?)?;
    prune_observations_in(&ensure_data_dir().join("cache"), OBS_RETAIN);
    Ok(p)
}

pub fn save_last_observation(hwnd: isize, id: &str) {
    let p = ensure_data_dir()
        .join("cache")
        .join(scoped(&format!("last-observation-{hwnd}"), "json"));
    let v = serde_json::json!({"id": id, "hwnd": hwnd, "session": session(), "ts": now_iso()});
    let _ = write_atomic(&p, &serde_json::to_vec(&v).unwrap_or_default());
}

pub fn last_observation_id(hwnd: isize) -> Option<String> {
    let p = ensure_data_dir()
        .join("cache")
        .join(scoped(&format!("last-observation-{hwnd}"), "json"));
    std::fs::read(p)
        .ok()
        .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
        .and_then(|v| v["id"].as_str().map(|s| s.to_string()))
}

pub fn load_observation(hwnd: isize) -> Option<serde_json::Value> {
    let id = last_observation_id(hwnd)?;
    let p = ensure_data_dir()
        .join("cache")
        .join(format!("obs-{id}.json"));
    std::fs::read(p)
        .ok()
        .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
}

fn pinned_observation_id() -> Option<String> {
    std::env::var("CUA_OBSERVATION_ID")
        .ok()
        .filter(|s| !s.trim().is_empty())
}

/// Per-invocation observation binding (`--observation-id`), set by main before
/// dispatch. Takes precedence over the CUA_OBSERVATION_ID environment pin;
/// unlike the pointer fallback it never silently degrades to the latest
/// observation — an id that does not resolve for the target window fails the
/// action instead.
static OBS_OVERRIDE: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

pub fn set_observation_override(id: &str) {
    let id = id.trim();
    if !id.is_empty() {
        if let Ok(mut g) = OBS_OVERRIDE.lock() {
            *g = Some(id.to_string());
        }
    }
}

pub fn clear_observation_override() {
    if let Ok(mut g) = OBS_OVERRIDE.lock() {
        *g = None;
    }
}

pub fn observation_override() -> Option<String> {
    OBS_OVERRIDE.lock().ok().and_then(|g| g.clone())
}

/// Per-invocation UI-tree revision (`--revision <sig>`). Every mutating action
/// checks it against the target's current tree before delivery; a changed tree
/// refuses with `stale_revision` instead of acting on a stale element.
static REV_OVERRIDE: Mutex<Option<String>> = Mutex::new(None);

pub fn set_revision_override(rev: &str) {
    let rev = rev.trim();
    if !rev.is_empty() {
        if let Ok(mut g) = REV_OVERRIDE.lock() {
            *g = Some(rev.to_string());
        }
    }
}

pub fn clear_revision_override() {
    if let Ok(mut g) = REV_OVERRIDE.lock() {
        *g = None;
    }
}

pub fn revision_override() -> Option<String> {
    REV_OVERRIDE.lock().ok().and_then(|g| g.clone())
}

fn load_observation_by_id(id: &str, hwnd: isize) -> Option<serde_json::Value> {
    let p = ensure_data_dir()
        .join("cache")
        .join(format!("obs-{id}.json"));
    std::fs::read(p)
        .ok()
        .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
        .filter(|v| v["hwnd"].as_i64() == Some(hwnd as i64))
}

/// Nodes for index actions: the explicit `--observation-id` override wins (no
/// fallback — a wrong id must fail the action, not silently observe anew), then
/// the `CUA_OBSERVATION_ID` pin, then the latest observation pointer, with the
/// legacy elements cache as the final fallback.
pub fn load_observation_nodes(hwnd: isize) -> Option<serde_json::Value> {
    if let Some(id) = observation_override() {
        return load_observation_by_id(&id, hwnd).and_then(|v| v.get("nodes").cloned());
    }
    if let Some(id) = pinned_observation_id() {
        return load_observation_by_id(&id, hwnd).and_then(|v| v.get("nodes").cloned());
    }
    load_observation(hwnd)
        .and_then(|v| v.get("nodes").cloned())
        .or_else(|| load_elements(hwnd))
}

/// Element arrays from either observation schema: v1 uses `nodes`, v2 uses
/// `elements` (with the raw tree under `uia_nodes`).
fn observation_entries(v: &serde_json::Value) -> Option<serde_json::Value> {
    for key in ["nodes", "elements", "uia_nodes"] {
        if let Some(entries) = v.get(key) {
            if entries.is_array() {
                return Some(entries.clone());
            }
        }
    }
    None
}

/// Runtime-id resolution helper; unlike `load_observation_nodes`, it accepts
/// the v2 `elements`/`uia_nodes` arrays too.
pub fn load_observation_any_nodes(hwnd: isize) -> Option<serde_json::Value> {
    if let Some(id) = observation_override().or_else(pinned_observation_id) {
        return load_observation_by_id(&id, hwnd).and_then(|v| observation_entries(&v));
    }
    load_observation(hwnd)
        .and_then(|v| observation_entries(&v))
        .or_else(|| load_elements(hwnd))
}

pub fn load_observation_any_nodes_by_id(id: &str, hwnd: isize) -> Option<serde_json::Value> {
    load_observation_by_id(id, hwnd).and_then(|v| observation_entries(&v))
}

const OBS_RETAIN: usize = 500;

fn prune_observations_in(dir: &std::path::Path, keep: usize) {
    let Ok(read) = std::fs::read_dir(dir) else {
        return;
    };
    let pinned = pinned_observation_id().or_else(observation_override);
    let mut files: Vec<(std::time::SystemTime, std::path::PathBuf)> = read
        .filter_map(|e| e.ok())
        .filter(|e| {
            let name = e.file_name().to_string_lossy().to_string();
            name.starts_with("obs-")
                && name.ends_with(".json")
                && pinned
                    .as_ref()
                    .map(|id| name != format!("obs-{id}.json"))
                    .unwrap_or(true)
        })
        .filter_map(|e| {
            let p = e.path();
            let t = e.metadata().ok()?.modified().ok()?;
            Some((t, p))
        })
        .collect();
    if files.len() <= keep {
        return;
    }
    files.sort_by_key(|(t, _)| *t);
    for (_, p) in files.iter().take(files.len() - keep) {
        let _ = std::fs::remove_file(p);
    }
}

// ---------------- safety (no-negotiables + confirmation levels) ----------------

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct SafetyConfig {
    pub deny_processes: Vec<String>,
    pub deny_key_modifiers: Vec<String>,
    pub require_shot_id_for_coords: bool,
    pub levels: std::collections::BTreeMap<String, String>, // action -> handoff|confirm|preapprove|none
    /// Opt-in escape hatch: stop enforcing `deny_processes` for every command.
    /// Coordinate-shot, Always-Confirm and Windows-key guards stay in force.
    pub full_mode: bool,
}

impl Default for SafetyConfig {
    fn default() -> Self {
        // no-negotiables (Windows) + coordinate guard
        SafetyConfig {
            deny_processes: [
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
            ]
            .iter()
            .map(|s| s.to_string())
            .collect(),
            deny_key_modifiers: ["win", "meta", "logo"]
                .iter()
                .map(|s| s.to_string())
                .collect(),
            require_shot_id_for_coords: true,
            levels: [
                ("close".to_string(), "confirm".to_string()),
                ("drag".to_string(), "preapprove".to_string()),
                ("click".to_string(), "preapprove".to_string()),
                ("set-value".to_string(), "preapprove".to_string()),
                ("clipboard".to_string(), "preapprove".to_string()),
                ("key".to_string(), "preapprove".to_string()),
                ("type".to_string(), "none".to_string()),
            ]
            .into_iter()
            .collect(),
            full_mode: false,
        }
    }
}

pub fn load_config() -> SafetyConfig {
    let p = config_path();
    if let Ok(b) = std::fs::read(&p) {
        let b = b.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&b);
        if let Ok(c) = serde_json::from_slice(b) {
            return c;
        }
    }
    SafetyConfig::default()
}

/// Raw config JSON, for keys SafetyConfig does not model (e.g. `browser_port`).
pub fn load_config_json() -> serde_json::Value {    let p = config_path();
    std::fs::read(p)
        .ok()
        .and_then(|b| {
            let b = b
                .strip_prefix(b"\xEF\xBB\xBF".as_slice())
                .unwrap_or(&b)
                .to_vec();
            serde_json::from_slice(&b).ok()
        })
        .unwrap_or_else(|| serde_json::json!({}))
}

/// Default delivery preference for actions without an explicit --background.
/// `background` keeps the real pointer/focus untouched; `auto` is historical.
pub fn input_policy() -> String {
    load_config_json()
        .get("input_policy")
        .and_then(|v| v.as_str())
        .unwrap_or("auto")
        .to_ascii_lowercase()
}

/// The MCP client that spawned this CLI, exported by `cua mcp` for its child
/// tool calls. Direct CLI runs leave it unset and therefore have no self-guard.
pub fn mcp_host_pid() -> Option<u32> {
    std::env::var("CUA_MCP_HOST_PID")
        .ok()
        .and_then(|v| v.trim().parse::<u32>().ok())
        .filter(|p| *p != 0)
}

pub fn protected_pids() -> Vec<u32> {
    let mut out = Vec::new();
    if let Some(host) = mcp_host_pid() {
        out.push(host);
    }
    if let Ok(list) = std::env::var("CUA_PROTECTED_PIDS") {
        for part in list.split(',') {
            if let Ok(pid) = part.trim().parse::<u32>() {
                if pid != 0 && !out.contains(&pid) {
                    out.push(pid);
                }
            }
        }
    }
    out
}

pub fn allow_self_target() -> bool {
    std::env::var("CUA_ALLOW_SELF_TARGET").as_deref() == Ok("1")
}

/// Config lives in the bootstrap directory, not in the movable data root:
/// `data_root` is read from this file to find everything else.
pub fn config_path() -> std::path::PathBuf {
    config_root().join("config.json")
}

/// Toggle full mode while preserving every other key in config.json.
/// A malformed or non-object config is never overwritten.
pub fn set_full_mode(enabled: bool) -> Result<std::path::PathBuf> {
    let p = config_path();
    let mut raw: serde_json::Value = match std::fs::read(&p) {
        Ok(b) => {
            let b = b.strip_prefix(b"\xEF\xBB\xBF".as_slice()).unwrap_or(&b);
            serde_json::from_slice(b).with_context(|| {
                format!(
                    "{} is not valid JSON; refusing to overwrite it",
                    p.display()
                )
            })?
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => serde_json::json!({}),
        Err(e) => return Err(anyhow::Error::new(e).context(format!("read {}", p.display()))),
    };
    raw.as_object_mut()
        .with_context(|| format!("{} must contain a JSON object", p.display()))?
        .insert("full_mode".into(), serde_json::Value::Bool(enabled));
    let mut bytes = serde_json::to_vec_pretty(&raw)?;
    bytes.push(b'\n');
    std::fs::write(&p, bytes).with_context(|| format!("write {}", p.display()))?;
    Ok(p)
}

pub fn process_image_name(pid: u32) -> Option<String> {
    crate::win::process_name(pid).map(|n| n.to_ascii_lowercase())
}

/// Env vars that silently break third-party apps when inherited from an automation
/// shell: an Electron app that sees ELECTRON_RUN_AS_NODE runs as bare Node and exits 0
/// without ever creating a window; a stray crashpad pipe name hijacks Chromium helpers.
const TOXIC_EXACT: &[&str] = &[
    "ELECTRON_RUN_AS_NODE",
    "CHROME_CRASHPAD_PIPE_NAME",
    "NODE_OPTIONS",
    "NODE_PATH",
    "NODE_REPL_EXTERNAL_MODULE",
    "NODE_REPL_HISTORY",
];
const TOXIC_PREFIX: &[&str] = &["ELECTRON_"];

fn toxic(key_upper: &str) -> bool {
    TOXIC_EXACT.iter().any(|k| *k == key_upper)
        || TOXIC_PREFIX.iter().any(|p| key_upper.starts_with(p))
}

/// Wide environment block (CreateProcessW format) with the toxic vars stripped.
pub fn sanitized_env_block() -> Vec<u16> {
    let mut block: Vec<u16> = Vec::new();
    for (k, v) in std::env::vars() {
        if toxic(&k.to_ascii_uppercase()) {
            continue;
        }
        for unit in format!("{k}={v}").encode_utf16() {
            block.push(unit);
        }
        block.push(0);
    }
    block.push(0);
    block
}

pub fn stripped_env_keys() -> Vec<String> {
    std::env::vars()
        .map(|(k, _)| k)
        .filter(|k| toxic(&k.to_ascii_uppercase()))
        .collect()
}

/// Which deny-list entry, if any, matches this launch/open target?
/// Covers bare names, file names, `.exe` stems and URI schemes (`ms-settings:display`),
/// which is how Settings and other protected surfaces are actually opened.
pub fn denied_token(cfg: &SafetyConfig, raw: &str) -> Option<String> {
    if cfg.full_mode {
        return None;
    }
    let low = raw.to_ascii_lowercase();
    let mut tokens: Vec<String> = Vec::new();
    if let Some(pos) = low.find(':') {
        let scheme = &low[..pos];
        if !scheme.is_empty()
            && scheme.len() <= 32
            && !scheme.contains('/')
            && !scheme.contains('\\')
        {
            tokens.push(scheme.to_string());
        }
    }
    let base = std::path::Path::new(&low)
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| low.clone());
    tokens.push(base.clone());
    tokens.push(base.trim_end_matches(".exe").to_string());
    if low.contains(".cpl") {
        tokens.push("control".to_string());
    }
    cfg.deny_processes
        .iter()
        .find(|d| tokens.iter().any(|t| t == *d))
        .cloned()
}

/// no-negotiables: refuse automation of terminals / password managers / security settings.
pub fn check_target_allowed(cfg: &SafetyConfig, pid: u32, hwnd: isize) -> Result<(), String> {
    if cfg.full_mode {
        return Ok(());
    }
    if let Some(name) = process_image_name(pid) {
        let stem = name.trim_end_matches(".exe");
        for d in &cfg.deny_processes {
            if name == *d || stem == d.as_str() {
                return Err(format!(
                    "refused by safety policy: process '{}' is on the no-negotiable deny list (terminals/password managers/security settings cannot be automated)", name
                ));
            }
        }
    }
    let _ = hwnd;
    Ok(())
}

// ---------------- recording ----------------

pub fn record_append(
    name: &str,
    cmd: &str,
    args: &serde_json::Value,
    receipt: &Receipt,
    sig_after: Option<&str>,
) -> Result<()> {
    let dir = ensure_data_dir().join("recordings");
    let p = dir.join(format!("{}.jsonl", sanitize(name)));
    let rec = serde_json::json!({
        "ts": receipt.ts,
        "cmd": cmd,
        "args": args,
        "status": receipt.status,
        "input_mode": receipt.input_mode,
        "state_sig_after": sig_after,
    });
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(p)?;
    f.write_all(serde_json::to_vec(&rec)?.as_slice())?;
    f.write_all(b"\n")?;
    Ok(())
}

pub fn sanitize(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

pub fn state_fingerprint(hwnd: isize) -> Result<String> {
    let h = windows::Win32::Foundation::HWND(hwnd as *mut _);
    let sig = crate::uia::tree_signature(h)?;
    Ok(format!("{:x}", fnv1a(sig.as_bytes())))
}

/// Fingerprint used only by `--record`: bound it so a busy target cannot stall
/// the action receipt after the input already landed.
pub fn state_fingerprint_bounded(hwnd: isize, timeout: std::time::Duration) -> Result<String> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("cua-sig".into())
        .spawn(move || {
            let _ = tx.send(state_fingerprint(hwnd));
        })
        .map_err(|e| anyhow::anyhow!("spawn fingerprint thread: {e}"))?;
    match rx.recv_timeout(timeout) {
        Ok(r) => r,
        Err(_) => anyhow::bail!(
            "state fingerprint timed out after {} ms",
            timeout.as_millis()
        ),
    }
}

pub fn fnv1a(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in bytes {
        h ^= *b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

/// Content hash for scroll evidence: 16x16 block-averaged grayscale, so cursor
/// blink/anti-aliasing noise does not flip a frame but real movement does.
pub fn frame_fingerprint(shot: &crate::capture::Shot) -> String {
    if shot.width == 0 || shot.height == 0 {
        return "empty".into();
    }
    const GRID: u32 = 16;
    let mut cells = [0u64; (GRID * GRID) as usize];
    let mut counts = [0u64; (GRID * GRID) as usize];
    for y in 0..shot.height {
        let gy = (y * GRID / shot.height).min(GRID - 1);
        for x in 0..shot.width {
            let gx = (x * GRID / shot.width).min(GRID - 1);
            let idx = (gy * GRID + gx) as usize;
            let p = ((y * shot.width + x) * 4) as usize;
            if p + 2 < shot.rgba.len() {
                let l = (shot.rgba[p] as u64 * 299
                    + shot.rgba[p + 1] as u64 * 587
                    + shot.rgba[p + 2] as u64 * 114)
                    / 1000;
                cells[idx] += l;
                counts[idx] += 1;
            }
        }
    }
    let mut out = Vec::with_capacity(cells.len());
    for i in 0..cells.len() {
        out.push(if counts[i] == 0 {
            0
        } else {
            (cells[i] / counts[i]) as u8
        });
    }
    format!("{:016x}", fnv1a(&out))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_keeps_safe_names_and_replaces_the_rest() {
        assert_eq!(sanitize("rec-01_a"), "rec-01_a");
        assert_eq!(sanitize("a/b:c*?"), "a_b_c__");
        assert!(!sanitize("../../x").contains(".."));
    }

    #[test]
    fn receipt_exit_codes_are_stable() {
        let ok = Receipt::new("x").ok(serde_json::json!({}), "done");
        let refused = Receipt::new("x").refused(serde_json::json!({}), "no");
        let failed = Receipt::new("x").fail(serde_json::json!({}), "err");
        assert_eq!(ok.exit_code(), 0);
        assert_eq!(refused.exit_code(), 2);
        assert_eq!(failed.exit_code(), 1);
        assert!(!refused.dispatched);
        assert!(ok.dispatched);
        assert_eq!(ok.verification, "not_requested");
        assert_eq!(ok.evidence, "complete");
    }

    #[test]
    fn compact_drops_audit_and_empty_values_but_keeps_state() {
        let v = serde_json::json!({
            "schema": "cua-observation-v1",
            "sig": "tree-hash",
            "observation": "obs-1",
            "state_id": "s-1",
            "node_count": 2,
            "truncated": false,
            "errors": 0,
            "view": "control",
            "window": {"hwnd": 7, "title": "App"},
            "nodes": [
                {"i": 0, "type": "Window", "name": "", "disabled": false,
                 "offscreen": false, "value": null, "aid": ""},
                {"i": 1, "type": "Button", "name": "OK", "class": "ButtonClass", "aid": "ok", "ctl": false}
            ],
            "diff": null
        });
        let c = compact_json(&v);
        assert_eq!(c["schema"], "cua-observation-v1");
        assert_eq!(c["state_id"], "s-1");
        assert_eq!(c["node_count"], 2);
        assert_eq!(c["window"]["title"], "App");
        assert!(c["nodes"][1].get("class").is_none());
        assert_eq!(
            c["nodes"][0],
            serde_json::json!({
                "i": 0, "type": "Window"
            })
        );
        assert_eq!(
            c["nodes"][1],
            serde_json::json!({
                "i": 1, "type": "Button", "name": "OK", "aid": "ok", "ctl": false
            })
        );
        for gone in [
            "sig",
            "observation",
            "truncated",
            "errors",
            "diff",
        ] {
            assert!(c.get(gone).is_none(), "{gone} should be omitted");
        }

        // Browser tool results arrive as a JSON string in `detail`; expand it
        // so callers do not have to unescape a second payload.
        let nested = serde_json::json!({
            "cmd": "browser",
            "detail": "{\"tabs\":[{\"id\":1}],\"schema\":\"x\"}"
        });
        let n = compact_json(&nested);
        assert_eq!(n["detail"]["tabs"][0]["id"], 1);
        assert!(n["detail"].get("schema").is_none());
        assert_eq!(
            compact_json(&serde_json::json!({"detail": "plain text"}))["detail"],
            "plain text"
        );
    }

    #[test]
    fn compact_keeps_only_exceptional_receipt_audit_values() {
        let normal = serde_json::json!({
            "schema": "cua-action-receipt-v1",
            "cmd": "click",
            "status": "ok",
            "verification": "not_requested",
            "evidence": "complete",
            "safety_mode": "standard",
            "elapsed_ms": 12,
            "detail": "clicked"
        });
        let c = compact_json(&normal);
        assert_eq!(c["schema"], "cua-action-receipt-v1");
        assert_eq!(c["cmd"], "click");
        assert_eq!(c["status"], "ok");
        assert_eq!(c["detail"], "clicked");
        for gone in [
            "verification",
            "evidence",
            "safety_mode",
            "elapsed_ms",
        ] {
            assert!(c.get(gone).is_none(), "{gone} should be omitted");
        }

        let exceptional = serde_json::json!({
            "cmd": "click",
            "status": "ok",
            "verification": "failed",
            "evidence": "incomplete",
            "safety_mode": "full"
        });
        let c = compact_json(&exceptional);
        assert_eq!(c["verification"], "failed");
        assert_eq!(c["evidence"], "incomplete");
        assert_eq!(c["safety_mode"], "full");
    }
}

#[cfg(test)]
mod safety_tests {
    use super::*;

    #[test]
    fn full_mode_bypasses_the_application_deny_list() {
        let standard = SafetyConfig::default();
        assert_eq!(
            denied_token(&standard, "control.exe").as_deref(),
            Some("control")
        );
        assert_eq!(
            denied_token(&standard, "ms-settings:display").as_deref(),
            Some("ms-settings")
        );
        assert_eq!(denied_token(&standard, "rundll32.exe").as_deref(), None);

        let full = SafetyConfig {
            full_mode: true,
            ..SafetyConfig::default()
        };
        assert!(denied_token(&full, "control.exe").is_none());
        assert!(denied_token(&full, "ms-settings:display").is_none());
        assert!(denied_token(&full, "C:\\Windows\\System32\\cmd.exe").is_none());
    }

    #[test]
    fn partial_config_inherits_defaults() {
        let cfg: SafetyConfig = serde_json::from_str(r#"{"full_mode":true}"#).unwrap();
        assert!(cfg.full_mode);
        assert!(cfg.deny_processes.len() >= 10);
        assert!(cfg.require_shot_id_for_coords);
    }
}

#[cfg(test)]
mod obs_tests {
    use super::*;

    #[test]
    fn observation_pruning_keeps_the_newest_files() {
        let dir = std::env::temp_dir().join(format!(
            "cua-obs-prune-{}-{}",
            std::process::id(),
            now_iso().replace([':', '.', '-', 'T', 'Z'], "")
        ));
        let _ = std::fs::create_dir_all(&dir);
        for i in 0..5 {
            std::fs::write(dir.join(format!("obs-{i}.json")), b"{}").unwrap();
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        prune_observations_in(&dir, 2);
        let left = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .count();
        assert_eq!(left, 2);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// Scrub diagnostic strings only. Never rewrite live command arguments,
/// credential storage, image bytes or input destined for an application.
pub(crate) fn scrub_diagnostic(text: &str) -> std::borrow::Cow<'_, str> {
    use std::sync::LazyLock;
    static SECRET: LazyLock<regex::Regex> = LazyLock::new(|| regex::Regex::new(
        r#"(?ix)
        (?P<label>
            \bBearer\s+
            |[?&;](?:key|api[_-]?key|access[_-]?token|token|secret|password)=
            |\b(?:x-(?:goog-)?api-key|api[_-]?key|access[_-]?token|password|client_secret)["']?\s*[:=]\s*["']?
            |\bauthorization["']?\s*[:=]\s*["']?(?:(?:bearer|basic|token|apikey|oauth)\s+)?
        )[^\s"',;&}<>]+
        |\b(?:sk-[a-z0-9_-]{8,}|AIza[a-z0-9_-]{30,}|eyJ[a-z0-9_-]{8,}\.[a-z0-9_-]{4,}\.[a-z0-9_-]{4,})
        "#).expect("diagnostic redaction pattern"));
    SECRET.replace_all(text, "$label[redacted]")
}

pub(crate) fn redact_diagnostics(value: &mut serde_json::Value, literals: &[String]) {
    use serde_json::Value;
    match value {
        Value::String(s) => {
            for needle in literals.iter().filter(|needle| !needle.is_empty()) {
                if s.contains(needle) {
                    *s = s.replace(needle, "[redacted]");
                }
            }
            if let std::borrow::Cow::Owned(clean) = scrub_diagnostic(s) {
                *s = clean;
            }
        }
        Value::Array(items) => {
            for item in items { redact_diagnostics(item, literals); }
        }
        Value::Object(map) => {
            for (key, item) in map {
                if item.is_string() && matches!(key.to_ascii_lowercase().as_str(),
                    "authorization" | "x-api-key" | "api_key" | "apikey" | "access_token"
                    | "refresh_token" | "password" | "client_secret") {
                    *item = Value::String("[redacted]".into());
                } else {
                    redact_diagnostics(item, literals);
                }
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod diagnostic_tests {
    use super::*;

    #[test]
    fn diagnostic_redaction_retains_structure_and_status() {
        let mut v = serde_json::json!({
            "detail": "HTTP 403 https://local/?key=test_value&mode=ok",
            "nested": [{"API_KEY": "a b c"}, "Authorization: Bearer test.token", "sk-example_012345"],
            "literal": "a\"b\\c",
            "status": "failed",
            "password": false
        });
        redact_diagnostics(&mut v, &["a\"b\\c".into()]);
        assert_eq!(v["detail"], "HTTP 403 https://local/?key=[redacted]&mode=ok");
        assert_eq!(v["nested"][0]["API_KEY"], "[redacted]");
        assert_eq!(v["nested"][1], "Authorization: Bearer [redacted]");
        assert_eq!(v["nested"][2], "[redacted]");
        assert_eq!(v["literal"], "[redacted]");
        assert_eq!(v["status"], "failed");
        assert_eq!(v["password"], false);
        assert_eq!(scrub_diagnostic("Basic settings"), "Basic settings");
        assert_eq!(scrub_diagnostic("Authorization: Basic ZGVtbw=="), "Authorization: Basic [redacted]");
    }
}
