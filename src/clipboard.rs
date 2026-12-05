// clipboard.rs — private, restorable clipboard transaction for `type --paste`.
//
// A paste must not leak the text into clipboard history / cloud sync, and it
// must hand the user's previous clipboard back. The transaction writes text
// with the documented exclusion formats, tags it with a random token so a
// concurrent user copy is never overwritten on restore, and snapshots the
// previous HGLOBAL formats for best-effort restoration.
use anyhow::{anyhow, bail, Result};
use std::sync::{Mutex, OnceLock};
use windows::core::w;
use windows::Win32::Foundation::{HANDLE, HGLOBAL, GlobalFree};
use windows::Win32::System::DataExchange::{
    CloseClipboard, CountClipboardFormats, EmptyClipboard, EnumClipboardFormats,
    GetClipboardData, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::Memory::{
    GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE,
};

const CF_UNICODETEXT_ID: u32 = 13;
const MAX_FORMAT_BYTES: usize = 32 * 1024 * 1024;
const MAX_FORMATS: usize = 64;

static CLIP_LOCK: Mutex<()> = Mutex::new(());

fn private_formats() -> Option<[u32; 4]> {
    static FORMATS: OnceLock<Option<[u32; 4]>> = OnceLock::new();
    *FORMATS.get_or_init(|| unsafe {
        let exclude = RegisterClipboardFormatW(w!("ExcludeClipboardContentFromMonitorProcessing"));
        let history = RegisterClipboardFormatW(w!("CanIncludeInClipboardHistory"));
        let cloud = RegisterClipboardFormatW(w!("CanUploadToCloudClipboard"));
        let token = RegisterClipboardFormatW(w!("CuaClipToken"));
        if exclude == 0 || history == 0 || cloud == 0 || token == 0 {
            None
        } else {
            Some([exclude, history, cloud, token])
        }
    })
}

fn open_retry() -> bool {
    for _ in 0..10 {
        if unsafe { OpenClipboard(None) }.is_ok() {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(15));
    }
    false
}

fn alloc_bytes(bytes: &[u8]) -> Result<HGLOBAL> {
    unsafe {
        let h = GlobalAlloc(GMEM_MOVEABLE, bytes.len().max(1))
            .map_err(|e| anyhow!("GlobalAlloc: {e}"))?;
        let ptr = GlobalLock(h) as *mut u8;
        if ptr.is_null() {
            let _ = GlobalFree(h);
            bail!("GlobalLock failed");
        }
        if !bytes.is_empty() {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr, bytes.len());
        }
        let _ = GlobalUnlock(h);
        Ok(h)
    }
}

fn dword_zero() -> [u8; 4] {
    0u32.to_le_bytes()
}

fn skip_format(fmt: u32, private: &[u32]) -> bool {
    if fmt == 0 || private.contains(&fmt) {
        return true;
    }
    match fmt {
        // GDI/owner-rendered handles: not HGLOBALs, cannot be copied or restored
        2 | 3 | 9 | 14 | 0x0080..=0x0083 => true,
        // legacy text views are synthesized from CF_UNICODETEXT
        1 | 7 => true,
        // private to another owner
        0x0200..=0x02FF => true,
        // WMF/palette GDI objects
        0x0300..=0x03FF => true,
        _ => false,
    }
}

fn read_format_bytes(fmt: u32) -> Option<Vec<u8>> {
    unsafe {
        let h = GetClipboardData(fmt).ok()?;
        let hg = HGLOBAL(h.0);
        let size = GlobalSize(hg);
        if size == 0 || size > MAX_FORMAT_BYTES {
            return None;
        }
        let ptr = GlobalLock(hg) as *const u8;
        if ptr.is_null() {
            return None;
        }
        let bytes = std::slice::from_raw_parts(ptr, size).to_vec();
        let _ = GlobalUnlock(hg);
        Some(bytes)
    }
}

fn snapshot_locked() -> (bool, Vec<(u32, Vec<u8>)>) {
    let count = unsafe { CountClipboardFormats() };
    let private = private_formats().unwrap_or([0; 4]);
    let mut out = Vec::new();
    let mut fmt = 0u32;
    let mut seen = 0usize;
    loop {
        fmt = unsafe { EnumClipboardFormats(fmt) };
        if fmt == 0 || seen >= MAX_FORMATS {
            break;
        }
        seen += 1;
        if skip_format(fmt, &private) {
            continue;
        }
        if let Some(bytes) = read_format_bytes(fmt) {
            out.push((fmt, bytes));
        }
    }
    (count > 0, out)
}

fn read_our_token_locked(token_fmt: u32) -> Option<Vec<u8>> {
    if token_fmt == 0 {
        return None;
    }
    read_format_bytes(token_fmt).filter(|b| b.len() <= 128)
}

fn restore_prior(prior: &[(u32, Vec<u8>)]) -> &'static str {
    // Caller has the clipboard open and has verified the token. Allocate first
    // so a failed allocation does not leave an empty clipboard behind.
    let mut blocks: Vec<(u32, HGLOBAL)> = Vec::new();
    for (fmt, bytes) in prior {
        match alloc_bytes(bytes) {
            Ok(h) => blocks.push((*fmt, h)),
            Err(_) => {
                for (_, h) in blocks.drain(..) {
                    let _ = unsafe { GlobalFree(h) };
                }
                return "prior_not_restorable";
            }
        }
    }
    if unsafe { EmptyClipboard() }.is_err() {
        for (_, h) in blocks.drain(..) {
            let _ = unsafe { GlobalFree(h) };
        }
        return "prior_not_restorable";
    }
    let mut all_ok = true;
    let mut idx = 0usize;
    while idx < blocks.len() {
        let (fmt, h) = blocks[idx];
        match unsafe { SetClipboardData(fmt, HANDLE(h.0)) } {
            Ok(_) => idx += 1,
            Err(_) => {
                all_ok = false;
                for (_, rest) in blocks[idx..].iter() {
                    let _ = unsafe { GlobalFree(*rest) };
                }
                break;
            }
        }
    }
    if all_ok {
        "restored"
    } else {
        "partial"
    }
}

pub struct PrivatePaste {
    prior: Vec<(u32, Vec<u8>)>,
    had_prior: bool,
    token: Vec<u8>,
    token_fmt: u32,
    active: bool,
    outcome: Option<String>,
}

impl PrivatePaste {
    /// Snapshot the current clipboard and replace it with `text` plus the
    /// privacy exclusion formats. Refuses when the previous clipboard exists
    /// but cannot be snapshotted, because silently destroying it is worse than
    /// refusing the paste.
    pub fn begin(text: &str) -> Result<Self> {
        if text.contains('\0') {
            bail!("INVALID_TEXT: embedded NUL is not allowed in clipboard text");
        }
        let formats = private_formats()
            .ok_or_else(|| anyhow!("CLIPBOARD_WRITE_FAILED: privacy clipboard formats unavailable"))?;
        let _lock = CLIP_LOCK.lock().map_err(|_| anyhow!("clipboard lock poisoned"))?;
        if !open_retry() {
            bail!("CLIPBOARD_BUSY: OpenClipboard failed (Ctrl+V not sent)");
        }
        let (had_prior, prior) = snapshot_locked();
        let _ = unsafe { CloseClipboard() };
        if had_prior && prior.is_empty() {
            bail!(
                "CLIPBOARD_SNAPSHOT_UNAVAILABLE: the clipboard holds only formats cua cannot restore; \
                 refusing to overwrite it (pass --no-clipboard-restore to accept losing it)"
            );
        }

        let mut raw = [0u8; 16];
        getrandom::getrandom(&mut raw).map_err(|e| anyhow!("random token: {e}"))?;
        let token = hex::encode(raw).into_bytes();
        let mut wide: Vec<u16> = text.encode_utf16().collect();
        wide.push(0);
        let text_bytes = unsafe {
            std::slice::from_raw_parts(wide.as_ptr() as *const u8, wide.len() * 2).to_vec()
        };

        let mut blocks: Vec<(u32, HGLOBAL)> = Vec::new();
        let specs: [(u32, Vec<u8>); 5] = [
            (CF_UNICODETEXT_ID, text_bytes),
            (formats[3], token.clone()),
            (formats[0], dword_zero().to_vec()),
            (formats[1], dword_zero().to_vec()),
            (formats[2], dword_zero().to_vec()),
        ];
        for (fmt, bytes) in specs {
            match alloc_bytes(&bytes) {
                Ok(h) => blocks.push((fmt, h)),
                Err(e) => {
                    for (_, h) in blocks.drain(..) {
                        let _ = unsafe { GlobalFree(h) };
                    }
                    bail!("CLIPBOARD_WRITE_FAILED: {e} (Ctrl+V not sent)");
                }
            }
        }

        if !open_retry() {
            for (_, h) in blocks.drain(..) {
                let _ = unsafe { GlobalFree(h) };
            }
            bail!("CLIPBOARD_BUSY: OpenClipboard failed (Ctrl+V not sent)");
        }
        let mut published = true;
        if unsafe { EmptyClipboard() }.is_err() {
            published = false;
        } else {
            let mut idx = 0usize;
            while idx < blocks.len() {
                let (fmt, h) = blocks[idx];
                if unsafe { SetClipboardData(fmt, HANDLE(h.0)) }.is_err() {
                    for (_, rest) in blocks[idx..].iter() {
                        let _ = unsafe { GlobalFree(*rest) };
                    }
                    published = false;
                    break;
                }
                idx += 1;
            }
        }
        let _ = unsafe { CloseClipboard() };
        if !published {
            // Best effort: put the prior clipboard back if it was snapshotted.
            if had_prior && !prior.is_empty() {
                if open_retry() {
                    let _ = restore_prior(&prior);
                    let _ = unsafe { CloseClipboard() };
                }
            }
            bail!("CLIPBOARD_WRITE_FAILED: publish failed (Ctrl+V not sent)");
        }

        Ok(Self {
            prior,
            had_prior,
            token,
            token_fmt: formats[3],
            active: true,
            outcome: None,
        })
    }

    /// Confirm the clipboard still holds our token immediately before Ctrl+V.
    pub fn verify_ours(&self) -> Result<(), &'static str> {
        if !self.active {
            return Err("clipboard_not_owned");
        }
        let _lock = CLIP_LOCK.lock().map_err(|_| "clipboard_busy")?;
        if !open_retry() {
            return Err("clipboard_busy");
        }
        let ours = read_our_token_locked(self.token_fmt).as_deref() == Some(self.token.as_slice());
        let _ = unsafe { CloseClipboard() };
        if ours {
            Ok(())
        } else {
            Err("clipboard_preempted")
        }
    }

    /// Restore the previous clipboard when (and only when) it is still ours.
    /// Returns a short machine-readable status for the receipt.
    pub fn restore(&mut self) -> String {
        if !self.active {
            return self
                .outcome
                .clone()
                .unwrap_or_else(|| "kept".to_string());
        }
        self.active = false;
        let mut status = self.restore_locked();
        if status.is_empty() {
            status = "kept".into();
        }
        self.outcome = Some(status.clone());
        status
    }

    fn restore_locked(&mut self) -> String {
        let _lock = match CLIP_LOCK.lock() {
            Ok(g) => g,
            Err(_) => return "clipboard_busy".into(),
        };
        if !open_retry() {
            return "clipboard_busy".into();
        }
        let ours = read_our_token_locked(self.token_fmt).as_deref() == Some(self.token.as_slice());
        if !ours {
            let _ = unsafe { CloseClipboard() };
            return "kept_user_newer".into();
        }
        let status = if !self.had_prior {
            if unsafe { EmptyClipboard() }.is_ok() {
                "cleared"
            } else {
                "clear_failed"
            }
        } else if self.prior.is_empty() {
            // begin() refuses this state, but a race could still produce it.
            "prior_not_restorable"
        } else {
            restore_prior(&self.prior)
        };
        let _ = unsafe { CloseClipboard() };
        status.into()
    }
}

impl Drop for PrivatePaste {
    fn drop(&mut self) {
        if self.active {
            let _ = self.restore();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skip_format_excludes_gdi_and_private_ranges() {
        assert!(skip_format(0, &[]));
        assert!(skip_format(2, &[]));
        assert!(skip_format(3, &[]));
        assert!(skip_format(9, &[]));
        assert!(skip_format(14, &[]));
        assert!(skip_format(0x0080, &[]));
        assert!(skip_format(0x0201, &[]));
        assert!(skip_format(0x0300, &[]));
        assert!(!skip_format(CF_UNICODETEXT_ID, &[]));
        assert!(!skip_format(8, &[]));
        assert!(!skip_format(15, &[]));
        assert!(!skip_format(17, &[]));
        let private = [0x5001, 0x5002, 0x5003, 0x5004];
        assert!(skip_format(0x5001, &private));
    }

    #[test]
    fn dword_zero_is_four_bytes() {
        assert_eq!(dword_zero(), [0, 0, 0, 0]);
    }
}
