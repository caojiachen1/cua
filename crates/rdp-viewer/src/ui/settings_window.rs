//! A modeless settings window for the restored viewer. It shares the panel's
//! drawing and actions but owns its placement, input and repaint cycle.
use super::*;
use windows::Win32::Graphics::Gdi::StretchBlt;
use windows::Win32::UI::WindowsAndMessaging::{GetWindow, GW_OWNER, WS_EX_TOOLWINDOW};

impl ViewerApp {
    pub(super) fn settings_visible(&self) -> bool {
        self.settings_inline || !self.settings_window.is_invalid()
    }

    pub(super) fn settings_owner(&self) -> HWND {
        if self.settings_window.is_invalid() {
            self.hwnd
        } else {
            self.settings_window
        }
    }

    pub(super) fn repaint_settings_window(&self) {
        if !self.settings_window.is_invalid() {
            let _ = unsafe { InvalidateRect(self.settings_window, None, false) };
        }
    }

    pub(super) fn show_settings_window(&mut self) -> Result<()> {
        unsafe {
            let instance = HINSTANCE(GetModuleHandleW(None)?.0);
            let class = w!("CuaViewerSettingsWindow");
            let wc = WNDCLASSW {
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(settings_proc),
                hInstance: instance,
                hCursor: LoadCursorW(None, IDC_ARROW)?,
                lpszClassName: class,
                ..Default::default()
            };
            RegisterClassW(&wc);
            let mut owner = RECT::default();
            GetWindowRect(self.hwnd, &mut owner)?;
            let work = monitor_work_area(owner);
            let bounds = placement(work, owner, self.ui_scale);
            let hwnd = CreateWindowExW(
                WS_EX_TOOLWINDOW,
                class,
                w!("CUA · 子会话设置"),
                WS_POPUP | WS_SYSMENU,
                bounds.left,
                bounds.top,
                bounds.right - bounds.left,
                bounds.bottom - bounds.top,
                self.hwnd,
                None,
                instance,
                None,
            )?;
            self.settings_window = hwnd;
            set_dark_titlebar(hwnd);
            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = SetForegroundWindow(hwnd);
        }
        Ok(())
    }

    // The viewer's fonts are sized for its own monitor. Use the same logical
    // surface for rendering and hit testing even if this window changes DPI.
    fn panel_surface(&self) -> RECT {
        RECT {
            left: 0,
            top: 0,
            right: self.s(SETTINGS_W),
            bottom: self.s(SETTINGS_H),
        }
    }

    fn window_action(&self, client: RECT, pt: POINT) -> Option<SettingsAction> {
        let panel = self.panel_surface();
        self.settings_panel_hit(
            panel,
            pt.x * panel.right / client.right.max(1),
            pt.y * panel.bottom / client.bottom.max(1),
        )
    }

    unsafe fn paint_settings_window(&self, dc: HDC, client: RECT) {
        let panel = self.panel_surface();
        let mem = CreateCompatibleDC(dc);
        let bitmap = CreateCompatibleBitmap(dc, panel.right, panel.bottom);
        let old = SelectObject(mem, HGDIOBJ(bitmap.0));
        fill(mem, panel, rgb(8, 8, 8));
        self.draw_settings(mem, panel);
        if panel == client {
            let _ = BitBlt(dc, 0, 0, client.right, client.bottom, mem, 0, 0, SRCCOPY);
        } else {
            let _ = SetStretchBltMode(dc, HALFTONE);
            let _ = StretchBlt(
                dc,
                0,
                0,
                client.right,
                client.bottom,
                mem,
                0,
                0,
                panel.right,
                panel.bottom,
                SRCCOPY,
            );
        }
        let _ = SelectObject(mem, old);
        let _ = DeleteObject(HGDIOBJ(bitmap.0));
        let _ = DeleteDC(mem);
    }
}

fn placement(work: RECT, owner: RECT, scale: f32) -> RECT {
    let available_w = (work.right - work.left).max(1);
    let available_h = (work.bottom - work.top).max(1);
    let mut scale = scale
        .min(available_w as f32 / SETTINGS_W as f32)
        .min(available_h as f32 / SETTINGS_H as f32);
    // Prefer a small reduction over covering the preview when the viewer
    // sits near the center of the monitor.
    let horizontal = (owner.left - work.left).max(work.right - owner.right);
    let vertical = (owner.top - work.top).max(work.bottom - owner.bottom);
    let adjacent = (horizontal as f32 / (SETTINGS_W + 12) as f32)
        .max(vertical as f32 / (SETTINGS_H + 12) as f32);
    if adjacent >= scale * 0.85 {
        scale = scale.min(adjacent);
    }
    let dip = |v: i32| (v as f32 * scale).round() as i32;
    let (w, h, gap) = (
        dip(SETTINGS_W),
        dip(SETTINGS_H),
        (12.0 * scale).floor() as i32,
    );
    let left = if owner.left - gap - w >= work.left {
        owner.left - gap - w
    } else if owner.right + gap + w <= work.right {
        owner.right + gap
    } else if vertical >= h + gap {
        (owner.left + owner.right - w) / 2
    } else if owner.left - work.left >= work.right - owner.right {
        work.left
    } else {
        work.right - w
    }
    .clamp(work.left, work.right - w);
    let top = if horizontal < w + gap && owner.top - gap - h >= work.top {
        owner.top - gap - h
    } else if horizontal < w + gap && owner.bottom + gap + h <= work.bottom {
        owner.bottom + gap
    } else {
        (owner.top + owner.bottom - h) / 2
    }
    .clamp(work.top, work.bottom - h);
    RECT {
        left,
        top,
        right: left + w,
        bottom: top + h,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_fit_work_area_and_leave_room_for_the_preview() {
        let work = RECT {
            left: 0,
            top: 0,
            right: 2560,
            bottom: 1368,
        };
        for (x, y) in [(1024, 439), (0, 0), (1984, 1002)] {
            let pip = RECT {
                left: x,
                top: y,
                right: x + 540,
                bottom: y + 330,
            };
            let settings = placement(work, pip, 1.5);
            assert_eq!(intersect(work, settings), settings);
            assert!(!intersects(pip, settings));
        }
        let small = RECT {
            left: -800,
            top: 0,
            right: 0,
            bottom: 480,
        };
        let settings = placement(small, small, 2.0);
        assert_eq!(intersect(small, settings), settings);
    }
}

unsafe extern "system" fn settings_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let Some(app) = GetWindow(hwnd, GW_OWNER).ok().and_then(app_from_window) else {
        return DefWindowProcW(hwnd, msg, wp, lp);
    };
    let mut client = RECT::default();
    let _ = GetClientRect(hwnd, &mut client);
    let mut point = POINT {
        x: lp.0 as i16 as i32,
        y: (lp.0 >> 16) as i16 as i32,
    };
    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut ps);
            app.paint_settings_window(dc, client);
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_NCHITTEST => {
            let _ = ScreenToClient(hwnd, &mut point);
            if point.y >= 0
                && point.y * SETTINGS_H < 42 * client.bottom
                && app.window_action(client, point).is_none()
            {
                return LRESULT(HTCAPTION as isize);
            }
            LRESULT(HTCLIENT as isize)
        }
        WM_MOUSEMOVE => {
            let hit = app.window_action(client, point);
            if hit != app.settings_hover {
                app.settings_hover = hit;
                app.repaint_settings_window();
            }
            let mut track = TRACKMOUSEEVENT {
                cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: hwnd,
                dwHoverTime: 0,
            };
            let _ = TrackMouseEvent(&mut track);
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            app.settings_hover = None;
            app.repaint_settings_window();
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            if let Some(action) = app.window_action(client, point) {
                app.apply_settings_action(action);
            }
            LRESULT(0)
        }
        WM_KEYDOWN if wp.0 == VK_ESCAPE.0 as usize => {
            app.set_settings_open(false);
            LRESULT(0)
        }
        WM_CLOSE => {
            app.set_settings_open(false);
            LRESULT(0)
        }
        WM_NCDESTROY => {
            if app.settings_window == hwnd {
                app.settings_window = HWND::default();
            }
            DefWindowProcW(hwnd, msg, wp, lp)
        }
        WM_DPICHANGED if lp.0 != 0 => {
            let r = *(lp.0 as *const RECT);
            let work = monitor_work_area(r);
            let size = placement(work, r, (wp.0 & 0xffff) as f32 / 96.0);
            let (w, h) = (size.right - size.left, size.bottom - size.top);
            let _ = SetWindowPos(
                hwnd,
                None,
                r.left.clamp(work.left, work.right - w),
                r.top.clamp(work.top, work.bottom - h),
                w,
                h,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}
