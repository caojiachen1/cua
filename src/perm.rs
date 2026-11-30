// perm.rs — why an action was blocked: integrity level, elevation and UIAccess
// for the target process, the foreground process and cua itself. Windows refuses
// cross-integrity UIA and synthetic input silently, so a failure receipt gets a
// permission_context instead of a vague "element not found".
use serde_json::{json, Value};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Security::{
    GetSidSubAuthority, GetSidSubAuthorityCount, GetTokenInformation, TokenElevation,
    TokenIntegrityLevel, TokenUIAccess, TOKEN_ELEVATION, TOKEN_MANDATORY_LABEL, TOKEN_QUERY,
};
use windows::Win32::System::Threading::{
    OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
};

fn integrity_name(rid: u32) -> &'static str {
    match rid {
        0x0000 => "untrusted",
        0x1000 => "low",
        0x2000 => "medium",
        0x2100 => "medium-plus",
        0x3000 => "high",
        0x4000 => "system",
        0x5000 => "protected",
        _ => "unknown",
    }
}

/// One process's permission facts. `elevated`/`ui_access` stay null when the
/// token could not be opened, so callers can tell "no" from "unknown".
pub fn process(pid: u32) -> Value {
    if pid == 0 {
        return json!({
            "pid": 0,
            "process": "",
            "integrity": "unknown",
            "elevated": Value::Null,
            "ui_access": Value::Null,
            "error": "no_target_process",
        });
    }
    let name = crate::win::process_name(pid).unwrap_or_default();
    unsafe {
        let proc = match OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) {
            Ok(h) => h,
            Err(e) => {
                return json!({
                    "pid": pid,
                    "process": name,
                    "integrity": "unknown",
                    "elevated": Value::Null,
                    "ui_access": Value::Null,
                    "error": "open_process_denied",
                    "win32": e.code().0,
                });
            }
        };
        let mut token = HANDLE::default();
        if OpenProcessToken(proc, TOKEN_QUERY, &mut token).is_err() {
            let _ = CloseHandle(proc);
            return json!({
                "pid": pid,
                "process": name,
                "integrity": "unknown",
                "elevated": Value::Null,
                "ui_access": Value::Null,
                "error": "open_token_denied",
            });
        }

        let mut integrity = "unknown".to_string();
        let mut buf = [0u8; 256];
        let mut ret = 0u32;
        if GetTokenInformation(
            token,
            TokenIntegrityLevel,
            Some(buf.as_mut_ptr() as *mut _),
            buf.len() as u32,
            &mut ret,
        )
        .is_ok()
        {
            let label = &*(buf.as_ptr() as *const TOKEN_MANDATORY_LABEL);
            if !label.Label.Sid.0.is_null() {
                let count = *GetSidSubAuthorityCount(label.Label.Sid);
                if count > 0 {
                    let rid = *GetSidSubAuthority(label.Label.Sid, (count - 1) as u32);
                    integrity = integrity_name(rid).to_string();
                }
            }
        }

        let mut elevated: Value = Value::Null;
        let mut elev = TOKEN_ELEVATION::default();
        let mut ret = 0u32;
        if GetTokenInformation(
            token,
            TokenElevation,
            Some(&mut elev as *mut _ as *mut _),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut ret,
        )
        .is_ok()
        {
            elevated = json!(elev.TokenIsElevated != 0);
        }

        let mut ui_access: Value = Value::Null;
        let mut uia = 0u32;
        let mut ret = 0u32;
        if GetTokenInformation(
            token,
            TokenUIAccess,
            Some(&mut uia as *mut _ as *mut _),
            std::mem::size_of::<u32>() as u32,
            &mut ret,
        )
        .is_ok()
        {
            ui_access = json!(uia != 0);
        }

        let _ = CloseHandle(token);
        let _ = CloseHandle(proc);
        json!({
            "pid": pid,
            "process": name,
            "integrity": integrity,
            "elevated": elevated,
            "ui_access": ui_access,
        })
    }
}

fn level_rank(v: &Value) -> Option<u8> {
    match v.get("integrity").and_then(Value::as_str)? {
        "untrusted" => Some(0),
        "low" => Some(1),
        "medium" => Some(2),
        "medium-plus" => Some(3),
        "high" => Some(4),
        "system" => Some(5),
        "protected" => Some(6),
        _ => None,
    }
}

/// UIPI blocks window messages and synthetic input from a lower integrity
/// level; UIA is blocked the same way. Returns the machine-readable reason.
pub fn blocked_reason(target: &Value, me: &Value) -> Option<&'static str> {
    if target.get("error").and_then(Value::as_str) == Some("open_process_denied") {
        return Some("target_process_denied");
    }
    let me_elevated = me.get("elevated").and_then(Value::as_bool).unwrap_or(false);
    let target_elevated = target.get("elevated").and_then(Value::as_bool);
    if target_elevated == Some(true) && !me_elevated {
        return Some("target_elevated_cua_not");
    }
    if let (Some(t), Some(m)) = (level_rank(target), level_rank(me)) {
        if t > m {
            return Some("target_integrity_higher");
        }
    }
    None
}

pub fn advice(reason: &str) -> &'static str {
    match reason {
        "target_elevated_cua_not" | "target_integrity_higher" => {
            "restart the resident executor elevated: `cua daemon elevate` (UAC must be confirmed on the desktop), \
             or run the action against a non-elevated window"
        }
        "target_process_denied" => {
            "the target process denies even query access (elevated or protected); use `cua perm --pid <pid>` \
             after elevating, or operate the app through its own automation/CLI"
        }
        _ => "permissions look sufficient; the target may not expose this control to UIA",
    }
}

/// Full picture for a target PID: target, foreground (when different) and self.
pub fn context(pid: u32) -> Value {
    context_with_self(pid, std::process::id())
}

/// Same, but report a different process as "self". A one-shot CLI can run
/// beside a resident executor, and the executor's integrity is what decides
/// whether UIA/input will be blocked.
pub fn context_with_self(pid: u32, self_pid: u32) -> Value {
    let target = process(pid);
    let self_info = process(self_pid);
    let fg_hwnd = crate::win::foreground_hwnd();
    let fg_pid = crate::win::snapshot_window(fg_hwnd).map(|w| w.pid).unwrap_or(0);
    let foreground = if fg_pid != 0 && fg_pid != pid {
        Some(process(fg_pid))
    } else {
        None
    };
    let reason = blocked_reason(&target, &self_info);
    let mut v = json!({
        "target": target,
        "self": self_info,
        "self_pid": self_pid,
        "diagnosis": reason.unwrap_or("ok"),
        "advice": advice(reason.unwrap_or("ok")),
    });
    if let Some(f) = foreground {
        v["foreground"] = f;
    }
    v
}

/// Build the context from a receipt's target JSON without failing the receipt.
pub fn context_for_target(target: &Value) -> Option<Value> {
    let pid = target.get("pid").and_then(Value::as_u64)? as u32;
    if pid == 0 {
        return None;
    }
    Some(context(pid))
}

/// Self facts for `cua check`/`doctor` without opening our own process twice.
pub fn self_info() -> Value {
    process(std::process::id())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn integrity_ranking_detects_lower_executor() {
        let target = json!({"integrity":"high","elevated":true});
        let me = json!({"integrity":"medium","elevated":false});
        assert_eq!(blocked_reason(&target, &me), Some("target_elevated_cua_not"));

        let target = json!({"integrity":"high","elevated":false});
        let me = json!({"integrity":"medium","elevated":false});
        assert_eq!(blocked_reason(&target, &me), Some("target_integrity_higher"));

        let target = json!({"integrity":"medium","elevated":false});
        let me = json!({"integrity":"medium","elevated":false});
        assert_eq!(blocked_reason(&target, &me), None);
    }

    #[test]
    fn denied_target_is_reported_first() {
        let target = json!({"error":"open_process_denied"});
        let me = json!({"integrity":"medium","elevated":false});
        assert_eq!(blocked_reason(&target, &me), Some("target_process_denied"));
    }
}
