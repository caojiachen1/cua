//! Agent-style one-line control pill for the main-session overlay.
//!
//! The visual follows `browser/extension/content/shield.js` (`.pill`, `.dot`,
//! `.stop`, `.resume`) and the child-session `TipWindow.cs`: a black capsule
//! at `top: 8px`, centred, one-line white label, a 6 px blinking white dot, and
//! pill-shaped buttons. The body window is click-through; a tiny second
//! window sits exactly over the active button so clicks reach it without
//! turning the whole capsule into a mouse trap.
//!
//! Two separate windows are deliberate:
//! * `WS_EX_TRANSPARENT` on the body means clicks anywhere else go through to
//!   the desktop immediately (the global hook still sees them and can interrupt);
//! * the hit window is a 1/255-alpha rectangle exactly over the button. It
//!   receives the click without stealing focus, while the body stays click-through.

#![allow(clippy::too_many_arguments)]

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GdiFlush, GetDC, ReleaseDC,
    SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, BLENDFUNCTION, DIB_RGB_COLORS, HBITMAP,
    HDC, HGDIOBJ,
};
use windows::Win32::Graphics::GdiPlus::{
    FillModeAlternate, FlushIntentionFlush, FontStyleBold, GdipAddPathArc, GdipClosePathFigure,
    GdipCreateBitmapFromScan0, GdipCreateFont, GdipCreateFontFamilyFromName, GdipCreatePath,
    GdipCreatePen1, GdipCreateSolidFill, GdipCreateStringFormat, GdipDeleteBrush, GdipDeleteFont,
    GdipDeleteFontFamily, GdipDeleteGraphics, GdipDeletePath, GdipDeletePen,
    GdipDeleteStringFormat, GdipDisposeImage, GdipDrawPath, GdipDrawString, GdipFillEllipse,
    GdipFillPath, GdipFlush, GdipGetImageGraphicsContext, GdipMeasureString, GdipSetSmoothingMode,
    GdipSetStringFormatAlign, GdipSetStringFormatFlags, GdipSetStringFormatLineAlign, GpBitmap,
    GpBrush, GpFont, GpFontFamily, GpGraphics, GpImage, GpPath, GpPen, GpSolidFill, GpStringFormat,
    RectF, SmoothingModeAntiAlias, Status, StringAlignmentCenter, StringAlignmentNear,
    StringFormatFlagsNoWrap, UnitPixel,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, RegisterClassExW, SetLayeredWindowAttributes,
    SetWindowPos, ShowWindow, UpdateLayeredWindow, HWND_TOPMOST, LWA_ALPHA, SWP_NOACTIVATE,
    SWP_NOMOVE, SWP_NOSIZE, SW_HIDE, SW_SHOWNOACTIVATE, ULW_ALPHA, WM_ERASEBKGND,
    WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MOUSEACTIVATE, WNDCLASSEXW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

const BODY_CLASS_NAME: &str = "cua-control-tip-v3\0";
const HIT_CLASS_NAME: &str = "cua-control-tip-hit-v3\0";

/// The active button is either "stop while armed" or "resume while paused".
/// A click on this small hit window sets the corresponding pending flag.
static TIP_PAUSED: AtomicBool = AtomicBool::new(false);
static RESUME_PENDING: AtomicBool = AtomicBool::new(false);
static STOP_PENDING: AtomicBool = AtomicBool::new(false);
static HIT_DOWN: AtomicBool = AtomicBool::new(false);
static HIT_DOWN_RESUME: AtomicBool = AtomicBool::new(false);

/// Screen-space rectangle of the active button, used by the low-level hook to
/// ignore its own click. The hook must not turn a stop-button press into the
/// generic "click anywhere" interrupt before the button's WM_LBUTTONUP runs.
static TIP_HIT_SCREEN: Mutex<Option<(i32, i32, i32, i32)>> = Mutex::new(None);

pub(crate) fn take_resume() -> bool {
    RESUME_PENDING.swap(false, Ordering::SeqCst)
}

pub(crate) fn take_stop() -> bool {
    STOP_PENDING.swap(false, Ordering::SeqCst)
}

/// True while the pill is showing "已接管" and a resume is possible.
pub(crate) fn paused() -> bool {
    TIP_PAUSED.load(Ordering::SeqCst)
}
/// True when the screen point is over the active stop/resume button.
pub(crate) fn hit_test_screen(pt: POINT) -> bool {
    match TIP_HIT_SCREEN.lock() {
        Ok(guard) => match *guard {
            Some((l, t, r, b)) => pt.x >= l && pt.x < r && pt.y >= t && pt.y < b,
            None => false,
        },
        Err(_) => false,
    }
}

/// Called by the low-level hook when a real left press lands on the pill's
/// active button. While armed this records a hard stop; while paused (the hook
/// is normally off) it records a resume. The hook still sets the generic
/// interrupt flag, so the pump always sees the click.
pub(crate) fn mark_button_click() {
    if TIP_PAUSED.load(Ordering::SeqCst) {
        RESUME_PENDING.store(true, Ordering::SeqCst);
    } else {
        STOP_PENDING.store(true, Ordering::SeqCst);
    }
}
pub(crate) struct TipWindow {
    hwnd: HWND,
    hit_hwnd: HWND,
    mem_dc: HDC,
    dib: HBITMAP,
    old_bmp: HGDIOBJ,
    bits: *mut u8,
    bmp: *mut GpBitmap,
    graphics: *mut GpGraphics,
    family: *mut GpFontFamily,
    font: *mut GpFont,
    pill_brush: *mut GpBrush,
    white_brush: *mut GpBrush,
    black_brush: *mut GpBrush,
    amber_brush: *mut GpBrush,
    dim_brush: *mut GpBrush,
    format_left: *mut GpStringFormat,
    format_center: *mut GpStringFormat,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    scale: f32,
    visible: bool,
    hit_rect: Option<(i32, i32, i32, i32)>,
    hit_shown: bool,
}

impl TipWindow {
    pub(crate) unsafe fn new(
        screen: (i32, i32, i32, i32),
        scale: f32,
        hinstance: HINSTANCE,
    ) -> Option<Self> {
        let (sx, sy, sw, sh) = screen;
        if sw <= 0 || sh <= 0 {
            return None;
        }
        let w = ((760.0 * scale).round() as i32).min(sw).max(1);
        let h = ((48.0 * scale).round() as i32).min(sh).max(1);
        let x = sx + (sw - w) / 2;
        let y = sy;
        ensure_class(hinstance);

        let body_class: Vec<u16> = BODY_CLASS_NAME.encode_utf16().collect();
        let body_ex =
            WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW;
        let body = CreateWindowExW(
            body_ex,
            PCWSTR::from_raw(body_class.as_ptr()),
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

        let hit_class: Vec<u16> = HIT_CLASS_NAME.encode_utf16().collect();
        let hit_ex = WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW;
        let hit = match CreateWindowExW(
            hit_ex,
            PCWSTR::from_raw(hit_class.as_ptr()),
            PCWSTR::null(),
            WS_POPUP,
            0,
            0,
            1,
            1,
            None,
            None,
            hinstance,
            None,
        ) {
            Ok(h) => h,
            Err(_) => {
                let _ = DestroyWindow(body);
                return None;
            }
        };
        if SetLayeredWindowAttributes(hit, COLORREF(0), 1, LWA_ALPHA).is_err() {
            let _ = DestroyWindow(hit);
            let _ = DestroyWindow(body);
            return None;
        }
        let _ = ShowWindow(hit, SW_HIDE);
        let _ = ShowWindow(body, SW_HIDE);
        let _ = SetWindowPos(
            body,
            HWND_TOPMOST,
            0,
            0,
            0,
            0,
            SWP_NOACTIVATE
                | windows::Win32::UI::WindowsAndMessaging::SWP_NOMOVE
                | windows::Win32::UI::WindowsAndMessaging::SWP_NOSIZE,
        );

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
                let _ = DestroyWindow(hit);
                let _ = DestroyWindow(body);
                return None;
            }
        };
        let mem_dc = CreateCompatibleDC(screen_dc);
        ReleaseDC(HWND::default(), screen_dc);
        let old_bmp = SelectObject(mem_dc, HGDIOBJ(dib.0));

        let mut tip = TipWindow {
            hwnd: body,
            hit_hwnd: hit,
            mem_dc,
            dib,
            old_bmp,
            bits: bits as *mut u8,
            bmp: std::ptr::null_mut(),
            graphics: std::ptr::null_mut(),
            family: std::ptr::null_mut(),
            font: std::ptr::null_mut(),
            pill_brush: std::ptr::null_mut(),
            white_brush: std::ptr::null_mut(),
            black_brush: std::ptr::null_mut(),
            amber_brush: std::ptr::null_mut(),
            dim_brush: std::ptr::null_mut(),
            format_left: std::ptr::null_mut(),
            format_center: std::ptr::null_mut(),
            x,
            y,
            w,
            h,
            scale,
            visible: false,
            hit_rect: None,
            hit_shown: false,
        };

        const PIXEL_32BPP_ARGB: i32 = 0x0026200A;
        if GdipCreateBitmapFromScan0(
            w,
            h,
            w * 4,
            PIXEL_32BPP_ARGB,
            Some(tip.bits as *const u8),
            &mut tip.bmp,
        ) != Status(0)
        {
            return None;
        }
        if GdipGetImageGraphicsContext(tip.bmp as *mut GpImage, &mut tip.graphics) != Status(0) {
            return None;
        }
        GdipSetSmoothingMode(tip.graphics, SmoothingModeAntiAlias);

        let name_w: Vec<u16> = "Microsoft YaHei UI\0".encode_utf16().collect();
        if GdipCreateFontFamilyFromName(
            PCWSTR::from_raw(name_w.as_ptr()),
            std::ptr::null_mut(),
            &mut tip.family,
        ) != Status(0)
        {
            let fb: Vec<u16> = "Segoe UI\0".encode_utf16().collect();
            if GdipCreateFontFamilyFromName(
                PCWSTR::from_raw(fb.as_ptr()),
                std::ptr::null_mut(),
                &mut tip.family,
            ) != Status(0)
            {
                return None;
            }
        }
        if GdipCreateFont(
            tip.family,
            10.5 * scale,
            FontStyleBold.0,
            UnitPixel,
            &mut tip.font,
        ) != Status(0)
        {
            return None;
        }
        tip.pill_brush = solid_fill(argb(224, 0, 0, 0))?;
        tip.white_brush = solid_fill(argb(255, 255, 255, 255))?;
        tip.black_brush = solid_fill(argb(255, 0, 0, 0))?;
        tip.amber_brush = solid_fill(argb(255, 251, 191, 36))?;
        tip.dim_brush = solid_fill(argb(64, 255, 255, 255))?;

        if GdipCreateStringFormat(0, 0, &mut tip.format_left) != Status(0)
            || GdipCreateStringFormat(0, 0, &mut tip.format_center) != Status(0)
        {
            return None;
        }
        let _ = GdipSetStringFormatFlags(tip.format_left, StringFormatFlagsNoWrap.0);
        let _ = GdipSetStringFormatFlags(tip.format_center, StringFormatFlagsNoWrap.0);
        let _ = GdipSetStringFormatAlign(tip.format_left, StringAlignmentNear);
        let _ = GdipSetStringFormatAlign(tip.format_center, StringAlignmentCenter);
        let _ = GdipSetStringFormatLineAlign(tip.format_left, StringAlignmentCenter);
        let _ = GdipSetStringFormatLineAlign(tip.format_center, StringAlignmentCenter);

        Some(tip)
    }

    pub(crate) unsafe fn set_visible(&mut self, visible: bool) {
        if visible == self.visible {
            return;
        }
        self.visible = visible;
        if visible {
            let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
        } else {
            self.place_hit(None, false);
            let _ = ShowWindow(self.hwnd, SW_HIDE);
        }
    }

    pub(crate) unsafe fn raise(&self) {
        let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE;
        let _ = SetWindowPos(self.hwnd, HWND_TOPMOST, 0, 0, 0, 0, flags);
        if !self.hit_hwnd.0.is_null() {
            let _ = SetWindowPos(self.hit_hwnd, HWND_TOPMOST, 0, 0, 0, 0, flags);
        }
    }

    pub(crate) unsafe fn paint(&mut self, interrupted: bool, interrupt: bool) {
        let scale = self.scale;
        let n = (self.w as usize) * (self.h as usize) * 4;
        std::ptr::write_bytes(self.bits, 0, n);

        let label = if interrupted {
            "已接管"
        } else if interrupt {
            "CUA 正在控制这台电脑 · 点击已屏蔽"
        } else {
            "CUA 正在控制这台电脑"
        };
        let stop_text = "■ 停止代理";
        let resume_text = "▶ 继续代理";

        let pad_x = 12.0 * scale;
        let pad_right = 5.0 * scale;
        let gap = 8.0 * scale;
        let dot_d = 6.0 * scale;
        let pill_h = 26.0 * scale;
        let pill_y = 8.0 * scale;
        let btn_h = 19.0 * scale;

        let label_w = self.text_width(label);
        let active_button = if interrupted {
            Some(resume_text)
        } else if interrupt {
            Some(stop_text)
        } else {
            None
        };

        let button_w = active_button
            .map(|text| (self.text_width(text) + 22.0 * scale).max(54.0 * scale))
            .unwrap_or(0.0);
        let mut pill_w = pad_x + dot_d + gap + label_w + pad_right;
        if active_button.is_some() {
            pill_w += gap + button_w;
        }
        let pill_x = ((self.w as f32 - pill_w) / 2.0).max(2.0);
        let label_x = pill_x + pad_x + dot_d + gap;
        let dot_cx = pill_x + pad_x + dot_d / 2.0;
        let dot_cy = pill_y + pill_h / 2.0;
        let btn_x = label_x + label_w + gap;
        let btn_y = pill_y + (pill_h - btn_h) / 2.0;

        // Capsule background and its 1 px white .30 border.
        if let Some(path) = rounded_path(pill_x, pill_y, pill_w, pill_h, pill_h / 2.0) {
            let _ = GdipFillPath(self.graphics, self.pill_brush, path);
            if let Ok(pen) = pen(argb(77, 255, 255, 255), 1.0 * scale) {
                let _ = GdipDrawPath(self.graphics, pen, path);
                GdipDeletePen(pen);
            }
            GdipDeletePath(path);
        }

        // 6 px dot: white blinking 1.2 s while armed; amber steady when paused,
        // matching the child-session TipWindow alert state.
        let dot_brush = if interrupted {
            self.amber_brush
        } else if now_millis() % 1200 < 600 {
            self.white_brush
        } else {
            self.dim_brush
        };
        let _ = GdipFillEllipse(
            self.graphics,
            dot_brush,
            dot_cx - dot_d / 2.0,
            dot_cy - dot_d / 2.0,
            dot_d,
            dot_d,
        );

        // Single-line label. GDI+ is told not to wrap; width was measured with
        // the same format, so the capsule is sized to the actual glyphs.
        let label_rect = RectF {
            X: label_x,
            Y: pill_y,
            Width: label_w + 4.0,
            Height: pill_h,
        };
        draw_text(
            self.graphics,
            self.font,
            label,
            &label_rect,
            self.format_left,
            self.white_brush,
        );

        if let Some(text) = active_button {
            let is_resume = interrupted;
            if let Some(path) = rounded_path(btn_x, btn_y, button_w, btn_h, btn_h / 2.0) {
                let fill = if is_resume {
                    self.black_brush
                } else {
                    self.white_brush
                };
                let _ = GdipFillPath(self.graphics, fill, path);
                if is_resume {
                    if let Ok(pen) = pen(argb(128, 255, 255, 255), 1.0 * scale) {
                        let _ = GdipDrawPath(self.graphics, pen, path);
                        GdipDeletePen(pen);
                    }
                }
                GdipDeletePath(path);
            }
            let btn_rect = RectF {
                X: btn_x,
                Y: btn_y,
                Width: button_w,
                Height: btn_h,
            };
            let text_brush = if is_resume {
                self.white_brush
            } else {
                self.black_brush
            };
            draw_text(
                self.graphics,
                self.font,
                text,
                &btn_rect,
                self.format_center,
                text_brush,
            );
        }

        let _ = GdipFlush(self.graphics, FlushIntentionFlush);

        let button_rect = active_button.map(|_| {
            (
                btn_x.round() as i32,
                btn_y.round() as i32,
                button_w.round() as i32,
                btn_h.round() as i32,
            )
        });
        self.place_hit(button_rect, interrupted);

        let _ = GdiFlush();
        premultiply(self.bits, self.w as usize, self.h as usize);

        let dst = POINT {
            x: self.x,
            y: self.y,
        };
        let size = SIZE {
            cx: self.w,
            cy: self.h,
        };
        let src = POINT { x: 0, y: 0 };
        let blend = BLENDFUNCTION {
            BlendOp: 0,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: 1,
        };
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

    unsafe fn place_hit(&mut self, rect: Option<(i32, i32, i32, i32)>, paused: bool) {
        TIP_PAUSED.store(paused, Ordering::SeqCst);
        let screen_rect = rect.map(|(px, py, pw, ph)| {
            (
                self.x + px,
                self.y + py,
                self.x + px + pw.max(1),
                self.y + py + ph.max(1),
            )
        });
        if let Ok(mut guard) = TIP_HIT_SCREEN.lock() {
            *guard = screen_rect;
        }
        // The active button always gets a real 1/255-alpha hit window so the
        // press is consumed instead of falling through to the app underneath.
        // The down/up pair remembers whether the press began on "resume": after
        // a stop press the pill may swap its button under the still-held mouse,
        // and that mouse-up must not be mistaken for a resume.
        match screen_rect {
            Some((l, t, r, b)) => {
                if self.hit_rect != Some((l, t, r, b)) || !self.hit_shown {
                    let w = (r - l).max(1);
                    let h = (b - t).max(1);
                    let _ = SetWindowPos(self.hit_hwnd, HWND_TOPMOST, l, t, w, h, SWP_NOACTIVATE);
                    let _ = ShowWindow(self.hit_hwnd, SW_SHOWNOACTIVATE);
                }
                self.hit_rect = Some((l, t, r, b));
                self.hit_shown = true;
            }
            None => {
                if self.hit_shown {
                    let _ = ShowWindow(self.hit_hwnd, SW_HIDE);
                }
                self.hit_rect = None;
                self.hit_shown = false;
                HIT_DOWN.store(false, Ordering::SeqCst);
                HIT_DOWN_RESUME.store(false, Ordering::SeqCst);
                RESUME_PENDING.store(false, Ordering::SeqCst);
                STOP_PENDING.store(false, Ordering::SeqCst);
            }
        }
    }

    unsafe fn text_width(&self, text: &str) -> f32 {
        if text.is_empty() {
            return 0.0;
        }
        let layout = RectF {
            X: 0.0,
            Y: 0.0,
            Width: 2000.0,
            Height: 100.0,
        };
        let mut bounds = RectF::default();
        let units: Vec<u16> = text.encode_utf16().collect();
        let _ = GdipMeasureString(
            self.graphics,
            PCWSTR::from_raw(units.as_ptr()),
            units.len() as i32,
            self.font as *const GpFont,
            &layout,
            self.format_left as *const GpStringFormat,
            &mut bounds,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        );
        bounds.Width.max(0.0)
    }
}

impl Drop for TipWindow {
    fn drop(&mut self) {
        unsafe {
            TIP_PAUSED.store(false, Ordering::SeqCst);
            RESUME_PENDING.store(false, Ordering::SeqCst);
            STOP_PENDING.store(false, Ordering::SeqCst);
            if let Ok(mut guard) = TIP_HIT_SCREEN.lock() {
                *guard = None;
            }
            if !self.hit_hwnd.0.is_null() {
                let _ = DestroyWindow(self.hit_hwnd);
            }
            if !self.hwnd.0.is_null() {
                let _ = DestroyWindow(self.hwnd);
            }
            if !self.font.is_null() {
                GdipDeleteFont(self.font);
            }
            if !self.family.is_null() {
                GdipDeleteFontFamily(self.family);
            }
            if !self.format_left.is_null() {
                GdipDeleteStringFormat(self.format_left);
            }
            if !self.format_center.is_null() {
                GdipDeleteStringFormat(self.format_center);
            }
            for brush in [
                self.pill_brush,
                self.white_brush,
                self.black_brush,
                self.amber_brush,
                self.dim_brush,
            ] {
                if !brush.is_null() {
                    GdipDeleteBrush(brush);
                }
            }
            if !self.graphics.is_null() {
                GdipDeleteGraphics(self.graphics);
            }
            if !self.bmp.is_null() {
                GdipDisposeImage(self.bmp as *mut GpImage);
            }
            if !self.mem_dc.0.is_null() {
                if !self.old_bmp.0.is_null() {
                    let _ = SelectObject(self.mem_dc, self.old_bmp);
                }
                if !self.dib.0.is_null() {
                    let _ = DeleteObject(self.dib);
                }
                let _ = DeleteDC(self.mem_dc);
            }
        }
    }
}

unsafe fn ensure_class(hinstance: HINSTANCE) {
    register_class(BODY_CLASS_NAME, hinstance, Some(tip_wndproc));
    register_class(HIT_CLASS_NAME, hinstance, Some(hit_wndproc));
}

unsafe fn register_class(
    name: &str,
    hinstance: HINSTANCE,
    proc_: Option<unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT>,
) {
    let class_name: Vec<u16> = name.encode_utf16().collect();
    let wc = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        lpfnWndProc: proc_,
        hInstance: hinstance,
        lpszClassName: PCWSTR::from_raw(class_name.as_ptr()),
        ..Default::default()
    };
    let _ = RegisterClassExW(&wc);
}

unsafe extern "system" fn tip_wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    DefWindowProcW(hwnd, msg, wp, lp)
}

unsafe extern "system" fn hit_wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_LBUTTONDOWN => {
            HIT_DOWN.store(true, Ordering::SeqCst);
            HIT_DOWN_RESUME.store(TIP_PAUSED.load(Ordering::SeqCst), Ordering::SeqCst);
            if !TIP_PAUSED.load(Ordering::SeqCst) {
                STOP_PENDING.store(true, Ordering::SeqCst);
                crate::pointer::INTERRUPT_PENDING.store(true, Ordering::SeqCst);
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let started_on_resume = HIT_DOWN.swap(false, Ordering::SeqCst)
                && HIT_DOWN_RESUME.load(Ordering::SeqCst)
                && TIP_PAUSED.load(Ordering::SeqCst);
            HIT_DOWN_RESUME.store(false, Ordering::SeqCst);
            if started_on_resume {
                RESUME_PENDING.store(true, Ordering::SeqCst);
            }
            LRESULT(0)
        }
        WM_MOUSEACTIVATE => LRESULT(3), // MA_NOACTIVATE: the pill never steals focus
        WM_ERASEBKGND => LRESULT(1),
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

unsafe fn rounded_path(x: f32, y: f32, w: f32, h: f32, r: f32) -> Option<*mut GpPath> {
    if w <= 0.0 || h <= 0.0 {
        return None;
    }
    let d = (r * 2.0).min(w).min(h).max(1.0);
    let mut path: *mut GpPath = std::ptr::null_mut();
    if GdipCreatePath(FillModeAlternate, &mut path) != Status(0) {
        return None;
    }
    let _ = GdipAddPathArc(path, x, y, d, d, 180.0, 90.0);
    let _ = GdipAddPathArc(path, x + w - d, y, d, d, 270.0, 90.0);
    let _ = GdipAddPathArc(path, x + w - d, y + h - d, d, d, 0.0, 90.0);
    let _ = GdipAddPathArc(path, x, y + h - d, d, d, 90.0, 90.0);
    let _ = GdipClosePathFigure(path);
    Some(path)
}

unsafe fn solid_fill(color: u32) -> Option<*mut GpBrush> {
    let mut solid: *mut GpSolidFill = std::ptr::null_mut();
    if GdipCreateSolidFill(color, &mut solid) == Status(0) {
        Some(solid as *mut GpBrush)
    } else {
        None
    }
}

unsafe fn pen(color: u32, width: f32) -> Result<*mut GpPen, ()> {
    let mut result: *mut GpPen = std::ptr::null_mut();
    if GdipCreatePen1(color, width, UnitPixel, &mut result) == Status(0) {
        Ok(result)
    } else {
        Err(())
    }
}

unsafe fn draw_text(
    graphics: *mut GpGraphics,
    font: *mut GpFont,
    text: &str,
    rect: &RectF,
    format: *mut GpStringFormat,
    brush: *mut GpBrush,
) {
    if text.is_empty() {
        return;
    }
    let units: Vec<u16> = text.encode_utf16().collect();
    let _ = GdipDrawString(
        graphics,
        PCWSTR::from_raw(units.as_ptr()),
        units.len() as i32,
        font,
        rect,
        format,
        brush,
    );
}

/// GDI+ writes straight (non-premultiplied) ARGB into the DIB; layered windows
/// consume premultiplied pixels. Doing this once per frame is cheaper than the
/// black fringes and additive text glow produced by feeding straight alpha.
unsafe fn premultiply(bits: *mut u8, w: usize, h: usize) {
    let count = w * h;
    for i in 0..count {
        let o = i * 4;
        let a = *bits.add(o + 3) as u32;
        if a == 255 {
            continue;
        }
        if a == 0 {
            *bits.add(o) = 0;
            *bits.add(o + 1) = 0;
            *bits.add(o + 2) = 0;
            continue;
        }
        *bits.add(o) = ((*bits.add(o) as u32 * a) / 255) as u8;
        *bits.add(o + 1) = ((*bits.add(o + 1) as u32 * a) / 255) as u8;
        *bits.add(o + 2) = ((*bits.add(o + 2) as u32 * a) / 255) as u8;
    }
}

fn now_millis() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn argb(a: u8, r: u8, g: u8, b: u8) -> u32 {
    ((a as u32) << 24) | ((r as u32) << 16) | ((g as u32) << 8) | (b as u32)
}



