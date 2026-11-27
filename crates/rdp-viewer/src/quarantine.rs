//! Startup quarantine for child sessions.
//!
//! Windows has no per-session startup switch. The child session logs on as the
//! same user, so the console user's Run lists would replay every startup app
//! inside it. The viewer therefore snapshots the Run/RunOnce values, removes
//! them, and puts them back as soon as the child agent is ready (plus a short
//! grace period for the logon shell). Current-user logon tasks are disabled for
//! the same window.
//!
//! The Explorer "DisableCurrentUserRun" policies would do this too, but that
//! policy key is admin-only: only SYSTEM/Administrators can write to
//! `HKCU\...\Policies\Explorer`, so a non-elevated viewer cannot use it. The
//! Run keys themselves are user-writable, which is why the values are moved.
//!
//! A watchdog copy of the viewer restores the backup if the viewer dies while
//! the quarantine is active; the backup file is the source of truth, so a
//! leftover file is also cleaned up on the next start.

use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use anyhow::{Context, Result};
use serde_json::{json, Value};
use windows::core::PCWSTR;
use windows::Win32::System::Registry::{
    RegCloseKey, RegDeleteValueW, RegEnumValueW, RegOpenKeyExW, RegSetValueExW, HKEY,
    HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_EXPAND_SZ, REG_SAM_FLAGS,
    REG_SZ,
};

const BACKUP_NAME: &str = "startup-quarantine.json";
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// The four Run lists Explorer replays at logon. HKLM needs admin: reads work,
/// writes may not, and anything that cannot be removed is simply left alone
/// (the console user's own lists are the ones that matter here).
const RUN_KEYS: [(&str, bool); 4] = [
    (r"Software\Microsoft\Windows\CurrentVersion\Run", false),
    (r"Software\Microsoft\Windows\CurrentVersion\RunOnce", false),
    (r"Software\Microsoft\Windows\CurrentVersion\Run", true),
    (r"Software\Microsoft\Windows\CurrentVersion\RunOnce", true),
];

fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Runs a short console helper without flashing a window.
fn hidden(command: &str, args: &[&str]) -> std::io::Result<std::process::Output> {
    Command::new(command)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .output()
}

fn hive(machine: bool) -> HKEY {
    if machine { HKEY_LOCAL_MACHINE } else { HKEY_CURRENT_USER }
}

fn open_key(machine: bool, path: &str, access: REG_SAM_FLAGS) -> Option<HKEY> {
    let wide_path = wide(path);
    let mut key = HKEY::default();
    let result = unsafe {
        RegOpenKeyExW(
            hive(machine),
            PCWSTR(wide_path.as_ptr()),
            0,
            access,
            &mut key,
        )
    };
    if result.is_err() {
        return None;
    }
    Some(key)
}

#[derive(Clone, Debug)]
struct RunEntry {
    machine: bool,
    key: String,
    name: String,
    expand: bool,
    value: String,
}

fn read_run_entries() -> Vec<RunEntry> {
    let mut entries = Vec::new();
    for (path, machine) in RUN_KEYS {
        let Some(key) = open_key(machine, path, KEY_QUERY_VALUE) else { continue };
        let mut index = 0u32;
        loop {
            let mut name = [0u16; 512];
            let mut name_len = name.len() as u32;
            let mut kind_raw = 0u32;
            let mut data = [0u8; 4096];
            let mut data_len = data.len() as u32;
            let result = unsafe {
                RegEnumValueW(
                    key,
                    index,
                    windows::core::PWSTR::from_raw(name.as_mut_ptr()),
                    &mut name_len,
                    None,
                    Some(&mut kind_raw),
                    Some(data.as_mut_ptr()),
                    Some(&mut data_len),
                )
            };
            if result.is_err() {
                break;
            }
            index += 1;
            if kind_raw != REG_SZ.0 && kind_raw != REG_EXPAND_SZ.0 {
                continue;
            }
            let value = String::from_utf16_lossy(&name[..name_len as usize]);
            let bytes = &data[..data_len as usize];
            let wide_value: Vec<u16> = bytes
                .chunks_exact(2)
                .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
                .collect();
            let text = String::from_utf16_lossy(
                wide_value.split(|unit| *unit == 0).next().unwrap_or(&[]),
            );
            entries.push(RunEntry {
                machine,
                key: path.to_owned(),
                name: value,
                expand: kind_raw == REG_EXPAND_SZ.0,
                value: text,
            });
        }
        let _ = unsafe { RegCloseKey(key) };
    }
    entries
}

fn delete_run_entry(entry: &RunEntry) {
    let Some(key) = open_key(entry.machine, &entry.key, KEY_SET_VALUE) else { return };
    let wide_name = wide(&entry.name);
    let _ = unsafe { RegDeleteValueW(key, PCWSTR(wide_name.as_ptr())) };
    let _ = unsafe { RegCloseKey(key) };
}

fn restore_run_entry(entry: &RunEntry) {
    let Some(key) = open_key(entry.machine, &entry.key, KEY_SET_VALUE) else { return };
    let wide_name = wide(&entry.name);
    let mut data: Vec<u16> = entry.value.encode_utf16().collect();
    data.push(0);
    let bytes = data
        .iter()
        .flat_map(|unit| unit.to_le_bytes())
        .collect::<Vec<u8>>();
    let kind = if entry.expand { REG_EXPAND_SZ } else { REG_SZ };
    let _ = unsafe {
        RegSetValueExW(
            key,
            PCWSTR(wide_name.as_ptr()),
            0,
            kind,
            Some(&bytes),
        )
    };
    let _ = unsafe { RegCloseKey(key) };
}

fn entry_json(entry: &RunEntry) -> Value {
    json!({
        "machine": entry.machine,
        "key": entry.key,
        "name": entry.name,
        "expand": entry.expand,
        "value": entry.value,
    })
}

fn entry_from_json(value: &Value) -> Option<RunEntry> {
    Some(RunEntry {
        machine: value.get("machine")?.as_bool()?,
        key: value.get("key")?.as_str()?.to_owned(),
        name: value.get("name")?.as_str()?.to_owned(),
        expand: value.get("expand").and_then(Value::as_bool).unwrap_or(false),
        value: value.get("value")?.as_str()?.to_owned(),
    })
}

struct Identity {
    name: String,
    sid: String,
}

fn identity() -> Identity {
    let name = hidden("whoami", &[])
        .ok()
        .map(|output| String::from_utf8_lossy(&output.stdout).into_owned())
        .map(|text| text.trim().to_owned())
        .unwrap_or_default();
    // `whoami /user` ends with `user  SID`; the last line is the account and
    // splitting on whitespace keeps this independent of the OS language.
    let user_output = hidden("whoami", &["/user"]).ok();
    let sid = user_output
        .map(|output| String::from_utf8_lossy(&output.stdout).into_owned())
        .and_then(|text| {
            // Trailing blank lines are common, so skip empties before taking
            // the account line.
            text.lines()
                .filter(|line| !line.trim().is_empty())
                .last()
                .and_then(|line| line.split_whitespace().last())
                .map(|sid| sid.trim().to_owned())
        })
        .unwrap_or_default();
    Identity { name, sid }
}

fn is_current_user(user_id: &str, identity: &Identity) -> bool {
    let user_id = user_id.trim();
    if user_id.is_empty() {
        return false;
    }
    if !identity.sid.is_empty() && user_id.eq_ignore_ascii_case(&identity.sid) {
        return true;
    }
    if !identity.name.is_empty() && user_id.eq_ignore_ascii_case(&identity.name) {
        return true;
    }
    if let Some((_, user)) = identity.name.split_once('\\') {
        if !user.is_empty()
            && user_id
                .to_ascii_lowercase()
                .ends_with(&format!("\\{}", user.to_ascii_lowercase()))
        {
            return true;
        }
    }
    false
}

fn xml_field(block: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = block.find(&open)? + open.len();
    let end = block[start..].find(&close)? + start;
    Some(block[start..end].trim().to_owned())
}

/// Logon-triggered tasks of the current user that are currently enabled.
/// Microsoft's own tasks are left alone: disabling those breaks the shell.
fn find_logon_tasks() -> Vec<String> {
    let Ok(output) = hidden("schtasks", &["/query", "/xml", "ONE"]) else {
        return Vec::new();
    };
    let text = String::from_utf8_lossy(&output.stdout);
    let identity = identity();
    tracing::info!(bytes = text.len(), user = %identity.name, sid = %identity.sid, "startup quarantine: scanning logon tasks");
    let mut tasks = Vec::new();
    let mut rest = text.as_ref();
    while let Some(start) = rest.find("<Task ") {
        let tail = &rest[start..];
        let end = tail.find("</Task>").map(|index| index + 7).unwrap_or(tail.len());
        let block = &tail[..end];
        rest = &tail[end..];
        let Some(path) = xml_field(block, "URI") else { continue };
        if path.to_ascii_lowercase().starts_with("\\microsoft\\") {
            continue;
        }
        if !block.contains("<LogonTrigger") {
            continue;
        }
        let user = xml_field(block, "UserId").unwrap_or_default();
        if !is_current_user(&user, &identity) {
            continue;
        }
        let disabled = xml_field(block, "Settings")
            .map(|settings| settings.contains("<Enabled>false</Enabled>"))
            .unwrap_or(false);
        if disabled {
            continue;
        }
        tasks.push(path);
    }
    tracing::info!(tasks = tasks.len(), "startup quarantine: logon tasks matched");
    tasks
}

fn set_tasks_enabled(tasks: &[String], enabled: bool) {
    for task in tasks {
        // schtasks wants the path without the leading separator.
        let name = task.strip_prefix('\\').unwrap_or(task);
        let verb = if enabled { "/enable" } else { "/disable" };
        let _ = hidden("schtasks", &["/change", "/tn", name, verb]);
    }
}

pub struct StartupQuarantine {
    data_dir: PathBuf,
    active: bool,
}

impl StartupQuarantine {
    pub fn new(data_dir: PathBuf) -> Self {
        Self { data_dir, active: false }
    }

    pub fn active(&self) -> bool {
        self.active
    }

    fn backup_path(&self) -> PathBuf {
        self.data_dir.join(BACKUP_NAME)
    }

    pub fn activate(&mut self) -> Result<()> {
        if self.active {
            return Ok(());
        }
        let _ = std::fs::create_dir_all(&self.data_dir);
        let entries = read_run_entries();
        let tasks = find_logon_tasks();
        let backup = json!({
            "schema": "cua-startup-quarantine-v1",
            "run": entries.iter().map(entry_json).collect::<Vec<_>>(),
            "tasks": tasks,
        });
        std::fs::write(self.backup_path(), serde_json::to_vec(&backup)?)
            .context("cannot write startup-quarantine backup")?;
        tracing::info!(runs = entries.len(), tasks = tasks.len(), "startup quarantine applied");
        start_watchdog(&self.data_dir);
        for entry in &entries {
            delete_run_entry(entry);
        }
        set_tasks_enabled(&tasks, false);
        self.active = true;
        Ok(())
    }

    pub fn restore(&mut self) {
        restore_stale(&self.data_dir);
        self.active = false;
    }
}

fn start_watchdog(data_dir: &Path) {
    let Ok(exe) = std::env::current_exe() else { return };
    let _ = Command::new(exe)
        .arg("--restore-startup")
        .arg("--data-dir")
        .arg(data_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn();
}

/// Restores whatever the backup file describes and deletes it. Safe to call
/// when no backup exists, so a crashed viewer is repaired on the next start.
pub fn restore_stale(data_dir: &Path) {
    let path = data_dir.join(BACKUP_NAME);
    let Ok(text) = std::fs::read(&path) else { return };
    let backup = serde_json::from_slice::<Value>(&text).unwrap_or(Value::Null);
    if let Some(entries) = backup.get("run").and_then(Value::as_array) {
        for entry in entries.iter().filter_map(entry_from_json) {
            restore_run_entry(&entry);
        }
    }
    if let Some(tasks) = backup.get("tasks").and_then(Value::as_array) {
        let tasks: Vec<String> = tasks
            .iter()
            .filter_map(|value| value.as_str().map(str::to_owned))
            .collect();
        set_tasks_enabled(&tasks, true);
    }
    // Legacy backup written by the ActiveX host: task objects plus the
    // admin-only Explorer policies. Re-enable the tasks and try to clear the
    // policies (this only succeeds when elevated, which is how they were set).
    if let Some(tasks) = backup.get("Tasks").and_then(Value::as_array) {
        let tasks: Vec<String> = tasks
            .iter()
            .filter_map(|value| value.get("Path").and_then(Value::as_str).map(str::to_owned))
            .collect();
        set_tasks_enabled(&tasks, true);
    }
    if backup.get("Policies").is_some() {
        clear_legacy_policies();
    }
    let _ = std::fs::remove_file(&path);
}

/// Watchdog entry point: wait for the viewer to either restore the backup
/// itself (file disappears) or die (backup lingers), then restore.
pub fn restore_after_delay(data_dir: &Path, seconds: u64) {
    let path = data_dir.join(BACKUP_NAME);
    for _ in 0..seconds {
        if !path.exists() {
            return;
        }
        std::thread::sleep(Duration::from_secs(1));
    }
    restore_stale(data_dir);
}

/// One-off repair for a quarantine left behind by an older build that used the
/// admin-only Explorer policies. Those values never had a user-editable
/// original, so "absent" (the Explorer default) is the right restoration.
pub fn clear_legacy_policies() {
    const POLICY_PATH: &str = r"Software\Microsoft\Windows\CurrentVersion\Policies\Explorer";
    const NAMES: [&str; 4] = [
        "DisableCurrentUserRun",
        "DisableCurrentUserRunOnce",
        "DisableLocalMachineRun",
        "DisableLocalMachineRunOnce",
    ];
    let Some(key) = open_key(false, POLICY_PATH, KEY_SET_VALUE) else { return };
    for name in NAMES {
        let wide_name = wide(name);
        let _ = unsafe { RegDeleteValueW(key, PCWSTR(wide_name.as_ptr())) };
    }
    let _ = unsafe { RegCloseKey(key) };
}
