// user_watch.rs — physical mouse-movement abort for long batch runs.
//
// Batch steps run one CLI process at a time. Between steps, a real (non-injected)
// mouse movement means the user has taken over, so the rest of the batch must
// stop instead of fighting the user for the pointer. cua's own SendInput events
// carry LLMHF_INJECTED and are ignored.
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::mpsc;

use windows::Win32::Foundation::{HINSTANCE, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GetCursorPos, GetMessageW, PostThreadMessageW,
    SetWindowsHookExW, TranslateMessage, UnhookWindowsHookEx, HHOOK, LLMHF_INJECTED, MSG,
    MSLLHOOKSTRUCT, PM_NOREMOVE, WH_MOUSE_LL, WM_MOUSEMOVE, WM_QUIT,
};

static MOVED: AtomicBool = AtomicBool::new(false);
static ARMED: AtomicBool = AtomicBool::new(false);
static START_X: AtomicI32 = AtomicI32::new(0);
static START_Y: AtomicI32 = AtomicI32::new(0);
const TOLERANCE_PX2: i32 = 9; // 3 px

fn disabled() -> bool {
    matches!(
        std::env::var("CUA_BATCH_ABORT_ON_MOUSE").as_deref(),
        Ok("0") | Ok("false") | Ok("off")
    )
}

unsafe extern "system" fn low_level_mouse(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 && wparam.0 == WM_MOUSEMOVE as usize && ARMED.load(Ordering::Relaxed) {
        let info = &*(lparam.0 as *const MSLLHOOKSTRUCT);
        if info.flags & LLMHF_INJECTED == 0 {
            let dx = info.pt.x - START_X.load(Ordering::Relaxed);
            let dy = info.pt.y - START_Y.load(Ordering::Relaxed);
            if dx * dx + dy * dy >= TOLERANCE_PX2 {
                MOVED.store(true, Ordering::SeqCst);
            }
        }
    }
    CallNextHookEx(HHOOK::default(), code, wparam, lparam)
}

pub struct MoveWatch {
    thread_id: u32,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl MoveWatch {
    /// Start watching; `None` when the switch is off or the hook cannot be
    /// installed (non-interactive session). A batch without a watch still runs.
    pub fn start() -> Option<Self> {
        if disabled() {
            return None;
        }
        MOVED.store(false, Ordering::SeqCst);
        ARMED.store(false, Ordering::SeqCst);
        let (tx, rx) = mpsc::channel::<Result<u32, String>>();
        let thread = std::thread::Builder::new()
            .name("cua-user-watch".into())
            .spawn(move || unsafe {
                let hmod = GetModuleHandleW(None)
                    .map(|m| HINSTANCE(m.0))
                    .unwrap_or_default();
                let hook = match SetWindowsHookExW(WH_MOUSE_LL, Some(low_level_mouse), hmod, 0) {
                    Ok(h) => h,
                    Err(e) => {
                        let _ = tx.send(Err(format!("SetWindowsHookEx: {e}")));
                        return;
                    }
                };
                // Create the message queue before publishing the thread id so
                // PostThreadMessageW(WM_QUIT) cannot race the loop.
                let mut msg = MSG::default();
                let _ = windows::Win32::UI::WindowsAndMessaging::PeekMessageW(
                    &mut msg,
                    None,
                    0,
                    0,
                    PM_NOREMOVE,
                );
                let tid = windows::Win32::System::Threading::GetCurrentThreadId();
                if tx.send(Ok(tid)).is_err() {
                    let _ = UnhookWindowsHookEx(hook);
                    return;
                }
                loop {
                    let r = GetMessageW(&mut msg, None, 0, 0);
                    if !r.as_bool() {
                        break;
                    }
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
                let _ = UnhookWindowsHookEx(hook);
            })
            .ok()?;
        match rx.recv_timeout(std::time::Duration::from_secs(2)) {
            Ok(Ok(tid)) => {
                let mut pt = windows::Win32::Foundation::POINT::default();
                if unsafe { GetCursorPos(&mut pt) }.is_ok() {
                    START_X.store(pt.x, Ordering::SeqCst);
                    START_Y.store(pt.y, Ordering::SeqCst);
                }
                ARMED.store(true, Ordering::SeqCst);
                Some(Self {
                    thread_id: tid,
                    thread: Some(thread),
                })
            }
            _ => {
                let _ = thread.join();
                None
            }
        }
    }

    pub fn moved(&self) -> bool {
        MOVED.load(Ordering::SeqCst)
    }
}

impl Drop for MoveWatch {
    fn drop(&mut self) {
        ARMED.store(false, Ordering::SeqCst);
        unsafe {
            let _ = PostThreadMessageW(self.thread_id, WM_QUIT, WPARAM(0), LPARAM(0));
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}
