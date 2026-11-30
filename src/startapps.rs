// startapps.rs — enumerate Start-menu apps (Get-StartApps) and activate packaged
// apps by AUMID through IApplicationActivationManager. Enumerating the shell's
// AppsFolder natively requires a COM shell-folder walk per query; the shell's own
// Get-StartApps view is the same list Windows shows and stays authoritative.
use anyhow::{anyhow, bail, Result};
use serde_json::{json, Value};
use std::os::windows::process::CommandExt;
use std::process::Command;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub fn list() -> Result<Vec<Value>> {
    let script = "[Console]::OutputEncoding=[Text.Encoding]::UTF8; \
                  Get-StartApps | Select-Object Name,AppID | ConvertTo-Json -Compress";
    let out = Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| anyhow!("cannot run Get-StartApps: {e}"))?;
    if !out.status.success() {
        bail!(
            "Get-StartApps failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let text = text.trim();
    if text.is_empty() || text == "null" {
        return Ok(Vec::new());
    }
    let parsed: Value = serde_json::from_str(text)
        .map_err(|e| anyhow!("Get-StartApps returned invalid JSON: {e}"))?;
    let items = match parsed {
        Value::Array(a) => a,
        obj @ Value::Object(_) => vec![obj],
        _ => bail!("unexpected Get-StartApps output"),
    };
    let mut apps = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for item in items {
        let name = item.get("Name").and_then(Value::as_str).unwrap_or("").trim();
        let aumid = item.get("AppID").and_then(Value::as_str).unwrap_or("").trim();
        if aumid.is_empty() || !seen.insert(aumid.to_ascii_lowercase()) {
            continue;
        }
        apps.push(json!({
            "name": name,
            "aumid": aumid,
            // Only packaged apps can be activated by AUMID; desktop Start-menu
            // entries expose a shell parsing path in the same AppID field.
            "kind": if aumid.contains('!') { "packaged" } else { "desktop" },
        }));
    }
    apps.sort_by(|a, b| {
        a["name"]
            .as_str()
            .unwrap_or("")
            .to_lowercase()
            .cmp(&b["name"].as_str().unwrap_or("").to_lowercase())
    });
    Ok(apps)
}

/// Resolve a user-supplied app name or AUMID. Returns one app or the ambiguity
/// list; never guesses between two matches.
pub fn resolve(query: &str) -> Result<Value> {
    let q = query.trim();
    if q.is_empty() {
        bail!("--aumid needs a name or AUMID");
    }
    let apps = list()?;
    if let Some(hit) = apps
        .iter()
        .find(|a| a["aumid"].as_str().map(|s| s.eq_ignore_ascii_case(q)).unwrap_or(false))
    {
        return Ok(json!({"match": hit, "candidates": []}));
    }
    let exact: Vec<&Value> = apps
        .iter()
        .filter(|a| a["name"].as_str().map(|s| s.eq_ignore_ascii_case(q)).unwrap_or(false))
        .collect();
    if exact.len() == 1 {
        return Ok(json!({"match": exact[0], "candidates": []}));
    }
    if exact.len() > 1 {
        return Ok(json!({"match": null, "candidates": exact}));
    }
    let partial: Vec<&Value> = apps
        .iter()
        .filter(|a| {
            a["name"]
                .as_str()
                .map(|s| s.to_lowercase().contains(&q.to_lowercase()))
                .unwrap_or(false)
        })
        .collect();
    match partial.len() {
        1 => Ok(json!({"match": partial[0], "candidates": []})),
        _ => Ok(json!({"match": null, "candidates": partial})),
    }
}

pub fn activate(aumid: &str, arguments: Option<&str>) -> Result<u32> {
    use windows::core::{GUID, PCWSTR};
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_LOCAL_SERVER,
        COINIT_APARTMENTTHREADED,
    };
    use windows::Win32::UI::Shell::{IApplicationActivationManager, ACTIVATEOPTIONS};
    const CLSID_APPLICATION_ACTIVATION_MANAGER: GUID =
        GUID::from_u128(0x45ba127d_10a8_46ea_8ab7_56ea9078943c);
    let wide = |s: &str| -> Vec<u16> { s.encode_utf16().chain(std::iter::once(0)).collect() };
    let app = wide(aumid);
    let args = wide(arguments.unwrap_or(""));
    unsafe {
        let initialized = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
        let manager = CoCreateInstance::<_, IApplicationActivationManager>(
            &CLSID_APPLICATION_ACTIVATION_MANAGER,
            None,
            CLSCTX_LOCAL_SERVER,
        );
        let result = match manager {
            Ok(m) => m
                .ActivateApplication(PCWSTR(app.as_ptr()), PCWSTR(args.as_ptr()), ACTIVATEOPTIONS(0))
                .map_err(|e| anyhow!("ActivateApplication failed: {e}")),
            Err(e) => Err(anyhow!("IApplicationActivationManager unavailable: {e}")),
        };
        if initialized {
            CoUninitialize();
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_query_is_rejected() {
        assert!(resolve("  ").is_err());
    }
}
