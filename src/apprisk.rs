// apprisk.rs — detect known single-instance desktop apps before launch.
//
// This is a warning gate, not a process manager: it never kills or reuses an
// app. A caller must explicitly pass --ack-existing to proceed, because a
// second launch often just raises the existing window while the agent assumes
// it owns a fresh instance.
use serde::Serialize;
use std::path::Path;

#[derive(Debug, Clone, Serialize)]
pub(crate) struct Risk {
    pub app: &'static str,
    pub process: String,
    pub pid: u32,
    pub hwnd: isize,
    pub title: String,
}

fn known(process: &str) -> Option<&'static str> {
    let name = Path::new(process)
        .file_name()
        .map(|s| s.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_else(|| process.to_ascii_lowercase());
    match name.as_str() {
        "wechat.exe" | "weixin.exe" => Some("WeChat"),
        "wxwork.exe" => Some("WeCom"),
        "qq.exe" => Some("QQ"),
        "feishu.exe" | "lark.exe" => Some("Feishu"),
        "dingtalk.exe" => Some("DingTalk"),
        "whatsapp.exe" => Some("WhatsApp"),
        _ => None,
    }
}

/// Return the first visible top-level window of a known single-instance app.
pub(crate) fn check(process: &str) -> Option<Risk> {
    let app = known(process)?;
    let mut best: Option<Risk> = None;
    for hwnd in crate::win::top_level_hwnds() {
        let h = windows::Win32::Foundation::HWND(hwnd as *mut _);
        let Some(info) = crate::win::snapshot_window(h) else { continue };
        if !info.visible || info.desktop_area {
            continue;
        }
        if !info.process.eq_ignore_ascii_case(process)
            && known(&info.process) != Some(app)
        {
            continue;
        }
        let risk = Risk {
            app,
            process: info.process,
            pid: info.pid,
            hwnd: info.hwnd,
            title: info.title,
        };
        if info.foreground {
            return Some(risk);
        }
        if best.is_none() {
            best = Some(risk);
        }
    }
    best
}

/// Map a human-facing Start-menu label to the process it would launch.
fn process_for_label(label: &str) -> Option<&'static str> {
    let label = label.trim().to_ascii_lowercase();
    match label.as_str() {
        "wechat" | "微信" => Some("WeChat.exe"),
        "wecom" | "wxwork" | "企业微信" => Some("WXWork.exe"),
        "qq" | "腾讯qq" => Some("QQ.exe"),
        "feishu" | "lark" | "飞书" => Some("Feishu.exe"),
        "dingtalk" | "钉钉" => Some("DingTalk.exe"),
        "whatsapp" => Some("WhatsApp.exe"),
        _ => None,
    }
}

/// Check both the raw executable name and a Start-menu display label.
pub(crate) fn check_label(label: &str) -> Option<Risk> {
    if let Some(risk) = check(label) {
        return Some(risk);
    }
    process_for_label(label).and_then(|p| check(p))
}

#[cfg(test)]
mod tests {
    use super::known;

    #[test]
    fn maps_known_singletons() {
        assert_eq!(known(r"C:\Apps\WeChat.exe"), Some("WeChat"));
        assert_eq!(known("WXWork.exe"), Some("WeCom"));
        assert_eq!(known("notepad.exe"), None);
    }
}
