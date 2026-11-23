//! Main-session control overlay, matching the child session's BorderGlow.
//!
//! The first version used one full-screen layered window and installed the
//! low-level mouse hook on the same thread that painted it.  Every mouse event
//! had to wait behind a 2560×1440 `UpdateLayeredWindow`, which is why the
//! pointer felt sticky while the frame was visible.  This version:
//!
//! * splits the frame into four thin edge windows (top/bottom/left/right),
//!   so a frame uploads ~1 MB instead of ~14 MB;
//! * renders the border from a pre-computed rounded-rectangle SDF mask, with
//!   the same rim / haze / tint / 2.8 s breathing / 9 s colour cycle as
//!   `tools/session-host/BorderGlow.cs`;
//! * moves `WH_MOUSE_LL` onto a dedicated, blocking message-loop thread;
//! * keeps the status tip in its own small window at the top of the screen.

#![allow(clippy::too_many_arguments)]

use std::sync::atomic::Ordering;

use crate::control_tip::TipWindow;
use std::sync::mpsc;
use std::time::Duration;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{
    COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, SIZE, WPARAM,
};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, GetDeviceCaps,
    ReleaseDC, SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, BLENDFUNCTION, DIB_RGB_COLORS,
    GdiFlush, HDC, HGDIOBJ, LOGPIXELSX, HBITMAP,
};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
    GetMessageW, HWND_TOPMOST, PeekMessageW, PostThreadMessageW, RegisterClassExW,
    SetWindowPos, SetWindowsHookExW, ShowWindow, TranslateMessage, UnhookWindowsHookEx,
    UpdateLayeredWindow, HHOOK, LLMHF_INJECTED, MSG, MSLLHOOKSTRUCT, PM_NOREMOVE, SW_HIDE,
    SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, ULW_ALPHA, WH_MOUSE_LL,
    WM_APP, WM_LBUTTONDOWN, WM_QUIT, WNDCLASSEXW, WS_EX_LAYERED, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

const CLASS_NAME: &str = "cua-control-overlay-v2\0";

// Child-session BorderGlow constants, in CSS px before DPI scaling.
const RIM_PX: f32 = 1.0;
const HAZE_PX: f32 = 10.0;
const TINT_PX: f32 = 30.0;
const RADIUS_PX: f32 = 18.0;
const GLOW_REF_WIDTH: f32 = 1600.0;
const GLOW_MIN_SCALE: f32 = 0.35;
const BREATH_MS: f32 = 2800.0;
const TINT_MS: f32 = 9000.0;

pub(crate) struct Snapshot {
    pub active: bool,
    pub border: bool,
    pub tip: bool,
    pub interrupt: bool,
    pub interrupted: bool,
}

pub(crate) struct ControlOverlay {
    border: Option<BorderLayers>,
    tip: Option<TipWindow>,
    hook: Option<HookThread>,
    hook_failed: bool,
    hook_on: bool,
    hinstance: HINSTANCE,
    screen: (i32, i32, i32, i32),
    border_visible: bool,
    tip_visible: bool,
}

impl ControlOverlay {
    pub(crate) fn new(hinstance: HINSTANCE, below: HWND) -> Option<Self> {
        // Work area, not the raw screen: a taskbar sits on top of every
        // WS_EX_TOPMOST overlay here, so drawing the bottom rim at
        // SM_CYSCREEN hid it completely behind the taskbar.
        let (sx, sy, w, h) = crate::pointer::control_area();
        if w <= 0 || h <= 0 {
            return None;
        }
        let scale = control_scale();
        ensure_class(hinstance);

        // Build both surfaces even when one switch is currently off: the
        // settings window can flip a switch while this host is still alive,
        // and paint() shows/hides them per packet.
        let border = match unsafe { BorderLayers::new((sx, sy, w, h), scale, hinstance, below) } {
            Some(b) => Some(b),
            None => {
                eprintln!("control: edge glow windows init failed");
                return None;
            }
        };
        let tip = match unsafe { TipWindow::new((sx, sy, w, h), scale, hinstance) } {
            Some(t) => Some(t),
            None => {
                eprintln!("control: status tip init failed");
                return None;
            }
        };

        // The taskbar is topmost too, and when it is auto-hidden it rises
        // over any topmost band that was inserted below an older topmost
        // window. Re-stack explicitly: frame above taskbar, pointer canvas
        // above frame, tip above both.
        if let Some(b) = border.as_ref() {
            unsafe { b.raise_above_taskbar(); }
        }
        if !below.is_invalid() {
            unsafe {
                let _ = SetWindowPos(
                    below,
                    HWND_TOPMOST,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                );
            }
        }
        if let Some(t) = tip.as_ref() {
            unsafe { t.raise(); }
        }

        Some(ControlOverlay {
            border,
            tip,
            hook: None,
            hook_failed: false,
            hook_on: false,
            hinstance,
            screen: (sx, sy, w, h),
            border_visible: false,
            tip_visible: false,
        })
    }

    pub(crate) fn screen(&self) -> (i32, i32, i32, i32) {
        self.screen
    }

    pub(crate) fn paint(&mut self, state: &Snapshot, tip_dirty: bool) {
        let border_show = state.active && state.border;
        let tip_show = state.active && state.tip;

        if border_show != self.border_visible {
            self.border_visible = border_show;
            if let Some(b) = self.border.as_mut() {
                unsafe { b.set_visible(border_show); }
            }
        }
        if border_show {
            if let Some(b) = self.border.as_mut() {
                unsafe { b.paint(state.interrupted); }
            }
        }

        let tip_was_visible = self.tip_visible;
        if tip_show != self.tip_visible {
            self.tip_visible = tip_show;
            if let Some(t) = self.tip.as_mut() {
                unsafe { t.set_visible(tip_show); }
            }
        }
        if tip_show && (tip_dirty || !tip_was_visible) {
            if let Some(t) = self.tip.as_mut() {
                unsafe { t.paint(state.interrupted, state.interrupt); }
            }
        }
    }

    pub(crate) fn sync_hook(&mut self, on: bool) {
        if on && self.hook.is_none() && !self.hook_failed {
            self.hook = HookThread::start(self.hinstance);
            if self.hook.is_none() {
                self.hook_failed = true;
                eprintln!("control: dedicated mouse-hook thread could not start");
            }
        }
        if on != self.hook_on {
            if let Some(h) = self.hook.as_ref() {
                h.set_enabled(on);
            }
            self.hook_on = on;
        }
    }
}

impl Drop for ControlOverlay {
    fn drop(&mut self) {
        self.hook = None;
    }
}

fn control_scale() -> f32 {
    unsafe {
        let dc = GetDC(HWND::default());
        let dpi = GetDeviceCaps(dc, LOGPIXELSX).max(96) as f32 / 96.0;
        ReleaseDC(HWND::default(), dc);
        dpi.clamp(1.0, 3.0)
    }
}

fn glow_scale(screen_w: i32) -> f32 {
    (screen_w as f32 / GLOW_REF_WIDTH).clamp(GLOW_MIN_SCALE, 1.0)
}

fn border_band(scale: f32, screen_w: i32) -> i32 {
    let depth = (TINT_PX * scale * glow_scale(screen_w)).round();
    (depth + 8.0 * scale).max(34.0 * scale).round() as i32
}

fn ensure_class(hinstance: HINSTANCE) {
    let class_name: Vec<u16> = CLASS_NAME.encode_utf16().collect();
    let wc = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        lpfnWndProc: Some(overlay_wndproc),
        hInstance: hinstance,
        lpszClassName: PCWSTR::from_raw(class_name.as_ptr()),
        ..Default::default()
    };
    unsafe {
        let _ = RegisterClassExW(&wc);
    }
}

extern "system" fn overlay_wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

// ---------------------------------------------------------------- edge layers

struct LayerSurface {
    hwnd: HWND,
    mem_dc: HDC,
    dib: HBITMAP,
    old_bmp: HGDIOBJ,
    bits: *mut u8,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    visible: bool,
}

impl LayerSurface {
    unsafe fn new(
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        hinstance: HINSTANCE,
        below: HWND,
    ) -> Option<Self> {
        if w <= 0 || h <= 0 {
            return None;
        }
        let class_name: Vec<u16> = CLASS_NAME.encode_utf16().collect();
        let ex = WS_EX_LAYERED
            | WS_EX_TRANSPARENT
            | WS_EX_TOPMOST
            | WS_EX_NOACTIVATE
            | WS_EX_TOOLWINDOW;
        let hwnd = CreateWindowExW(
            ex,
            PCWSTR::from_raw(class_name.as_ptr()),
            PCWSTR::null(),
            WS_POPUP,
            x,
            y,
            w,
            h,
            None,
            None,
            hinstance,
            None,
        )
        .ok()?;
        if !below.is_invalid() {
            let _ = SetWindowPos(
                hwnd,
                below,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
        }

        let mut bmi = BITMAPINFO::default();
        bmi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
        bmi.bmiHeader.biWidth = w;
        bmi.bmiHeader.biHeight = -h;
        bmi.bmiHeader.biPlanes = 1;
        bmi.bmiHeader.biBitCount = 32;
        bmi.bmiHeader.biCompression = BI_RGB.0;
        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        let screen_dc = GetDC(HWND::default());
        let dib = match CreateDIBSection(screen_dc, &bmi, DIB_RGB_COLORS, &mut bits, None, 0) {
            Ok(d) => d,
            Err(_) => {
                ReleaseDC(HWND::default(), screen_dc);
                let _ = DestroyWindow(hwnd);
                return None;
            }
        };
        let mem_dc = CreateCompatibleDC(screen_dc);
        ReleaseDC(HWND::default(), screen_dc);
        let old_bmp = SelectObject(mem_dc, HGDIOBJ(dib.0));
        let _ = ShowWindow(hwnd, SW_HIDE);
        Some(LayerSurface {
            hwnd,
            mem_dc,
            dib,
            old_bmp,
            bits: bits as *mut u8,
            x,
            y,
            w,
            h,
            visible: false,
        })
    }

    unsafe fn clear(&self) {
        std::ptr::write_bytes(self.bits, 0, (self.w as usize) * (self.h as usize) * 4);
    }

    unsafe fn present(&self) {
        let dst = POINT { x: self.x, y: self.y };
        let size = SIZE { cx: self.w, cy: self.h };
        let src = POINT { x: 0, y: 0 };
        let blend = BLENDFUNCTION {
            BlendOp: 0,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: 1,
        };
        let _ = GdiFlush();
        let screen_dc = GetDC(HWND::default());
        let _ = UpdateLayeredWindow(
            self.hwnd,
            screen_dc,
            Some(&dst),
            Some(&size),
            self.mem_dc,
            Some(&src),
            COLORREF(0),
            Some(&blend),
            ULW_ALPHA,
        );
        ReleaseDC(HWND::default(), screen_dc);
    }

    unsafe fn set_visible(&mut self, visible: bool) {
        if visible == self.visible {
            return;
        }
        self.visible = visible;
        if visible {
            let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
        } else {
            let _ = ShowWindow(self.hwnd, SW_HIDE);
        }
    }
}

impl Drop for LayerSurface {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.hwnd);
            let _ = SelectObject(self.mem_dc, self.old_bmp);
            let _ = DeleteObject(self.dib);
            let _ = DeleteDC(self.mem_dc);
        }
    }
}

struct Mask {
    tint: Vec<u8>,
    haze: Vec<u8>,
    rim: Vec<u8>,
    w: usize,
    h: usize,
}

impl Mask {
    fn build(
        full_w: i32,
        full_h: i32,
        radius: f32,
        rim_px: f32,
        haze_px: f32,
        tint_px: f32,
        ox: i32,
        oy: i32,
        w: i32,
        h: i32,
    ) -> Self {
        let n = (w as usize) * (h as usize);
        let mut tint = vec![0u8; n];
        let mut haze = vec![0u8; n];
        let mut rim = vec![0u8; n];
        let cx = full_w as f32 / 2.0;
        let cy = full_h as f32 / 2.0;
        for y in 0..h {
            let gy = (oy + y) as f32 + 0.5 - cy;
            for x in 0..w {
                let gx = (ox + x) as f32 + 0.5 - cx;
                let qx = gx.abs() - (full_w as f32 / 2.0 - radius);
                let qy = gy.abs() - (full_h as f32 / 2.0 - radius);
                let oxq = qx.max(0.0);
                let oyq = qy.max(0.0);
                let sdf = (oxq * oxq + oyq * oyq).sqrt() + qx.max(qy).min(0.0) - radius;
                let inward = -sdf;
                let cov = (0.5 - sdf).clamp(0.0, 1.0);
                if cov <= 0.0 {
                    continue;
                }
                let i = (y as usize) * (w as usize) + (x as usize);
                tint[i] = (255.0 * cov * falloff(inward, tint_px)).round() as u8;
                haze[i] = (255.0 * cov * falloff(inward, haze_px)).round() as u8;
                rim[i] = (255.0 * cov * rim_profile(inward, rim_px)).round() as u8;
            }
        }
        Mask { tint, haze, rim, w: w as usize, h: h as usize }
    }
    unsafe fn composite(
        &self,
        bits: *mut u8,
        tint: (u8, u8, u8),
        opacity: f32,
        brightness: f32,
    ) {
        let kt = 0.92 * opacity;
        let kh = 0.55 * opacity;
        let kr = 0.98 * opacity;
        let tr = (tint.0 as f32 * brightness).min(255.0);
        let tg = (tint.1 as f32 * brightness).min(255.0);
        let tb = (tint.2 as f32 * brightness).min(255.0);
        let n = self.w * self.h;
        for i in 0..n {
            let tf = self.tint[i] as f32;
            let hf = self.haze[i] as f32;
            let rf = self.rim[i] as f32;
            if (tf as u32 | hf as u32 | rf as u32) == 0 {
                continue;
            }
            let at = tf * kt / 255.0;
            let ah = hf * kh / 255.0;
            let ar = rf * kr / 255.0;

            let mut pr = tr * at;
            let mut pg = tg * at;
            let mut pb = tb * at;
            let mut pa = at;

            pr = 255.0 * ah + pr * (1.0 - ah);
            pg = 255.0 * ah + pg * (1.0 - ah);
            pb = 255.0 * ah + pb * (1.0 - ah);
            pa = ah + pa * (1.0 - ah);

            pr = 255.0 * ar + pr * (1.0 - ar);
            pg = 255.0 * ar + pg * (1.0 - ar);
            pb = 255.0 * ar + pb * (1.0 - ar);
            pa = ar + pa * (1.0 - ar);

            let o = i * 4;
            unsafe {
                *bits.add(o) = pb.round().clamp(0.0, 255.0) as u8;
                *bits.add(o + 1) = pg.round().clamp(0.0, 255.0) as u8;
                *bits.add(o + 2) = pr.round().clamp(0.0, 255.0) as u8;
                *bits.add(o + 3) = (pa * 255.0).round().clamp(0.0, 255.0) as u8;
            }
        }
    }
}

fn falloff(inward: f32, depth: f32) -> f32 {
    if inward <= 0.0 {
        return 1.0;
    }
    let t = inward / depth.max(1.0);
    if t >= 1.0 {
        return 0.0;
    }
    0.5 * (1.0 + (std::f32::consts::PI * t).cos())
}

fn rim_profile(inward: f32, rim_px: f32) -> f32 {
    (rim_px + 0.5 - inward).clamp(0.0, 1.0)
}

struct BorderLayers {
    layers: Vec<LayerSurface>,
    masks: Vec<Mask>,
}

impl BorderLayers {
    unsafe fn new(
        screen: (i32, i32, i32, i32),
        scale: f32,
        hinstance: HINSTANCE,
        below: HWND,
    ) -> Option<Self> {
        let (sx, sy, w, h) = screen;
        let gs = glow_scale(w);
        let rim_px = (RIM_PX * scale * gs).max(1.0);
        let haze_px = (HAZE_PX * scale * gs).max(1.0);
        let tint_px = (TINT_PX * scale * gs).max(1.0);
        let radius = (RADIUS_PX * scale)
            .min((w as f32 / 2.0).min(h as f32 / 2.0))
            .max(2.0);
        let band = border_band(scale, w).min(h / 3).max(1);

        let geometry = [
            (sx, sy, w, band),                                     // top
            (sx, sy + h - band, w, band),                          // bottom
            (sx, sy + band, band, (h - band * 2).max(1)),          // left
            (sx + w - band, sy + band, band, (h - band * 2).max(1)), // right
        ];
        let mut layers = Vec::with_capacity(4);
        for (x, y, lw, lh) in geometry {
            layers.push(LayerSurface::new(x, y, lw, lh, hinstance, below)?);
        }
        let mut masks = Vec::with_capacity(4);
        for layer in &layers {
            masks.push(Mask::build(
                w, h, radius, rim_px, haze_px, tint_px, layer.x, layer.y, layer.w, layer.h,
            ));
        }
        Some(BorderLayers { layers, masks })
    }

    unsafe fn set_visible(&mut self, visible: bool) {
        for layer in &mut self.layers {
            layer.set_visible(visible);
        }
    }

    unsafe fn raise_above_taskbar(&self) {
        for layer in &self.layers {
            let _ = SetWindowPos(
                layer.hwnd,
                HWND_TOPMOST,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
        }
    }

    unsafe fn paint(&mut self, interrupted: bool) {
        let now_ms = now_millis();
        let breath_t = ((now_ms % BREATH_MS as f64) / BREATH_MS as f64) as f32;
        let ease = 0.5 - 0.5 * (2.0 * std::f32::consts::PI * breath_t).cos();
        let opacity = 0.38 + 0.62 * ease;
        let brightness = 0.85 + 0.40 * ease;
        let tint = if interrupted {
            (255, 176, 32)
        } else {
            tint_at(((now_ms % TINT_MS as f64) / TINT_MS as f64) as f32)
        };
        for (layer, mask) in self.layers.iter().zip(self.masks.iter()) {
            layer.clear();
            mask.composite(layer.bits, tint, opacity, brightness);
            layer.present();
        }
    }
}

fn now_millis() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as f64)
        .unwrap_or(0.0)
}

fn tint_at(t: f32) -> (u8, u8, u8) {
    let stops = [
        (125, 211, 252),
        (167, 139, 250),
        (244, 114, 182),
        (251, 191, 36),
    ];
    let p = (t.rem_euclid(1.0)) * stops.len() as f32;
    let i = p.floor() as usize % stops.len();
    let f = p - p.floor();
    let a = stops[i];
    let b = stops[(i + 1) % stops.len()];
    (
        (a.0 as f32 + (b.0 as f32 - a.0 as f32) * f).round() as u8,
        (a.1 as f32 + (b.1 as f32 - a.1 as f32) * f).round() as u8,
        (a.2 as f32 + (b.2 as f32 - a.2 as f32) * f).round() as u8,
    )
}

// ---------------------------------------------------------------- hook thread

struct HookThread {
    tid: u32,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl HookThread {
    fn start(hinstance: HINSTANCE) -> Option<Self> {
        let (tx, rx) = mpsc::channel::<u32>();
        let hinst = hinstance.0 as usize;
        let handle = std::thread::Builder::new()
            .name("cua-control-mouse-hook".into())
            .spawn(move || unsafe {
                let mut msg = MSG::default();
                let _ = PeekMessageW(&mut msg, HWND::default(), 0, 0, PM_NOREMOVE);
                let _ = tx.send(GetCurrentThreadId());

                let mut hook = HHOOK::default();
                loop {
                    let mut msg = MSG::default();
                    let r = GetMessageW(&mut msg, HWND::default(), 0, 0);
                    if r.0 == 0 || r.0 == -1 {
                        break;
                    }
                    if msg.message == WM_APP + 1 {
                        let enable = msg.wParam.0 != 0;
                        if enable && hook.0.is_null() {
                            match SetWindowsHookExW(
                                WH_MOUSE_LL,
                                Some(low_level_mouse),
                                HINSTANCE(hinst as *mut _),
                                0,
                            ) {
                                Ok(h) => hook = h,
                                Err(e) => eprintln!("control: low-level mouse hook failed: {e}"),
                            }
                        } else if !enable && !hook.0.is_null() {
                            let _ = UnhookWindowsHookEx(hook);
                            hook = HHOOK::default();
                        }
                    } else {
                        let _ = TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                }
                if !hook.0.is_null() {
                    let _ = UnhookWindowsHookEx(hook);
                }
            })
            .ok()?;

        let tid = rx.recv_timeout(Duration::from_secs(2)).ok()?;
        Some(HookThread { tid, handle: Some(handle) })
    }

    fn set_enabled(&self, on: bool) {
        unsafe {
            let _ = PostThreadMessageW(
                self.tid,
                WM_APP + 1,
                WPARAM(on as usize),
                LPARAM(0),
            );
        }
    }
}

impl Drop for HookThread {
    fn drop(&mut self) {
        unsafe {
            let _ = PostThreadMessageW(self.tid, WM_QUIT, WPARAM(0), LPARAM(0));
        }
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

unsafe extern "system" fn low_level_mouse(
    code: i32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if code >= 0 && wparam.0 == WM_LBUTTONDOWN as usize {
        let info = &*(lparam.0 as *const MSLLHOOKSTRUCT);
        // injected events are the agent's own clicks. Only a real user press
        // may break the current control loop.
        if info.flags & LLMHF_INJECTED == 0 {
            let pt = POINT {
                x: info.pt.x,
                y: info.pt.y,
            };
            // While paused the hook stays installed only to catch the resume
            // button: clicks elsewhere must not write a fresh interrupt marker.
            // While armed, a press on the stop button is a hard stop and any
            // other press is a generic pause. Recording the kind on mouse-down
            // prevents a later mouse-up from being re-interpreted after the
            // paused pill moves its resume button under the cursor.
            if crate::control_tip::hit_test_screen(pt) {
                crate::control_tip::mark_button_click();
            }
            if !crate::control_tip::paused() {
                crate::pointer::INTERRUPT_PENDING.store(true, Ordering::SeqCst);
            }
        }
    }
    CallNextHookEx(HHOOK::default(), code, wparam, lparam)
}




