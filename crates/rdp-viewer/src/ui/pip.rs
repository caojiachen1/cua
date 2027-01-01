//! Passive picture-in-picture. The caption is an owned, non-activating
//! window, so showing it never resizes the video or moves its input surface.
use super::*;
use windows::Win32::UI::WindowsAndMessaging::{
    GetWindow, WindowFromPoint, GW_OWNER, SWP_SHOWWINDOW, WS_EX_TOOLWINDOW,
};

#[derive(Default)]
pub(super) struct HoverBar {
    pub(super) hwnd: HWND,
    hover: Option<HeaderAction>,
    pub(super) pressed: Option<HeaderAction>,
}

impl HoverBar {
    fn create(owner: HWND) -> Option<HWND> {
        unsafe {
            let instance = HINSTANCE(GetModuleHandleW(None).ok()?.0);
            let class = w!("CuaViewerPipCaption");
            let wc = WNDCLASSW {
                style: CS_HREDRAW | CS_VREDRAW | CS_DBLCLKS,
                lpfnWndProc: Some(bar_proc),
                hInstance: instance,
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                lpszClassName: class,
                ..Default::default()
            };
            // The class can already exist if a second viewer is opened.
            RegisterClassW(&wc);
            CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                class,
                w!(""),
                WS_POPUP,
                0,
                0,
                0,
                0,
                owner,
                None,
                instance,
                None,
            )
            .ok()
        }
    }

    pub(super) fn visible(&self) -> bool {
        !self.hwnd.is_invalid() && unsafe { IsWindowVisible(self.hwnd).as_bool() }
    }

    pub(super) fn hide(&mut self) {
        self.hover = None;
        self.pressed = None;
        if self.visible() {
            let _ = unsafe { ShowWindow(self.hwnd, SW_HIDE) };
        }
    }

    fn hit(&self, point: POINT, scale: f32) -> Option<HeaderAction> {
        let mut rect = RECT::default();
        unsafe { GetClientRect(self.hwnd, &mut rect) }.ok()?;
        buttons(rect.right, rect.bottom, scale)
            .into_iter()
            .find_map(|(action, r, _)| {
                (point.x >= r.left && point.x < r.right && point.y >= r.top && point.y < r.bottom)
                    .then_some(action)
            })
    }

    pub(super) fn released_action(
        &self,
        scale: f32,
        release: Option<(HWND, LPARAM)>,
    ) -> Option<HeaderAction> {
        let pressed = self.pressed?;
        let mut point = POINT::default();
        unsafe {
            if let Some((source, lp)) = release {
                point.x = lp.0 as i16 as i32;
                point.y = (lp.0 >> 16) as i16 as i32;
                if !ClientToScreen(source, &mut point).as_bool() {
                    return None;
                }
            } else {
                // Background capture can miss the release outside the owner.
                GetCursorPos(&mut point).ok()?;
            }
            if !ScreenToClient(self.hwnd, &mut point).as_bool() {
                return None;
            }
        }
        (self.hit(point, scale) == Some(pressed)).then_some(pressed)
    }

    fn set_hover(&mut self, hover: Option<HeaderAction>) {
        if self.hover != hover {
            self.hover = hover;
            let _ = unsafe { InvalidateRect(self.hwnd, None, false) };
        }
    }
}

impl ViewerApp {
    pub(super) fn is_pip(&self) -> bool {
        !self.is_fullscreen
            && !self.settings_inline
            && self.args.read_only
            && !unsafe { IsZoomed(self.hwnd).as_bool() }
    }

    pub(super) fn remember_pip_bounds(&mut self) {
        unsafe {
            if !IsZoomed(self.hwnd).as_bool() && !IsIconic(self.hwnd).as_bool() {
                let mut rect = RECT::default();
                if GetWindowRect(self.hwnd, &mut rect).is_ok() {
                    self.pip_bounds = Some(rect);
                }
            }
        }
    }

    pub(super) fn restore_for_drag(&mut self, maximized: RECT, x: i32, y: i32, point: POINT) {
        // Keep the same horizontal fraction of the title under the pointer.
        // SW_RESTORE alone cannot position a custom popup like a native frame.
        self.observe();
        self.perform_header_action(HeaderAction::Maximize);
        let mut restored = RECT::default();
        unsafe {
            if GetWindowRect(self.hwnd, &mut restored).is_err() || IsZoomed(self.hwnd).as_bool() {
                self.cancel_resize();
                return;
            }
            let rect = drag_bounds(maximized, restored, x, y, point, self.s(HEADER_H));
            let _ = SetWindowPos(
                self.hwnd,
                None,
                rect.left,
                rect.top,
                0,
                0,
                SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
            let _ = SetCapture(self.hwnd);
            self.resize_hit = Some(HTCAPTION);
            self.resize_origin = Some((point.x, point.y, rect));
            self.drag_started = true;
            self.show_pip_bar();
        }
    }

    pub(super) fn show_pip_bar(&mut self) {
        if !self.is_pip() || self.pip_bar.visible() {
            return;
        }
        if self.pip_bar.hwnd.is_invalid() {
            let Some(hwnd) = HoverBar::create(self.hwnd) else {
                return;
            };
            self.pip_bar.hwnd = hwnd;
        }
        self.place_bar();
    }

    pub(super) fn position_pip_bar(&mut self) {
        if self.pip_bar.visible() {
            self.place_bar();
        }
    }

    fn place_bar(&mut self) {
        unsafe {
            if !self.is_pip()
                || IsIconic(self.hwnd).as_bool()
                || !IsWindowVisible(self.hwnd).as_bool()
            {
                self.pip_bar.hide();
                return;
            }
            let mut rect = RECT::default();
            if GetWindowRect(self.hwnd, &mut rect).is_err() {
                return;
            }
            let bar = bar_bounds(rect, monitor_work_area(rect), self.s(HEADER_H), self.s(8));
            let _ = SetWindowPos(
                self.pip_bar.hwnd,
                None,
                bar.left,
                bar.top,
                bar.right - bar.left,
                bar.bottom - bar.top,
                SWP_NOACTIVATE | SWP_NOZORDER | SWP_SHOWWINDOW,
            );
        }
    }

    pub(super) fn check_pip_hover(&mut self) {
        // WM_MOUSELEAVE also fires when crossing the sizing border between
        // the picture and its caption. Treat both HWNDs as one hover area.
        if !self.pip_bar.visible() || self.resizing() {
            return;
        }
        unsafe {
            let mut point = POINT::default();
            if GetCursorPos(&mut point).is_err() {
                return;
            }
            let under = WindowFromPoint(point);
            if under == self.hwnd {
                self.pip_bar.set_hover(None);
            } else if under != self.pip_bar.hwnd {
                self.pip_bar.hide();
            }
        }
    }

    fn paint_bar(&self, dc: HDC, rect: RECT) {
        let items = buttons(rect.right, rect.bottom, self.ui_scale);
        fill(dc, rect, rgb(12, 12, 12));
        let title_right = items[0].1.left - self.s(6);
        let title = if title_right >= self.s(138) {
            "子会话  ·  只读观察"
        } else {
            "只读观察"
        };
        draw_text(
            dc,
            title,
            RECT {
                left: self.s(12),
                right: title_right,
                ..rect
            },
            self.font_small,
            rgb(214, 214, 214),
        );
        for (action, r, label) in items {
            let hovered = self.pip_bar.hover == Some(action);
            match action {
                HeaderAction::Pin | HeaderAction::Settings | HeaderAction::TakeControl => {
                    let pinned = action == HeaderAction::Pin && self.always_on_top;
                    draw_fluent_button(
                        dc,
                        r,
                        if pinned { "已置顶" } else { label },
                        self.font_small,
                        pinned,
                        hovered,
                        false,
                        self.s(5),
                    );
                }
                _ => draw_caption_button(
                    dc,
                    r,
                    label,
                    self.font_icon,
                    hovered,
                    action == HeaderAction::Close,
                ),
            }
        }
    }
}

fn bar_bounds(r: RECT, work: RECT, height: i32, edge: i32) -> RECT {
    if r.top - height >= work.top {
        RECT {
            top: r.top - height,
            bottom: r.top,
            ..r
        }
    } else {
        // Near the top of a monitor the floating caption goes inside, with
        // all four resize grips still accessible.
        let top = r.top.max(work.top) + edge;
        RECT {
            left: r.left + edge,
            top,
            right: r.right - edge,
            bottom: top + height,
        }
    }
}

fn drag_bounds(max: RECT, restored: RECT, x: i32, y: i32, p: POINT, height: i32) -> RECT {
    let w = restored.right - restored.left;
    let h = restored.bottom - restored.top;
    let fraction = ((x - max.left) as f64 / (max.right - max.left).max(1) as f64).clamp(0.0, 1.0);
    let left = p.x - (fraction * w as f64).round() as i32;
    let top = p.y - (y - max.top).clamp(0, height) + height;
    RECT {
        left,
        top,
        right: left + w,
        bottom: top + h,
    }
}

fn buttons(width: i32, height: i32, scale: f32) -> Vec<(HeaderAction, RECT, &'static str)> {
    let s = |v: i32| (v as f32 * scale).round() as i32;
    let mut right = width;
    let mut items = Vec::with_capacity(6);
    for (action, label) in [
        (HeaderAction::Close, "\u{E8BB}"),
        (HeaderAction::Maximize, "\u{E922}"),
        (HeaderAction::Minimize, "\u{E921}"),
    ] {
        let left = right - s(36);
        items.push((
            action,
            RECT {
                left,
                top: 0,
                right,
                bottom: height,
            },
            label,
        ));
        right = left;
    }
    right -= s(4);
    for (action, label) in [
        (HeaderAction::Settings, "设置"),
        (HeaderAction::TakeControl, "接管"),
        (HeaderAction::Pin, "置顶"),
    ] {
        let left = right - s(46);
        items.push((
            action,
            RECT {
                left,
                top: s(4),
                right,
                bottom: height - s(4),
            },
            label,
        ));
        right = left - s(4);
    }
    items.reverse();
    items
}

unsafe extern "system" fn bar_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_MOUSEACTIVATE {
        return LRESULT(MA_NOACTIVATE as isize);
    }
    let Some(app) = GetWindow(hwnd, GW_OWNER).ok().and_then(app_from_window) else {
        return DefWindowProcW(hwnd, msg, wp, lp);
    };
    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut ps);
            let mut rect = RECT::default();
            let _ = GetClientRect(hwnd, &mut rect);
            app.paint_bar(dc, rect);
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_MOUSEMOVE | WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
            let point = POINT {
                x: lp.0 as i16 as i32,
                y: (lp.0 >> 16) as i16 as i32,
            };
            let hit = app.pip_bar.hit(point, app.ui_scale);
            if msg == WM_LBUTTONDOWN {
                // The owner captures the entire gesture. Even a button is a
                // drag handle until released over the same button.
                app.begin_resize(HTCAPTION);
                app.pip_bar.pressed = hit;
            } else if msg == WM_LBUTTONDBLCLK && hit.is_none() {
                app.perform_header_action(HeaderAction::Maximize);
            } else if !app.resizing() {
                app.pip_bar.set_hover(hit);
            }
            LRESULT(0)
        }
        WM_LBUTTONUP if app.resizing() => {
            app.finish_resize(Some((hwnd, lp)));
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn caption_above_picture_and_inset_near_monitor_top() {
        let work = RECT {
            left: -1920,
            top: -100,
            right: 0,
            bottom: 940,
        };
        let picture = RECT {
            left: -900,
            top: 200,
            right: -100,
            bottom: 650,
        };
        let bar = bar_bounds(picture, work, 48, 12);
        assert_eq!(
            (bar.left, bar.top, bar.right, bar.bottom),
            (-900, 152, -100, 200)
        );
        let bar = bar_bounds(
            RECT {
                top: -93,
                ..picture
            },
            work,
            48,
            12,
        );
        assert_eq!(
            (bar.left, bar.top, bar.right, bar.bottom),
            (-888, -81, -112, -33)
        );
        for scale in [1.0, 1.25, 1.5, 2.0, 2.5] {
            let width = ((MIN_CLIENT_W - 16) as f32 * scale).round() as i32;
            let height = (HEADER_H as f32 * scale).round() as i32;
            let items = buttons(width, height, scale);
            assert!(items[0].1.left >= (80.0 * scale) as i32);
            assert!(items
                .windows(2)
                .all(|pair| pair[0].1.right <= pair[1].1.left));
            assert_eq!(items.last().unwrap().1.right, width);
        }
    }

    #[test]
    fn drag_restore_keeps_pointer_anchor_and_size() {
        let max = RECT {
            left: -1920,
            top: 0,
            right: 0,
            bottom: 1080,
        };
        let old = RECT {
            left: 100,
            top: 50,
            right: 900,
            bottom: 500,
        };
        let next = drag_bounds(max, old, -480, 18, POINT { x: -400, y: 160 }, 48);
        assert_eq!(
            (next.left, next.top, next.right, next.bottom),
            (-1000, 190, -200, 640)
        );
    }
}
