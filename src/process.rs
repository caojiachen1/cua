// process.rs — read-only process inventory plus an explicitly confirmed kill.
//
// There is no implicit "kill by name" path. A kill needs --confirm and a pid;
// system-critical names, the current process, the resident executor, the python
// host and the browser daemon are refused before TerminateProcess.
use anyhow::{bail, Result};
use serde::Serialize;
use serde_json::json;
use windows::Win32::Foundation::{CloseHandle, STILL_ACTIVE};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
    TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Threading::{
    GetExitCodeProcess, OpenProcess, TerminateProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    PROCESS_TERMINATE,
};

#[derive(Debug, Clone, Serialize)]
pub struct ProcessInfo {
    pub pid: u32,
    pub ppid: u32,
    pub name: String,
    pub exe_path: String,
    pub threads: u32,
}

const PROTECTED_NAMES: &[&str] = &[
    "system",
    "idle",
    "registry",
    "smss.exe",
    "csrss.exe",
    "wininit.exe",
    "winlogon.exe",
    "services.exe",
    "lsass.exe",
    "lsm.exe",
    "svchost.exe",
    "dwm.exe",
    "explorer.exe",
];

pub fn list(filter: Option<&str>) -> Vec<ProcessInfo> {
    let mut out = Vec::new();
    let needle = filter.map(str::to_ascii_lowercase);
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return out;
        };
        let mut e = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        if Process32FirstW(snap, &mut e).is_ok() {
            loop {
                let len = e.szExeFile.iter().position(|c| *c == 0).unwrap_or(0);
                let name = String::from_utf16_lossy(&e.szExeFile[..len]);
                let info = ProcessInfo {
                    pid: e.th32ProcessID,
                    ppid: e.th32ParentProcessID,
                    name: name.clone(),
                    exe_path: crate::win::process_image_path(e.th32ProcessID),
                    threads: e.cntThreads,
                };
                let keep = needle
                    .as_ref()
                    .map(|n| {
                        name.to_ascii_lowercase().contains(n)
                            || info.exe_path.to_ascii_lowercase().contains(n)
                    })
                    .unwrap_or(true);
                if keep {
                    out.push(info);
                }
                if Process32NextW(snap, &mut e).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snap);
    }
    out.sort_by(|a, b| a.pid.cmp(&b.pid));
    out
}

/// One entry from a snapshot scan, without the per-process image-path query
/// `list` performs. Used once at MCP startup to find the client host.
pub fn entry(pid: u32) -> Option<(u32, String)> {
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0).ok()?;
        let mut e = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut found = None;
        if Process32FirstW(snap, &mut e).is_ok() {
            loop {
                if e.th32ProcessID == pid {
                    let len = e.szExeFile.iter().position(|c| *c == 0).unwrap_or(0);
                    found = Some((
                        e.th32ParentProcessID,
                        String::from_utf16_lossy(&e.szExeFile[..len]),
                    ));
                    break;
                }
                if Process32NextW(snap, &mut e).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snap);
        found
    }
}

/// Best-effort termination of a process and all descendants. Used when a
/// batch tool call exceeds its deadline: killing only the batch shell would
/// leave the current step CLI running (and possibly still delivering input).
pub fn terminate_tree(root: u32) {
    if root == 0 || root == std::process::id() {
        return;
    }
    let mut children: std::collections::HashMap<u32, Vec<u32>> =
        std::collections::HashMap::new();
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return;
        };
        let mut e = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        if Process32FirstW(snap, &mut e).is_ok() {
            loop {
                if e.th32ProcessID > 4 && e.th32ParentProcessID > 4 {
                    children
                        .entry(e.th32ParentProcessID)
                        .or_default()
                        .push(e.th32ProcessID);
                }
                if Process32NextW(snap, &mut e).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snap);
    }
    let mut stack = vec![root];
    let mut victims = Vec::new();
    while let Some(pid) = stack.pop() {
        if let Some(kids) = children.get(&pid) {
            for kid in kids {
                if *kid != std::process::id() {
                    victims.push(*kid);
                    stack.push(*kid);
                }
            }
        }
    }
    for pid in victims.into_iter().rev() {
        unsafe {
            if let Ok(h) = OpenProcess(PROCESS_TERMINATE, false, pid) {
                let _ = TerminateProcess(h, 1);
                let _ = CloseHandle(h);
            }
        }
    }
}

fn protected_pids() -> Vec<u32> {
    let mut pids = vec![std::process::id()];
    for name in ["cli-host.json", "host.json", "browser-daemon.json"] {
        let path = crate::util::data_dir().join(name);
        if let Ok(raw) = std::fs::read(path) {
            if let Ok(v) = serde_json::from_slice::<serde_json::Value>(&raw) {
                if let Some(pid) = v["pid"].as_u64() {
                    pids.push(pid as u32);
                }
            }
        }
    }
    pids
}

fn is_alive(pid: u32) -> bool {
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

pub fn kill(pid: u32, confirm: bool) -> Result<serde_json::Value> {
    if !confirm {
        bail!("kill requires --confirm (pid {pid})");
    }
    if pid == 0 || pid == 4 {
        bail!("refusing to kill system pid {pid}");
    }
    let known = list(None).into_iter().find(|p| p.pid == pid);
    let Some(proc_info) = known else {
        bail!("pid {pid} is not running");
    };
    let name = proc_info.name.to_ascii_lowercase();
    if PROTECTED_NAMES.contains(&name.as_str()) {
        bail!("refusing to kill protected process '{}' (pid {pid})", proc_info.name);
    }
    if protected_pids().contains(&pid) {
        bail!("refusing to kill a cua-owned service process (pid {pid})");
    }
    if !is_alive(pid) {
        bail!("pid {pid} is not running");
    }
    unsafe {
        let handle = OpenProcess(PROCESS_TERMINATE, false, pid)
            .map_err(|e| anyhow::anyhow!("cannot open pid {pid}: {e}"))?;
        let result = TerminateProcess(handle, 1);
        let _ = CloseHandle(handle);
        result.map_err(|e| anyhow::anyhow!("TerminateProcess {pid} failed: {e}"))?;
    }
    Ok(json!({
        "schema": "cua-process-kill-v1",
        "ok": true,
        "pid": pid,
        "name": proc_info.name,
        "exe_path": proc_info.exe_path,
        "confirmed": true,
    }))
}
