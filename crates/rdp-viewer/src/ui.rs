use std::collections::HashSet;
use std::ffi::c_void;
use std::mem::size_of;
use std::ptr;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use ironrdp_pdu::input::fast_path::{FastPathInputEvent, KeyboardFlags};
use ironrdp_pdu::input::mouse::{MousePdu, PointerFlags};
use tracing::info;
use windows::Win32::Foundation::{
    COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM,
};
use windows::Win32::Graphics::Dwm::{
    DWM_WINDOW_CORNER_PREFERENCE, DWMWA_BORDER_COLOR, DWMWA_CAPTION_COLOR,
    DWMWA_TEXT_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE,
    DWMWCP_ROUND, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, AlphaBlend, BLENDFUNCTION, BeginPaint, BI_RGB, BITMAPINFO,
    BITMAPINFOHEADER, BitBlt, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, COLORONCOLOR,
    ClientToScreen, CreateCompatibleBitmap,
    CreateCompatibleDC, CreateDIBSection, CreateFontW, CreateRoundRectRgn, CreateSolidBrush,
    DEFAULT_CHARSET, DEFAULT_PITCH, DIB_RGB_COLORS, DeleteDC, DeleteObject, DrawTextW, EndPaint,
    FF_DONTCARE, FW_NORMAL, FW_SEMIBOLD, FillRect, FillRgn, FrameRgn, GetMonitorInfoW, HALFTONE,
    HBRUSH, HDC, HFONT, HGDIOBJ, HBITMAP, InvalidateRect, IntersectClipRect,
    MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow, OUT_DEFAULT_PRECIS,
    PAINTSTRUCT, SRCCOPY, SaveDC, RestoreDC,
    SelectObject, SetBkMode, SetStretchBltMode, SetTextColor, StretchDIBits, TRANSPARENT,
    ScreenToClient, UpdateWindow,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForWindow,
    SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, MapVirtualKeyW, ReleaseCapture, SetFocus, MAPVK_VK_TO_VSC_EX, VK_CONTROL,
    VK_ESCAPE, VK_F11, VK_F4, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, CREATESTRUCTW, CS_DBLCLKS, CS_HREDRAW, CS_VREDRAW, DefWindowProcW,
    DestroyWindow, DispatchMessageW, DI_NORMAL, DrawIconEx, GWLP_USERDATA,
    GetClientRect, GetMessageW, GetSystemMetrics, GetWindowRect,
    GetWindowLongPtrW, GetCursorPos, GWL_STYLE, HCURSOR, HICON, HTCLIENT, HTCAPTION,
    HTBOTTOM, HTBOTTOMLEFT, HTBOTTOMRIGHT, HTLEFT, HTRIGHT, HTTOP, HTTOPLEFT, HTTOPRIGHT,
    HWND_NOTOPMOST,
    HWND_TOP, HWND_TOPMOST, ICON_BIG, IsZoomed,
    ICON_SMALL, IDC_ARROW, IMAGE_ICON, KillTimer, LR_SHARED, LoadCursorW, LoadImageW,
    MINMAXINFO, MSG, PostMessageW, PostQuitMessage, RegisterClassW,
    SM_CXICON, SM_CXSCREEN, SM_CXSMICON,
    SM_CYSCREEN, SPI_GETWORKAREA, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
    SWP_NOZORDER, SW_MAXIMIZE, SW_MINIMIZE, SW_RESTORE, SW_SHOW,
    SendMessageW, SetCursor, SetTimer, SetWindowLongPtrW, SetWindowPos, ShowWindow,
    SystemParametersInfoW, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, TranslateMessage, WM_CLOSE,
    WM_CREATE, WM_DESTROY, WM_DPICHANGED,
    WM_ERASEBKGND, WM_GETMINMAXINFO, WM_KEYDOWN, WM_KEYUP, WM_KILLFOCUS, WM_LBUTTONDOWN,
    WM_LBUTTONDBLCLK, WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEACTIVATE,
    WM_MOUSEMOVE, WM_MOUSEWHEEL,
    WM_NCCREATE, WM_NCDESTROY, WM_NCCALCSIZE, WM_NCHITTEST, WM_NCLBUTTONDOWN, WM_PAINT,
    WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SETCURSOR, WM_SETICON,
    WM_SIZE, WM_SYSKEYDOWN, WM_SYSKEYUP, WM_TIMER, WINDOW_EX_STYLE, WINDOW_STYLE, WNDCLASSW,
    WS_MAXIMIZEBOX, WS_MINIMIZEBOX, WS_POPUP, WS_SYSMENU, WS_THICKFRAME, WS_VISIBLE,
};
use windows::core::{PCWSTR, w};

use crate::childsession::{
    ChildCredential, PipeCloser, create_child_session_transport, load_child_credential,
    open_child_session_pipe,
};
use crate::appfocus::AppFocusWatcher;
use crate::rdp::{DirtyRect, FocusRect, Frame, InputCommand, RdpEvent, RdpHandle};

pub const APP_TITLE: &str = "CUA Local Session";

fn windowed_style() -> WINDOW_STYLE {
    WS_POPUP | WS_THICKFRAME | WS_MINIMIZEBOX | WS_MAXIMIZEBOX | WS_SYSMENU
}

const HEADER_H: i32 = 64;
const FOOTER_H: i32 = 28;
const CONTENT_CHROME_H: i32 = HEADER_H + FOOTER_H;
const MIN_CLIENT_W: i32 = 900;
const MIN_CLIENT_H: i32 = 500;

#[derive(Clone, Debug)]
pub struct Args {
    pub width: u16,
    pub height: u16,
    pub title: String,
    pub pipe: Option<Vec<u16>>,
    pub username: Option<String>,
    pub password: Option<String>,
    pub domain: Option<String>,
    pub read_only: bool,
}

impl Args {
    pub fn parse() -> Result<Self> {
        let mut args = Self {
            width: 1280,
            height: 800,
            title: APP_TITLE.to_owned(),
            pipe: None,
            username: None,
            password: None,
            domain: None,
            read_only: false,
        };

        let mut iter = std::env::args().skip(1);
        while let Some(arg) = iter.next() {
            match arg.as_str() {
                "--width" => {
                    args.width = iter
                        .next()
                        .context("missing value for --width")?
                        .parse()
                        .context("invalid --width")?;
                }
                "--height" => {
                    args.height = iter
                        .next()
                        .context("missing value for --height")?
                        .parse()
                        .context("invalid --height")?;
                }
                "--title" => {
                    args.title = iter.next().context("missing value for --title")?;
                }
                "--pipe" => {
                    let path = iter.next().context("missing value for --pipe")?;
                    args.pipe = Some(path.encode_utf16().chain(std::iter::once(0)).collect());
                }
                "--username" => {
                    args.username = Some(iter.next().context("missing value for --username")?);
                }
                "--password" => {
                    args.password = Some(iter.next().context("missing value for --password")?);
                }
                "--domain" => {
                    args.domain = Some(iter.next().context("missing value for --domain")?);
                }
                "--read-only" => {
                    args.read_only = true;
                }
                "--help" | "-h" => {
                    println!(
                        "{APP_TITLE}\n\n\
                         --width <px>       remote desktop width (default 1280)\n\
                         --height <px>      remote desktop height (default 800)\n\
                         --title <text>     window title\n\
                         --pipe <path>      attach to an existing child-session pipe\n\
                         --username <name>  override child-session credential\n\
                         --password <pass>  override child-session credential\n\
                         --domain <domain>  override credential domain\n\
                         --read-only        observe without sending mouse or keyboard"
                    );
                    std::process::exit(0);
                }
                other => bail!("unknown argument: {other}"),
            }
        }

        if args.width < 640 || args.height < 480 {
            bail!("desktop size must be at least 640x480");
        }
        Ok(args)
    }

    fn credential(&self) -> Option<ChildCredential> {
        if let Some(username) = &self.username {
            Some(ChildCredential {
                username: username.clone(),
                password: self.password.clone().unwrap_or_default(),
                domain: self.domain.clone(),
            })
        } else {
            load_child_credential().map(|mut credential| {
                if self.password.is_some() {
                    credential.password = self.password.clone().unwrap_or_default();
                }
                if self.domain.is_some() {
                    credential.domain = self.domain.clone();
                }
                credential
            })
        }
    }
}

pub fn run(args: Args) -> Result<()> {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }

    let window_width = args.width as i32;
    let window_height = args.height as i32;
    let app = Box::new(ViewerApp::new(args));
    let app_ptr = Box::into_raw(app);

    unsafe {
        let module = GetModuleHandleW(None).context("GetModuleHandleW")?;
        let instance = HINSTANCE(module.0);
        let class_name = w!("CuaRdpViewerWindow");
        let wc = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW | CS_DBLCLKS,
            lpfnWndProc: Some(wndproc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: instance,
            hIcon: app_icon(instance, 0),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hbrBackground: HBRUSH(ptr::null_mut()),
            lpszMenuName: PCWSTR::null(),
            lpszClassName: class_name,
        };
        if RegisterClassW(&wc) == 0 {
            let _ = Box::from_raw(app_ptr);
            return Err(anyhow!("RegisterClassW failed"));
        }

        let outer = RECT {
            left: 0,
            top: 0,
            right: window_width,
            bottom: window_height + CONTENT_CHROME_H,
        };
        let outer_width = (outer.right - outer.left).max(MIN_CLIENT_W);
        let outer_height = (outer.bottom - outer.top).max(MIN_CLIENT_H);

        let mut work = RECT::default();
        let _ = SystemParametersInfoW(
            SPI_GETWORKAREA,
            0,
            Some(&mut work as *mut _ as *mut c_void),
            Default::default(),
        );
        let work_width = (work.right - work.left).max(MIN_CLIENT_W);
        let work_height = (work.bottom - work.top).max(MIN_CLIENT_H);
        let fitted_width = outer_width.min(work_width);
        let fitted_height = outer_height.min(work_height);
        let x = work.left + (work_width - fitted_width) / 2;
        let y = work.top + (work_height - fitted_height) / 2;

        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0x0000_0100), // WS_EX_APPWINDOW: keep it in taskbar/Alt+Tab
            class_name,
            PCWSTR::from_raw(wide(&APP_TITLE).as_ptr()),
            windowed_style() | WS_VISIBLE,
            x,
            y,
            fitted_width,
            fitted_height,
            None,
            None,
            instance,
            Some(app_ptr as *const c_void),
        )
        .context("CreateWindowExW")?;

        let _ = ShowWindow(hwnd, SW_SHOW);
        if (*app_ptr).always_on_top {
            let _ = SetWindowPos(
                hwnd,
                HWND_TOPMOST,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
        }
        let _ = UpdateWindow(hwnd);

        let small_icon = app_icon(instance, GetSystemMetrics(SM_CXSMICON));
        let big_icon = app_icon(instance, GetSystemMetrics(SM_CXICON));
        if !small_icon.is_invalid() {
            SendMessageW(
                hwnd,
                WM_SETICON,
                WPARAM(ICON_SMALL as usize),
                LPARAM(small_icon.0 as isize),
            );
        }
        if !big_icon.is_invalid() {
            SendMessageW(
                hwnd,
                WM_SETICON,
                WPARAM(ICON_BIG as usize),
                LPARAM(big_icon.0 as isize),
            );
        }

        if let Some(app) = app_from_window(hwnd) {
            if let Err(error) = app.start_rdp() {
                app.set_error(format!("{error:#}"));
                let _ = InvalidateRect(hwnd, None, false);
            }
            let _ = SetTimer(hwnd, 1, 16, None);
        }

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    Ok(())
}

struct ViewerApp {
    hwnd: HWND,
    args: Args,
    event_tx: Sender<RdpEvent>,
    event_rx: Receiver<RdpEvent>,
    rdp: Option<RdpHandle>,
    closer: Option<PipeCloser>,
    frame: Option<Frame>,
    status: String,
    error: Option<String>,
    connected: bool,
    fps: f32,
    last_fps_at: Instant,
    frames_since: u32,
    dpi: u32,
    font_title: HFONT,
    font_body: HFONT,
    font_small: HFONT,
    font_tiny: HFONT,
    back_dc: HDC,
    back_bmp: HBITMAP,
    back_old: HGDIOBJ,
    back_width: i32,
    back_height: i32,
    pressed_keys: HashSet<u16>,
    last_mouse: Option<(u16, u16)>,
    pointer_bitmap: Option<Arc<ironrdp_graphics::pointer::DecodedPointer>>,
    pointer_dc: HDC,
    pointer_bmp: HBITMAP,
    pointer_old: HGDIOBJ,
    pointer_cache_w: i32,
    pointer_cache_h: i32,
    cursor_rect: Option<RECT>,
    pointer_visible: bool,
    pointer_known: bool,
    pointer_x: u16,
    pointer_y: u16,
    left_down: bool,
    right_down: bool,
    middle_down: bool,
    always_on_top: bool,
    app_mode: bool,
    app_focus: Option<FocusRect>,
    app_watcher: Option<AppFocusWatcher>,
    app_message: Option<String>,
    app_error: Option<String>,
    hover_action: Option<HeaderAction>,
    settings_open: bool,
    settings_hover: Option<SettingsAction>,
    is_fullscreen: bool,
    windowed_rect: RECT,
    windowed_style: u32,
    started_at: Instant,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HeaderAction {
    TakeControl,
    Pin,
    AppOnly,
    Fit,
    Settings,
    Minimize,
    Maximize,
    Close,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SettingsAction {
    Control,
    Pin,
    AppOnly,
    Fit,
    Fullscreen,
    Reconnect,
    Close,
    Dismiss,
}

impl ViewerApp {
    fn new(args: Args) -> Self {
        let (event_tx, event_rx) = mpsc::channel();
        Self {
            hwnd: HWND::default(),
            args,
            event_tx,
            event_rx,
            rdp: None,
            closer: None,
            frame: None,
            status: "Starting local child session".to_owned(),
            error: None,
            connected: false,
            fps: 0.0,
            last_fps_at: Instant::now(),
            frames_since: 0,
            dpi: 96,
            font_title: HFONT(ptr::null_mut()),
            font_body: HFONT(ptr::null_mut()),
            font_small: HFONT(ptr::null_mut()),
            font_tiny: HFONT(ptr::null_mut()),
            back_dc: HDC(ptr::null_mut()),
            back_bmp: HBITMAP(ptr::null_mut()),
            back_old: HGDIOBJ(ptr::null_mut()),
            back_width: 0,
            back_height: 0,
            pressed_keys: HashSet::new(),
            last_mouse: None,
            pointer_bitmap: None,
            pointer_dc: HDC(ptr::null_mut()),
            pointer_bmp: HBITMAP(ptr::null_mut()),
            pointer_old: HGDIOBJ(ptr::null_mut()),
            pointer_cache_w: 0,
            pointer_cache_h: 0,
            cursor_rect: None,
            pointer_visible: false,
            pointer_known: false,
            pointer_x: 0,
            pointer_y: 0,
            left_down: false,
            right_down: false,
            middle_down: false,
            always_on_top: true,
            app_mode: false,
            app_focus: None,
            app_watcher: None,
            app_message: None,
            app_error: None,
            hover_action: None,
            settings_open: false,
            settings_hover: None,
            is_fullscreen: false,
            windowed_rect: RECT::default(),
            windowed_style: windowed_style().0,
            started_at: Instant::now(),
        }
    }

    fn start_rdp(&mut self) -> Result<()> {
        let credential = self
            .args
            .credential()
            .ok_or_else(|| anyhow!("no child-session credential found; pass --username/--password"))?;
        if std::env::var_os("CUA_CREATE_HEADLESS").is_some() {
            let parent = unsafe {
                windows::Win32::System::RemoteDesktop::WTSGetActiveConsoleSessionId()
            };
            crate::childsession::create_headless_child_session(Some(&credential), 1, parent)
                .context("create headless child session")?;
        }
        let path = match &self.args.pipe {
            Some(path) => path.clone(),
            None => create_child_session_transport().context("create child session")?,
        };
        let pipe = open_child_session_pipe(&path)?;
        let closer = pipe.closer();
        let handle = crate::rdp::spawn(
            pipe,
            closer.clone(),
            self.event_tx.clone(),
            self.args.width,
            self.args.height,
            credential,
        )?;
        self.closer = Some(closer);
        self.rdp = Some(handle);
        self.status = "Negotiating local child session".to_owned();
        info!("viewer session thread started");
        Ok(())
    }

    fn set_error(&mut self, error: String) {
        self.error = Some(error);
        self.connected = false;
        self.status = "Connection failed".to_owned();
    }

    fn shutdown(&mut self) {
        if let Some(rdp) = self.rdp.take() {
            rdp.stop.store(true, std::sync::atomic::Ordering::SeqCst);
            let _ = rdp.input.send(InputCommand::Close);
            if let Some(closer) = &self.closer {
                closer.close();
            }
            let _ = rdp.join.join();
        }
        self.closer = None;
    }

    fn on_timer(&mut self) {
        let mut full_repaint = false;
        let mut damage: Option<RECT> = None;
        while let Ok(event) = self.event_rx.try_recv() {
            match event {
                RdpEvent::Status(status) => {
                    self.status = status;
                    self.error = None;
                    full_repaint = true;
                }
                RdpEvent::Connected { width, height } => {
                    self.connected = true;
                    self.error = None;
                    self.status = format!("Connected · {width}×{height}");
                    full_repaint = true;
                }
                RdpEvent::Frame(frame) => {
                    if self.frame.as_ref().map(|f| f.seq) != Some(frame.seq) {
                        let first = self.frame.is_none();
                        let dirty = if first || self.settings_open {
                            None
                        } else {
                            frame.dirty
                        };
                        if !first && !self.settings_open {
                            if let Some(rect) = self.remote_damage_client_rect(&frame, dirty) {
                                damage = union_rect(damage, rect);
                            } else if frame.dirty.is_some() {
                                full_repaint = true;
                            }
                        }
                        self.frame = Some(frame);
                        self.frames_since += 1;
                        if first || self.settings_open || dirty.is_none() {
                            full_repaint = true;
                        }
                    }
                }
                RdpEvent::PointerDefault => {
                    let old = self.cursor_rect;
                    self.pointer_bitmap = None;
                    self.release_pointer_cache();
                    self.pointer_visible = true;
                    if let Some(rect) = union_cursor(old, self.cursor_rect_now()) {
                        damage = union_rect(damage, rect);
                    }
                }
                RdpEvent::PointerHidden => {
                    let old = self.cursor_rect;
                    self.pointer_visible = false;
                    if let Some(rect) = old {
                        damage = union_rect(damage, inflate(rect, 8));
                    }
                }
                RdpEvent::PointerPosition { x, y } => {
                    let old = self.cursor_rect;
                    self.pointer_x = x;
                    self.pointer_y = y;
                    self.pointer_known = true;
                    if let Some(rect) = union_cursor(old, self.cursor_rect_now()) {
                        damage = union_rect(damage, rect);
                    }
                }
                RdpEvent::PointerBitmap(pointer) => {
                    let old = self.cursor_rect;
                    self.pointer_bitmap = Some(pointer);
                    self.release_pointer_cache();
                    self.pointer_visible = true;
                    if let Some(rect) = union_cursor(old, self.cursor_rect_now()) {
                        damage = union_rect(damage, rect);
                    }
                }
                RdpEvent::AppFocus(focus) => {
                    self.app_focus = focus;
                    if self.app_mode {
                        self.app_message = if self.app_focus.is_some() {
                            None
                        } else {
                            Some("Waiting for a foreground application".to_owned())
                        };
                        if self.app_focus.is_some() {
                            self.app_error = None;
                        }
                        self.cursor_rect = None;
                        full_repaint = true;
                    }
                }
                RdpEvent::AppFocusError(message) => {
                    self.app_error = (!message.is_empty()).then_some(message);
                    if self.app_mode {
                        full_repaint = true;
                    }
                }
                RdpEvent::Error(error) => {
                    self.set_error(error);
                    full_repaint = true;
                }
                RdpEvent::Disconnected => {
                    self.connected = false;
                    if self.error.is_none() {
                        self.status = "Disconnected".to_owned();
                    }
                    full_repaint = true;
                }
            }
        }

        if self.last_fps_at.elapsed() >= Duration::from_secs(1) {
            let next_fps = self.frames_since as f32 / self.last_fps_at.elapsed().as_secs_f32();
            if (next_fps - self.fps).abs() >= 0.05 {
                self.fps = next_fps;
                full_repaint = true;
            }
            self.frames_since = 0;
            self.last_fps_at = Instant::now();
        }
        if full_repaint {
            let _ = unsafe { InvalidateRect(self.hwnd, None, false) };
        } else if let Some(rect) = damage {
            let _ = unsafe { InvalidateRect(self.hwnd, Some(&rect), false) };
        }
    }

    fn ensure_backbuffer(&mut self, hdc: HDC, width: i32, height: i32) -> HDC {
        if !self.back_dc.0.is_null() && self.back_width == width && self.back_height == height {
            return self.back_dc;
        }
        unsafe {
            if !self.back_dc.0.is_null() {
                let _ = SelectObject(self.back_dc, self.back_old);
                if !self.back_bmp.0.is_null() {
                    let _ = DeleteObject(HGDIOBJ(self.back_bmp.0));
                }
                let _ = DeleteDC(self.back_dc);
            }
            self.back_dc = CreateCompatibleDC(hdc);
            self.back_bmp = CreateCompatibleBitmap(hdc, width, height);
            self.back_old = SelectObject(self.back_dc, HGDIOBJ(self.back_bmp.0));
            self.back_width = width;
            self.back_height = height;
        }
        self.back_dc
    }

    fn release_backbuffer(&mut self) {
        unsafe {
            if !self.back_dc.0.is_null() {
                let _ = SelectObject(self.back_dc, self.back_old);
                if !self.back_bmp.0.is_null() {
                    let _ = DeleteObject(HGDIOBJ(self.back_bmp.0));
                }
                let _ = DeleteDC(self.back_dc);
            }
        }
        self.back_dc = HDC(ptr::null_mut());
        self.back_bmp = HBITMAP(ptr::null_mut());
        self.back_old = HGDIOBJ(ptr::null_mut());
        self.back_width = 0;
        self.back_height = 0;
    }

    fn release_pointer_cache(&mut self) {
        unsafe {
            if !self.pointer_dc.0.is_null() {
                let _ = SelectObject(self.pointer_dc, self.pointer_old);
                if !self.pointer_bmp.0.is_null() {
                    let _ = DeleteObject(HGDIOBJ(self.pointer_bmp.0));
                }
                let _ = DeleteDC(self.pointer_dc);
            }
        }
        self.pointer_dc = HDC(ptr::null_mut());
        self.pointer_bmp = HBITMAP(ptr::null_mut());
        self.pointer_old = HGDIOBJ(ptr::null_mut());
        self.pointer_cache_w = 0;
        self.pointer_cache_h = 0;
    }

    fn header_height(&self) -> i32 {
        if self.is_fullscreen { 0 } else { HEADER_H }
    }

    fn footer_height(&self) -> i32 {
        if self.is_fullscreen { 0 } else { FOOTER_H }
    }

    fn content_rect(&self) -> Option<RECT> {
        let mut client = RECT::default();
        unsafe {
            let _ = GetClientRect(self.hwnd, &mut client);
        }
        if client.right - client.left < 1 || client.bottom - client.top <= self.header_height() + self.footer_height() {
            return None;
        }
        Some(RECT {
            left: 0,
            top: self.header_height(),
            right: client.right.max(1),
            bottom: (client.bottom - self.footer_height()).max(self.header_height() + 1),
        })
    }

    fn remote_damage_client_rect(&self, frame: &Frame, dirty: Option<DirtyRect>) -> Option<RECT> {
        let dirty = dirty?;
        let content = self.content_rect()?;
        if self.app_mode && self.app_focus.is_none() {
            return Some(content);
        }
        let (src_x, src_y, src_w, src_h) =
            source_region(frame, self.app_mode, self.app_focus.as_ref());
        let left = i32::from(dirty.left).max(src_x);
        let top = i32::from(dirty.top).max(src_y);
        let right = i32::from(dirty.right).min(src_x + src_w);
        let bottom = i32::from(dirty.bottom).min(src_y + src_h);
        if right <= left || bottom <= top {
            return None;
        }
        let dst_w = (content.right - content.left).max(1) as f32;
        let dst_h = (content.bottom - content.top).max(1) as f32;
        let scale_x = dst_w / src_w.max(1) as f32;
        let scale_y = dst_h / src_h.max(1) as f32;
        let x0 = content.left + ((left - src_x) as f32 * scale_x).floor() as i32 - 2;
        let y0 = content.top + ((top - src_y) as f32 * scale_y).floor() as i32 - 2;
        let x1 = content.left + ((right - src_x) as f32 * scale_x).ceil() as i32 + 2;
        let y1 = content.top + ((bottom - src_y) as f32 * scale_y).ceil() as i32 + 2;
        let rect = RECT {
            left: x0.clamp(content.left, content.right),
            top: y0.clamp(content.top, content.bottom),
            right: x1.clamp(content.left, content.right),
            bottom: y1.clamp(content.top, content.bottom),
        };
        if rect.right <= rect.left || rect.bottom <= rect.top {
            return None;
        }
        let area = i64::from(rect.right - rect.left) * i64::from(rect.bottom - rect.top);
        let total = i64::from(content.right - content.left) * i64::from(content.bottom - content.top);
        if area * 3 >= total * 2 {
            return Some(content);
        }
        Some(rect)
    }

    fn cursor_rect_now(&self) -> Option<RECT> {
        if !self.pointer_visible || self.app_mode && self.app_focus.is_none() {
            return None;
        }
        let frame = self.frame.as_ref()?;
        let content = self.content_rect()?;
        let (src_x, src_y, src_w, src_h) =
            source_region(frame, self.app_mode, self.app_focus.as_ref());
        let px = i32::from(self.pointer_x);
        let py = i32::from(self.pointer_y);
        if px < src_x || py < src_y || px >= src_x + src_w || py >= src_y + src_h {
            return None;
        }
        let scale_x = (content.right - content.left) as f32 / src_w.max(1) as f32;
        let scale_y = (content.bottom - content.top) as f32 / src_h.max(1) as f32;
        let scale = scale_x.min(scale_y);
        let (local_x, local_y) = ((px - src_x) as f32, (py - src_y) as f32);
        let (x, y, w, h) = if let Some(pointer) = &self.pointer_bitmap {
            (
                content.left as f32 + local_x * scale_x - pointer.hotspot_x as f32 * scale,
                content.top as f32 + local_y * scale_y - pointer.hotspot_y as f32 * scale,
                pointer.width as f32 * scale,
                pointer.height as f32 * scale,
            )
        } else {
            (
                content.left as f32 + local_x * scale_x,
                content.top as f32 + local_y * scale_y,
                32.0 * scale,
                32.0 * scale,
            )
        };
        Some(RECT {
            left: x.round() as i32,
            top: y.round() as i32,
            right: (x + w).round() as i32,
            bottom: (y + h).round() as i32,
        })
    }

    fn paint(&mut self) {
        unsafe {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(self.hwnd, &mut ps);
            let mut client = RECT::default();
            let _ = GetClientRect(self.hwnd, &mut client);
            let width = client.right.max(1);
            let height = client.bottom.max(1);
            let had_backbuffer = !self.back_dc.0.is_null()
                && self.back_width == width
                && self.back_height == height;
            let memdc = self.ensure_backbuffer(hdc, width, height);

            let header = self.header_height();
            let footer = self.footer_height();
            let content = RECT {
                left: 0,
                top: header,
                right: width,
                bottom: (height - footer).max(header + 1),
            };

            let damage = ps.rcPaint;
            let damage_full = damage.left <= 0
                && damage.top <= 0
                && damage.right >= width
                && damage.bottom >= height;
            let damage_chrome = damage.top < header || damage.bottom > height - footer;
            if !had_backbuffer || damage_full || damage_chrome || self.settings_open {
                fill(memdc, RECT { left: 0, top: 0, right: width, bottom: height }, rgb(9, 11, 15));
                if header > 0 {
                    self.draw_header(memdc, width);
                }
                fill(memdc, content, rgb(4, 6, 9));
                self.draw_content(memdc, content, content);
                if footer > 0 {
                    self.draw_footer(memdc, width, height);
                }
                if self.settings_open {
                    self.draw_settings(memdc, content);
                }
                let _ = BitBlt(hdc, 0, 0, width, height, memdc, 0, 0, SRCCOPY);
            } else {
                self.draw_content(memdc, content, damage);
                let _ = BitBlt(
                    hdc,
                    damage.left,
                    damage.top,
                    (damage.right - damage.left).max(0),
                    (damage.bottom - damage.top).max(0),
                    memdc,
                    damage.left,
                    damage.top,
                    SRCCOPY,
                );
            }
            let _ = EndPaint(self.hwnd, &ps);
        }
    }

    fn draw_header(&self, memdc: HDC, width: i32) {
        unsafe {
            let header = HEADER_H;
            // Header: quiet brand block, live session state, and compact controls.
            fill(memdc, RECT { left: 0, top: 0, right: width, bottom: header }, rgb(9, 11, 15));
            fill(memdc, RECT { left: 0, top: 0, right: 3, bottom: header }, accent());
            fill(memdc, RECT { left: 0, top: header - 1, right: width, bottom: header }, rgb(26, 32, 43));

            if let Ok(module) = GetModuleHandleW(None) {
                let icon = app_icon(HINSTANCE(module.0), 30);
                if !icon.0.is_null() {
                    let _ = DrawIconEx(memdc, 17, 17, icon, 30, 30, 0, None, DI_NORMAL);
                }
            }
            draw_text(
                memdc,
                "CUA",
                RECT { left: 56, top: 6, right: 220, bottom: 31 },
                self.font_title,
                rgb(238, 243, 249),
            );
            draw_text(
                memdc,
                "LOCAL CHILD SESSION",
                RECT { left: 57, top: 31, right: 260, bottom: 48 },
                self.font_tiny,
                rgb(120, 133, 152),
            );

            let status_width = status_block_width(width);
            let status_left = width - CAPTION_W - status_width;
            let status_color = if self.error.is_some() {
                rgb(248, 113, 113)
            } else if self.connected {
                rgb(52, 211, 153)
            } else {
                rgb(251, 191, 36)
            };
            let dot = RECT {
                left: status_left + 12,
                top: 22,
                right: status_left + 20,
                bottom: 30,
            };
            fill(memdc, dot, status_color);
            let status_text = if self.error.is_some() {
                "ERROR"
            } else if self.connected {
                "CONNECTED"
            } else {
                "CONNECTING"
            };
            draw_text(
                memdc,
                status_text,
                RECT { left: status_left + 28, top: 14, right: width - CAPTION_W - 12, bottom: 33 },
                self.font_small,
                rgb(206, 216, 229),
            );
            let detail = if self.app_mode {
                match &self.app_focus {
                    Some(focus) => {
                        let name = if focus.process.is_empty() {
                            &focus.title
                        } else {
                            &focus.process
                        };
                        format!("APP  ·  {}", short_error(name, 16))
                    }
                    None => "APP  ·  WAITING".to_owned(),
                }
            } else if let Some(frame) = &self.frame {
                format!("RDP  ·  {}×{}", frame.width(), frame.height())
            } else {
                "RDP  ·  LOOPBACK".to_owned()
            };
            draw_text(
                memdc,
                &detail,
                RECT { left: status_left + 28, top: 31, right: width - CAPTION_W - 12, bottom: 47 },
                self.font_tiny,
                rgb(103, 116, 134),
            );

            for (action, rect, label) in header_buttons(width, self.args.read_only) {
                let active = match action {
                    HeaderAction::TakeControl => !self.args.read_only,
                    HeaderAction::Pin => self.always_on_top,
                    HeaderAction::AppOnly => self.app_mode,
                    HeaderAction::Fit => false,
                    HeaderAction::Settings => self.settings_open,
                    HeaderAction::Minimize | HeaderAction::Maximize | HeaderAction::Close => false,
                };
                draw_chip(
                    memdc,
                    rect,
                    label,
                    self.font_small,
                    active,
                    self.hover_action == Some(action),
                );
            }

            let maximized = IsZoomed(self.hwnd).as_bool();
            for (action, rect, glyph) in caption_buttons(width, maximized) {
                let hovered = self.hover_action == Some(action);
                if hovered {
                    let color = if action == HeaderAction::Close {
                        rgb(196, 43, 43)
                    } else {
                        rgb(27, 35, 46)
                    };
                    fill(memdc, rect, color);
                }
                draw_text_cell(
                    memdc,
                    glyph,
                    rect,
                    self.font_title,
                    if hovered && action == HeaderAction::Close {
                        rgb(255, 255, 255)
                    } else {
                        rgb(176, 188, 203)
                    },
                );
            }
        }
    }

    fn draw_content(&mut self, memdc: HDC, content: RECT, clip: RECT) {
        let clip = intersect(clip, content);
        if clip.right <= clip.left || clip.bottom <= clip.top {
            return;
        }
        if let Some(frame) = self.frame.clone() {
            if self.app_mode && self.app_focus.is_none() {
                self.draw_content_message(
                    memdc,
                    clip,
                    content,
                    self.app_error
                        .as_deref()
                        .or(self.app_message.as_deref())
                        .unwrap_or("Waiting for a foreground application"),
                    self.app_error.is_some(),
                    true,
                );
                self.cursor_rect = None;
            } else {
                let (src_x, src_y, src_w, src_h) =
                    source_region(&frame, self.app_mode, self.app_focus.as_ref());
                let mut bmi = BITMAPINFO::default();
                bmi.bmiHeader = BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: frame.width() as i32,
                    biHeight: -(frame.height() as i32),
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                };
                let pixels = frame.surface.pixels();
                let dst_w = (content.right - content.left).max(1);
                let dst_h = (content.bottom - content.top).max(1);
                let scale_x = dst_w as f32 / src_w.max(1) as f32;
                let scale_y = dst_h as f32 / src_h.max(1) as f32;
                let full_w = (frame.width() as f32 * scale_x).round() as i32;
                let full_h = (frame.height() as f32 * scale_y).round() as i32;
                let origin_x = content.left - (src_x as f32 * scale_x).round() as i32;
                let origin_y = content.top - (src_y as f32 * scale_y).round() as i32;
                let saved = unsafe { SaveDC(memdc) };
                let _ = unsafe {
                    IntersectClipRect(memdc, clip.left, clip.top, clip.right, clip.bottom)
                };
                let mode = if dst_w == src_w && dst_h == src_h {
                    COLORONCOLOR
                } else {
                    HALFTONE
                };
                let _ = unsafe { SetStretchBltMode(memdc, mode) };
                unsafe {
                    StretchDIBits(
                        memdc,
                        origin_x,
                        origin_y,
                        full_w,
                        full_h,
                        0,
                        0,
                        frame.width() as i32,
                        frame.height() as i32,
                        Some(pixels.as_ptr() as *const c_void),
                        &bmi,
                        DIB_RGB_COLORS,
                        SRCCOPY,
                    );
                }
                if saved != 0 {
                    let _ = unsafe { RestoreDC(memdc, saved) };
                }
                self.draw_pointer(
                    memdc,
                    content,
                    src_x,
                    src_y,
                    src_w as u16,
                    src_h as u16,
                    clip,
                );
            }
        } else {
            let message = short_error(
                self.error
                    .as_deref()
                    .unwrap_or("Establishing local RDP transport"),
                220,
            );
            self.draw_content_message(
                memdc,
                clip,
                content,
                &message,
                self.error.is_some(),
                false
            );
            self.cursor_rect = None;
        }
    }

    fn draw_footer(&self, memdc: HDC, width: i32, height: i32) {
        let footer = FOOTER_H;
            fill(memdc, RECT { left: 0, top: height - footer, right: width, bottom: height }, rgb(13, 16, 21));
            fill(memdc, RECT { left: 0, top: height - footer, right: width, bottom: height - footer + 1 }, rgb(28, 34, 45));
            let elapsed = self.started_at.elapsed().as_secs();
            let uptime = format!("{:02}:{:02}", elapsed / 60, elapsed % 60);
            let left_status = if let Some(error) = &self.error {
                format!("  {}", short_error(error, 78))
            } else {
                let rate = if self.fps >= 0.5 {
                    format!("{} fps", self.fps.round() as u32)
                } else if self.connected {
                    "idle".to_owned()
                } else {
                    "…".to_owned()
                };
                format!("  {}  ·  {}  ·  {}", self.status, rate, uptime)
            };
            draw_text(
                memdc,
                &left_status,
                RECT { left: 12, top: height - footer + 6, right: width - 250, bottom: height - 3 },
                self.font_tiny,
                if self.error.is_some() { rgb(248, 113, 113) } else { rgb(148, 163, 184) },
            );
            draw_text(
                memdc,
                if self.args.read_only {
                    "WINSTA CHILD TRANSPORT  ·  READ ONLY"
                } else {
                    "WINSTA CHILD TRANSPORT  ·  NO ACTIVEX"
                },
                RECT { left: width - 250, top: height - footer + 6, right: width - 12, bottom: height - 3 },
                self.font_tiny,
                rgb(92, 105, 123),
            );
    }

    fn draw_settings(&self, memdc: HDC, content: RECT) {
        let panel = settings_panel(content);
        draw_soft_shadow(memdc, panel, 18, 0.42);
        fill(memdc, panel, rgb(31, 40, 53));
        let inner = RECT {
            left: panel.left + 1,
            top: panel.top + 1,
            right: panel.right - 1,
            bottom: panel.bottom - 1,
        };
        fill(memdc, inner, rgb(13, 17, 24));
        fill(
            memdc,
            RECT { left: panel.left + 1, top: panel.top + 1, right: panel.left + 4, bottom: panel.bottom - 1 },
            accent(),
        );
        draw_text(
            memdc,
            "VIEWER SETTINGS",
            RECT { left: panel.left + 22, top: panel.top + 15, right: panel.right - 58, bottom: panel.top + 38 },
            self.font_small,
            rgb(238, 243, 249),
        );
        draw_text(
            memdc,
            "LOCAL RDP  ·  OBSERVE OR CONTROL",
            RECT { left: panel.left + 23, top: panel.top + 36, right: panel.right - 52, bottom: panel.top + 54 },
            self.font_tiny,
            rgb(103, 116, 134),
        );
        let close = settings_close_rect(panel);
        let close_hover = self.settings_hover == Some(SettingsAction::Dismiss);
        draw_chip(memdc, close, "×", self.font_body, false, close_hover);

        for (action, rect) in settings_rows(panel) {
            let hovered = self.settings_hover == Some(action);
            draw_settings_row(memdc, rect, hovered);
            let (label, value, active) = match action {
                SettingsAction::Control => (
                    "CONTROL",
                    if self.args.read_only { "READ ONLY" } else { "TAKE CONTROL" },
                    !self.args.read_only,
                ),
                SettingsAction::Pin => (
                    "ALWAYS ON TOP",
                    if self.always_on_top { "ON" } else { "OFF" },
                    self.always_on_top,
                ),
                SettingsAction::AppOnly => (
                    "APP ONLY",
                    if self.app_mode { "ON" } else { "OFF" },
                    self.app_mode,
                ),
                SettingsAction::Fit => ("FIT WINDOW", "1:1", false),
                SettingsAction::Fullscreen => (
                    "FULLSCREEN",
                    if self.is_fullscreen { "ON" } else { "F11" },
                    self.is_fullscreen,
                ),
                SettingsAction::Reconnect => ("RECONNECT", "RDP", false),
                SettingsAction::Close => ("CLOSE VIEWER", "ESC", false),
                SettingsAction::Dismiss => continue,
            };
            draw_text(
                memdc,
                label,
                RECT { left: rect.left + 14, top: rect.top, right: rect.right - 120, bottom: rect.bottom },
                self.font_small,
                rgb(196, 207, 220),
            );
            draw_text(
                memdc,
                value,
                RECT { left: rect.right - 132, top: rect.top, right: rect.right - 12, bottom: rect.bottom },
                self.font_tiny,
                if active { rgb(130, 178, 255) } else { rgb(110, 124, 142) },
            );
        }
        draw_text(
            memdc,
            if self.is_fullscreen {
                "F11 EXIT FULLSCREEN   ·   ESC CLOSE PANEL"
            } else {
                "F11 FULLSCREEN   ·   ESC CLOSE PANEL"
            },
            RECT { left: panel.left + 22, top: panel.bottom - 34, right: panel.right - 16, bottom: panel.bottom - 12 },
            self.font_tiny,
            rgb(82, 95, 111),
        );
    }

    fn settings_hit(&self, x: i32, y: i32) -> Option<SettingsAction> {
        let content = self.content_rect()?;
        let panel = settings_panel(content);
        if x < panel.left || x >= panel.right || y < panel.top || y >= panel.bottom {
            return None;
        }
        let close = settings_close_rect(panel);
        if x >= close.left && x < close.right && y >= close.top && y < close.bottom {
            return Some(SettingsAction::Dismiss);
        }
        settings_rows(panel)
            .into_iter()
            .find(|(_, rect)| x >= rect.left && x < rect.right && y >= rect.top && y < rect.bottom)
            .map(|(action, _)| action)
    }

    fn hit_header(&self, x: i32, y: i32) -> Option<HeaderAction> {
        if self.is_fullscreen || y < 0 || y >= HEADER_H {
            return None;
        }
        let mut client = RECT::default();
        let _ = unsafe { GetClientRect(self.hwnd, &mut client) };
        let width = client.right.max(1);
        if let Some((action, _, _)) = caption_buttons(width, unsafe { IsZoomed(self.hwnd) }.as_bool())
            .into_iter()
            .find(|(_, rect, _)| {
                x >= rect.left && x < rect.right && y >= rect.top && y < rect.bottom
            })
        {
            return Some(action);
        }
        header_buttons(width, self.args.read_only)
            .into_iter()
            .find(|(_, rect, _)| {
                x >= rect.left && x < rect.right && y >= rect.top && y < rect.bottom
            })
            .map(|(action, _, _)| action)
    }

    fn perform_header_action(&mut self, action: HeaderAction) {
        match action {
            HeaderAction::TakeControl => self.toggle_control(),
            HeaderAction::Pin => self.toggle_pin(),
            HeaderAction::AppOnly => self.toggle_app_mode(),
            HeaderAction::Fit => self.fit_window_to_content(),
            HeaderAction::Settings => {
                self.settings_open = !self.settings_open;
                self.settings_hover = None;
                let _ = unsafe { InvalidateRect(self.hwnd, None, false) };
            }
            HeaderAction::Minimize => {
                let _ = unsafe { ShowWindow(self.hwnd, SW_MINIMIZE) };
            }
            HeaderAction::Maximize => {
                let maximized = unsafe { IsZoomed(self.hwnd) }.as_bool();
                let _ = unsafe {
                    ShowWindow(
                        self.hwnd,
                        if maximized { SW_RESTORE } else { SW_MAXIMIZE },
                    )
                };
            }
            HeaderAction::Close => {
                let _ = unsafe { PostMessageW(self.hwnd, WM_CLOSE, WPARAM(0), LPARAM(0)) };
            }
        }
    }

    fn toggle_control(&mut self) {
        self.args.read_only = !self.args.read_only;
        if self.args.read_only {
            self.release_all_keys();
            self.status = "Connected · observing".to_owned();
        } else {
            self.status = "Connected · control".to_owned();
        }
        let _ = unsafe { InvalidateRect(self.hwnd, None, false) };
    }

    fn toggle_pin(&mut self) {
        self.always_on_top = !self.always_on_top;
        let insert_after = if self.always_on_top {
            HWND_TOPMOST
        } else {
            HWND_NOTOPMOST
        };
        let _ = unsafe {
            SetWindowPos(
                self.hwnd,
                insert_after,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            )
        };
        let _ = unsafe { InvalidateRect(self.hwnd, None, false) };
    }

    fn toggle_app_mode(&mut self) {
        self.app_mode = !self.app_mode;
        self.cursor_rect = None;
        if self.app_mode {
            self.app_error = None;
            match crate::appfocus::spawn(
                self.event_tx.clone(),
                self.args.width,
                self.args.height,
            ) {
                Ok(watcher) => {
                    self.app_watcher = Some(watcher);
                    self.app_message = Some("Waiting for a foreground application".to_owned());
                }
                Err(error) => {
                    self.app_error = Some(format!("App focus unavailable: {error}"));
                    self.app_message = None;
                }
            }
        } else {
            self.app_watcher = None;
            self.app_focus = None;
            self.app_message = None;
            self.app_error = None;
        }
        let _ = unsafe { InvalidateRect(self.hwnd, None, false) };
    }

    fn toggle_fullscreen(&mut self) {
        unsafe {
            if self.is_fullscreen {
                let style = self.windowed_style as isize;
                let _ = SetWindowLongPtrW(self.hwnd, GWL_STYLE, style);
                let rect = self.windowed_rect;
                let _ = SetWindowPos(
                    self.hwnd,
                    if self.always_on_top { HWND_TOPMOST } else { HWND_TOP },
                    rect.left,
                    rect.top,
                    (rect.right - rect.left).max(MIN_CLIENT_W),
                    (rect.bottom - rect.top).max(MIN_CLIENT_H),
                    SWP_FRAMECHANGED | SWP_NOACTIVATE,
                );
                self.is_fullscreen = false;
            } else {
                let _ = GetWindowRect(self.hwnd, &mut self.windowed_rect);
                self.windowed_style = GetWindowLongPtrW(self.hwnd, GWL_STYLE) as u32;
                let monitor = MonitorFromWindow(self.hwnd, MONITOR_DEFAULTTONEAREST);
                let mut info = MONITORINFO {
                    cbSize: size_of::<MONITORINFO>() as u32,
                    ..Default::default()
                };
                let bounds = if GetMonitorInfoW(monitor, &mut info).as_bool() {
                    info.rcMonitor
                } else {
                    RECT {
                        left: 0,
                        top: 0,
                        right: GetSystemMetrics(SM_CXSCREEN),
                        bottom: GetSystemMetrics(SM_CYSCREEN),
                    }
                };
                let _ = SetWindowLongPtrW(
                    self.hwnd,
                    GWL_STYLE,
                    (WS_POPUP.0 | WS_VISIBLE.0) as isize,
                );
                let _ = SetWindowPos(
                    self.hwnd,
                    if self.always_on_top { HWND_TOPMOST } else { HWND_TOP },
                    bounds.left,
                    bounds.top,
                    bounds.right - bounds.left,
                    bounds.bottom - bounds.top,
                    SWP_FRAMECHANGED | SWP_NOACTIVATE,
                );
                self.is_fullscreen = true;
            }
        }
        let _ = unsafe { InvalidateRect(self.hwnd, None, false) };
    }

    fn reconnect(&mut self) {
        self.shutdown();
        self.frame = None;
        self.connected = false;
        self.error = None;
        self.pointer_bitmap = None;
        self.pointer_known = false;
        self.cursor_rect = None;
        self.release_pointer_cache();
        self.status = "Reconnecting local child session".to_owned();
        match self.start_rdp() {
            Ok(()) => {
                self.settings_open = false;
                self.settings_hover = None;
            }
            Err(error) => self.set_error(format!("{error:#}")),
        }
        let _ = unsafe { InvalidateRect(self.hwnd, None, false) };
    }

    fn close_viewer(&mut self) {
        self.shutdown();
        let _ = unsafe { DestroyWindow(self.hwnd) };
    }

    fn apply_settings_action(&mut self, action: SettingsAction) {
        match action {
            SettingsAction::Control => self.toggle_control(),
            SettingsAction::Pin => self.toggle_pin(),
            SettingsAction::AppOnly => self.toggle_app_mode(),
            SettingsAction::Fit => {
                self.settings_open = false;
                self.fit_window_to_content();
            }
            SettingsAction::Fullscreen => self.toggle_fullscreen(),
            SettingsAction::Reconnect => self.reconnect(),
            SettingsAction::Close => self.close_viewer(),
            SettingsAction::Dismiss => {
                self.settings_open = false;
                self.settings_hover = None;
                let _ = unsafe { InvalidateRect(self.hwnd, None, false) };
            }
        }
    }

    fn fit_window_to_content(&mut self) {
        if self.is_fullscreen {
            self.toggle_fullscreen();
        }
        let (source_w, source_h) = if let Some(frame) = &self.frame {
            if let (true, Some(focus)) = (self.app_mode, &self.app_focus) {
                (i32::from(focus.width), i32::from(focus.height))
            } else {
                (i32::from(frame.width()), i32::from(frame.height()))
            }
        } else {
            return;
        };

        let outer_w = source_w;
        let outer_h = source_h + CONTENT_CHROME_H;
        let work = work_area();
        let width = outer_w.min(work.right - work.left);
        let height = outer_h.min(work.bottom - work.top);
        let x = work.left + ((work.right - work.left) - width) / 2;
        let y = work.top + ((work.bottom - work.top) - height) / 2;
        unsafe {
            let _ = SetWindowPos(
                self.hwnd,
                None,
                x,
                y,
                width,
                height,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }

    fn draw_content_message(
        &self,
        hdc: HDC,
        clip: RECT,
        content: RECT,
        message: &str,
        is_error: bool,
        show_progress: bool,
    ) {
        fill(hdc, clip, rgb(4, 6, 9));
        let center_x = (content.left + content.right) / 2;
        let center_y = content.top + (content.bottom - content.top) / 2;
        if let Ok(module) = unsafe { GetModuleHandleW(None) } {
            let icon = app_icon(HINSTANCE(module.0), 60);
            if !icon.0.is_null() {
                let _ = unsafe {
                    DrawIconEx(
                        hdc,
                        center_x - 30,
                        center_y - 108,
                        icon,
                        60,
                        60,
                        0,
                        None,
                        DI_NORMAL,
                    )
                };
            }
        }
        let heading = if is_error && self.app_mode {
            "App focus unavailable"
        } else if is_error {
            "Session unavailable"
        } else if self.app_mode {
            "App focus"
        } else {
            "Local session"
        };
        draw_text_centered(
            hdc,
            heading,
            RECT {
                left: content.left + 40,
                top: center_y - 34,
                right: content.right - 40,
                bottom: center_y + 8,
            },
            self.font_title,
            rgb(226, 233, 242),
        );
        draw_text_centered(
            hdc,
            message,
            RECT {
                left: content.left + 60,
                top: center_y + 12,
                right: content.right - 60,
                bottom: center_y + 58,
            },
            self.font_body,
            if is_error { rgb(248, 113, 113) } else { rgb(148, 163, 184) },
        );
        if show_progress && !is_error {
            let track = RECT {
                left: center_x - 110,
                top: center_y + 74,
                right: center_x + 110,
                bottom: center_y + 77,
            };
            fill(hdc, track, rgb(22, 28, 38));
            let phase = (self.started_at.elapsed().as_millis() / 4) as i32 % 276;
            let segment_left = track.left + phase - 56;
            let segment = RECT {
                left: segment_left.max(track.left),
                top: track.top,
                right: (segment_left + 56).min(track.right),
                bottom: track.bottom,
            };
            if segment.right > segment.left {
                fill(hdc, segment, accent());
            }
            draw_text_centered(
                hdc,
                "WINSTA CHILD TRANSPORT  ·  RDP",
                RECT {
                    left: content.left + 40,
                    top: center_y + 92,
                    right: content.right - 40,
                    bottom: center_y + 112,
                },
                self.font_tiny,
                rgb(78, 91, 108),
            );
        }
    }

    fn on_mouse_move(&mut self, x: i32, y: i32) {
        if self.settings_open {
            let hover = self.settings_hit(x, y);
            if hover != self.settings_hover {
                self.settings_hover = hover;
                let _ = unsafe { InvalidateRect(self.hwnd, None, false) };
            }
            return;
        }
        if y < self.header_height() {
            let hover = self.hit_header(x, y);
            if hover != self.hover_action {
                self.hover_action = hover;
                let _ = unsafe { InvalidateRect(self.hwnd, None, false) };
            }
            return;
        }
        if self.hover_action.is_some() {
            self.hover_action = None;
            let _ = unsafe { InvalidateRect(self.hwnd, None, false) };
        }
        if let Some((rx, ry)) = self.map_mouse(x, y) {
            let old = self.cursor_rect;
            if !self.pointer_known {
                self.pointer_x = rx;
                self.pointer_y = ry;
                self.pointer_visible = true;
            }
            if self.last_mouse != Some((rx, ry)) {
                self.last_mouse = Some((rx, ry));
                self.send_mouse(PointerFlags::MOVE, 0, rx, ry);
            }
            if let Some(rect) = union_cursor(old, self.cursor_rect_now()) {
                let _ = unsafe { InvalidateRect(self.hwnd, Some(&rect), false) };
            }
        }
    }

    fn on_mouse_button(&mut self, button: MouseButton, down: bool, x: i32, y: i32) {
        let Some((rx, ry)) = self.map_mouse(x, y) else { return };
        let flag = match button {
            MouseButton::Left => PointerFlags::LEFT_BUTTON,
            MouseButton::Right => PointerFlags::RIGHT_BUTTON,
            MouseButton::Middle => PointerFlags::MIDDLE_BUTTON_OR_WHEEL,
        };
        let mut flags = PointerFlags::MOVE | flag;
        if down {
            flags |= PointerFlags::DOWN;
        }
        match button {
            MouseButton::Left => self.left_down = down,
            MouseButton::Right => self.right_down = down,
            MouseButton::Middle => self.middle_down = down,
        }
        self.last_mouse = Some((rx, ry));
        self.send_mouse(flags, 0, rx, ry);
    }

    fn on_wheel(&mut self, delta: i16) {
        let Some((rx, ry)) = self.last_mouse else { return };
        let mut flags = PointerFlags::VERTICAL_WHEEL;
        if delta < 0 {
            flags |= PointerFlags::WHEEL_NEGATIVE;
        }
        let units = (delta / 120) as i16;
        self.send_mouse(flags, if units == 0 { 1 } else { units }, rx, ry);
    }

    fn on_key(&mut self, vk: u32, down: bool, extended_hint: bool) -> bool {
        if vk == u32::from(VK_F4.0) && unsafe { GetKeyState(18) } < 0 {
            return false;
        }
        let scan = unsafe { MapVirtualKeyW(vk, MAPVK_VK_TO_VSC_EX) };
        if scan == 0 {
            return true;
        }
        let extended = extended_hint || scan > 0xFF;
        let code = (scan & 0xFF) as u8;
        let pressed_key = u16::from(code) | (u16::from(extended) << 8);
        if down && !self.pressed_keys.insert(pressed_key) {
            return true;
        }
        if !down {
            self.pressed_keys.remove(&pressed_key);
        }
        let mut flags = if down { KeyboardFlags::empty() } else { KeyboardFlags::RELEASE };
        if extended {
            flags |= KeyboardFlags::EXTENDED;
        }
        self.send_input(FastPathInputEvent::KeyboardEvent(flags, code));
        true
    }

    fn release_all_keys(&mut self) {
        let keys: Vec<u16> = self.pressed_keys.drain().collect();
        if keys.is_empty() {
            return;
        }
        let mut events = Vec::with_capacity(keys.len());
        for key in keys {
            let code = (key & 0xFF) as u8;
            let extended = (key >> 8) & 1 != 0;
            let mut flags = KeyboardFlags::RELEASE;
            if extended {
                flags |= KeyboardFlags::EXTENDED;
            }
            events.push(FastPathInputEvent::KeyboardEvent(flags, code));
        }
        if let Some(rdp) = &self.rdp {
            let _ = rdp.input.send(InputCommand::Events(events));
        }
    }

    fn map_mouse(&self, x: i32, y: i32) -> Option<(u16, u16)> {
        let frame = self.frame.as_ref()?;
        if self.app_mode && self.app_focus.is_none() {
            return None;
        }
        let (src_x, src_y, src_w, src_h) =
            source_region(frame, self.app_mode, self.app_focus.as_ref());
        let content = self.content_rect()?;
        if x < content.left || x >= content.right || y < content.top || y >= content.bottom {
            return None;
        }
        let dst_w = (content.right - content.left).max(1) as f64;
        let dst_h = (content.bottom - content.top).max(1) as f64;
        let nx = src_x as f64 + (x - content.left) as f64 / dst_w * src_w as f64;
        let ny = src_y as f64 + (y - content.top) as f64 / dst_h * src_h as f64;
        let max_x = (src_x + src_w - 1).max(0).min(i32::from(frame.width().saturating_sub(1)));
        let max_y = (src_y + src_h - 1).max(0).min(i32::from(frame.height().saturating_sub(1)));
        Some((
            (nx as i32).clamp(src_x, max_x) as u16,
            (ny as i32).clamp(src_y, max_y) as u16,
        ))
    }

    fn send_mouse(&self, flags: PointerFlags, wheel: i16, x: u16, y: u16) {
        self.send_input(FastPathInputEvent::MouseEvent(MousePdu {
            flags,
            number_of_wheel_rotation_units: wheel,
            x_position: x,
            y_position: y,
        }));
    }

    fn send_input(&self, event: FastPathInputEvent) {
        if self.args.read_only {
            return;
        }
        if let Some(rdp) = &self.rdp {
            let _ = rdp.input.send(InputCommand::Events(vec![event]));
        }
    }

    fn ensure_pointer_cache(
        &mut self,
        hdc: HDC,
        pointer: &ironrdp_graphics::pointer::DecodedPointer,
    ) -> bool {
        let width = pointer.width as i32;
        let height = pointer.height as i32;
        if width <= 0 || height <= 0 {
            return false;
        }
        if !self.pointer_dc.0.is_null()
            && self.pointer_cache_w == width
            && self.pointer_cache_h == height
        {
            return true;
        }
        self.release_pointer_cache();
        let expected = width as usize * height as usize * 4;
        if pointer.bitmap_data.len() != expected {
            return false;
        }
        let mut bmi = BITMAPINFO::default();
        bmi.bmiHeader = BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            biHeight: -height,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        };
        let mut bits: *mut c_void = ptr::null_mut();
        let bitmap = unsafe { CreateDIBSection(hdc, &bmi, DIB_RGB_COLORS, &mut bits, None, 0) };
        let Ok(bitmap) = bitmap else {
            return false;
        };
        unsafe {
            ptr::copy_nonoverlapping(pointer.bitmap_data.as_ptr(), bits as *mut u8, expected);
            self.pointer_dc = CreateCompatibleDC(hdc);
            self.pointer_bmp = bitmap;
            self.pointer_old = SelectObject(self.pointer_dc, HGDIOBJ(bitmap.0));
        }
        self.pointer_cache_w = width;
        self.pointer_cache_h = height;
        true
    }

    fn draw_pointer(
        &mut self,
        hdc: HDC,
        dst: RECT,
        src_x: i32,
        src_y: i32,
        src_w: u16,
        src_h: u16,
        clip: RECT,
    ) {
        if !self.pointer_visible || self.app_mode && self.app_focus.is_none() {
            self.cursor_rect = None;
            return;
        }
        let pointer_x = i32::from(self.pointer_x);
        let pointer_y = i32::from(self.pointer_y);
        if pointer_x < src_x
            || pointer_y < src_y
            || pointer_x >= src_x + i32::from(src_w)
            || pointer_y >= src_y + i32::from(src_h)
        {
            self.cursor_rect = None;
            return;
        }

        let scale_x = (dst.right - dst.left) as f32 / f32::from(src_w.max(1));
        let scale_y = (dst.bottom - dst.top) as f32 / f32::from(src_h.max(1));
        let local_x = (pointer_x - src_x) as f32;
        let local_y = (pointer_y - src_y) as f32;
        let scale = scale_x.min(scale_y);
        let pointer = self.pointer_bitmap.clone();

        let (x, y, width, height) = if let Some(pointer) = pointer.as_ref() {
            if !self.ensure_pointer_cache(hdc, pointer) {
                return;
            }
            (
                (dst.left as f32 + local_x * scale_x - pointer.hotspot_x as f32 * scale)
                    .round() as i32,
                (dst.top as f32 + local_y * scale_y - pointer.hotspot_y as f32 * scale)
                    .round() as i32,
                ((pointer.width as f32 * scale).round() as i32).max(1),
                ((pointer.height as f32 * scale).round() as i32).max(1),
            )
        } else {
            let size = ((32.0 * scale).round() as i32).max(1);
            (
                (dst.left as f32 + local_x * scale_x).round() as i32,
                (dst.top as f32 + local_y * scale_y).round() as i32,
                size,
                size,
            )
        };

        let rect = RECT {
            left: x,
            top: y,
            right: x + width,
            bottom: y + height,
        };
        if !intersects(rect, clip) {
            return;
        }
        unsafe {
            let saved = SaveDC(hdc);
            let _ = IntersectClipRect(hdc, clip.left, clip.top, clip.right, clip.bottom);
            if pointer.is_some() {
                let blend = BLENDFUNCTION {
                    BlendOp: AC_SRC_OVER as u8,
                    BlendFlags: 0,
                    SourceConstantAlpha: 255,
                    AlphaFormat: AC_SRC_ALPHA as u8,
                };
                let _ = AlphaBlend(
                    hdc,
                    x,
                    y,
                    width,
                    height,
                    self.pointer_dc,
                    0,
                    0,
                    self.pointer_cache_w,
                    self.pointer_cache_h,
                    blend,
                );
            } else if let Ok(cursor) = LoadCursorW(None, IDC_ARROW) {
                let icon = HICON(cursor.0);
                let _ = DrawIconEx(hdc, x, y, icon, width, height, 0, None, DI_NORMAL);
            }
            if saved != 0 {
                let _ = RestoreDC(hdc, saved);
            }
        }
        self.cursor_rect = Some(rect);
    }
}

impl Drop for ViewerApp {
    fn drop(&mut self) {
        self.shutdown();
        self.release_backbuffer();
        self.release_pointer_cache();
        unsafe {
            for font in [self.font_title, self.font_body, self.font_small, self.font_tiny] {
                if !font.0.is_null() {
                    let _ = DeleteObject(HGDIOBJ(font.0));
                }
            }
        }
    }
}

// Fonts are initialized in WmCreate because they need a device context.
// They live on ViewerApp so paint can reuse them.
impl ViewerApp {
    fn init_fonts(&mut self) {
        unsafe {
            self.font_title = make_font(20, FW_SEMIBOLD.0);
            self.font_body = make_font(14, FW_NORMAL.0);
            self.font_small = make_font(12, FW_SEMIBOLD.0);
            self.font_tiny = make_font(11, FW_NORMAL.0);
        }
    }
}

#[derive(Clone, Copy)]
enum MouseButton {
    Left,
    Right,
    Middle,
}

unsafe extern "system" fn wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let app = app_from_window(hwnd);

    match msg {
        WM_NCCREATE => {
            let createstruct = lparam.0 as *const CREATESTRUCTW;
            if !createstruct.is_null() {
                let app_ptr = (*createstruct).lpCreateParams as *mut ViewerApp;
                if !app_ptr.is_null() {
                    (*app_ptr).hwnd = hwnd;
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, app_ptr as isize);
                }
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_CREATE => {
            if let Some(app) = app {
                app.dpi = GetDpiForWindow(hwnd);
                app.init_fonts();
                set_dark_titlebar(hwnd);
            }
            LRESULT(0)
        }
        WM_PAINT => {
            if let Some(app) = app {
                app.paint();
            } else {
                let mut ps = PAINTSTRUCT::default();
                let _ = BeginPaint(hwnd, &mut ps);
                let _ = EndPaint(hwnd, &ps);
            }
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_MOUSEACTIVATE => LRESULT(1), // MA_ACTIVATE: never swallow the first click
        WM_NCCALCSIZE => {
            if wparam.0 != 0 {
                LRESULT(0)
            } else {
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
        }
        WM_NCHITTEST => {
            if let Some(app) = app {
                if app.is_fullscreen || IsZoomed(hwnd).as_bool() {
                    return LRESULT(HTCLIENT as isize);
                }
                let x = (lparam.0 & 0xffff) as i16 as i32;
                let y = ((lparam.0 >> 16) & 0xffff) as i16 as i32;
                let mut point = POINT { x, y };
                let _ = ScreenToClient(hwnd, &mut point);
                let mut client = RECT::default();
                let _ = GetClientRect(hwnd, &mut client);
                let edge = 6;
                let left = point.x < edge;
                let right = point.x >= client.right - edge;
                let top = point.y < edge;
                let bottom = point.y >= client.bottom - edge;
                let hit = match (top, bottom, left, right) {
                    (true, _, true, _) => HTTOPLEFT,
                    (true, _, _, true) => HTTOPRIGHT,
                    (_, true, true, _) => HTBOTTOMLEFT,
                    (_, true, _, true) => HTBOTTOMRIGHT,
                    (true, _, _, _) => HTTOP,
                    (_, true, _, _) => HTBOTTOM,
                    (_, _, true, _) => HTLEFT,
                    (_, _, _, true) => HTRIGHT,
                    _ => HTCLIENT,
                };
                return LRESULT(hit as isize);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_SIZE => {
            let _ = InvalidateRect(hwnd, None, false);
            LRESULT(0)
        }
        WM_TIMER => {
            if let Some(app) = app {
                app.on_timer();
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            if let Some(app) = app {
                let x = lparam.0 as i32 & 0xffff;
                let y = ((lparam.0 >> 16) & 0xffff) as i32;
                app.on_mouse_move(x, y);
            }
            LRESULT(0)
        }
        WM_LBUTTONDBLCLK => {
            if let Some(app) = app {
                let x = lparam.0 as i32 & 0xffff;
                let y = ((lparam.0 >> 16) & 0xffff) as i32;
                if !app.is_fullscreen
                    && y >= 0
                    && y < app.header_height()
                    && !app.settings_open
                    && app.hit_header(x, y).is_none()
                {
                    app.perform_header_action(HeaderAction::Maximize);
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN | WM_LBUTTONUP | WM_RBUTTONDOWN | WM_RBUTTONUP | WM_MBUTTONDOWN
        | WM_MBUTTONUP => {
            if let Some(app) = app {
                let x = lparam.0 as i32 & 0xffff;
                let y = ((lparam.0 >> 16) & 0xffff) as i32;
                let button = match msg {
                    WM_LBUTTONDOWN | WM_LBUTTONUP => MouseButton::Left,
                    WM_RBUTTONDOWN | WM_RBUTTONUP => MouseButton::Right,
                    _ => MouseButton::Middle,
                };
                let down = matches!(msg, WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN);
                if down && matches!(button, MouseButton::Left) {
                    if let Some(action) = app.hit_header(x, y) {
                        app.perform_header_action(action);
                        return LRESULT(0);
                    }
                    if app.settings_open {
                        if let Some(action) = app.settings_hit(x, y) {
                            app.apply_settings_action(action);
                        } else if let Some(content) = app.content_rect() {
                            let panel = settings_panel(content);
                            let inside = x >= panel.left
                                && x < panel.right
                                && y >= panel.top
                                && y < panel.bottom;
                            if !inside {
                                app.apply_settings_action(SettingsAction::Dismiss);
                            }
                        }
                        return LRESULT(0);
                    }
                    if !app.is_fullscreen && y < app.header_height() {
                        let mut point = POINT { x, y };
                        let _ = unsafe { ClientToScreen(hwnd, &mut point) };
                        let _ = unsafe { ReleaseCapture() };
                        let packed = ((point.y as isize) << 16) | (point.x as isize & 0xffff);
                        let _ = unsafe {
                            SendMessageW(
                                hwnd,
                                WM_NCLBUTTONDOWN,
                                WPARAM(HTCAPTION as usize),
                                LPARAM(packed),
                            )
                        };
                        return LRESULT(0);
                    }
                }
                app.on_mouse_button(button, down, x, y);
                if down {
                    let _ = unsafe { SetFocus(hwnd) };
                }
            }
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            if let Some(app) = app {
                let delta = ((wparam.0 >> 16) & 0xffff) as i16;
                app.on_wheel(delta);
            }
            LRESULT(0)
        }
        WM_KEYDOWN | WM_KEYUP | WM_SYSKEYDOWN | WM_SYSKEYUP => {
            if let Some(app) = app {
                let vk = wparam.0 as u32;
                let down = matches!(msg, WM_KEYDOWN | WM_SYSKEYDOWN);
                let repeat = (lparam.0 & 0x4000_0000) != 0;
                if down && !repeat {
                    if vk == u32::from(VK_F11.0) {
                        app.toggle_fullscreen();
                        return LRESULT(0);
                    }
                    if vk == u32::from(VK_ESCAPE.0) {
                        if app.settings_open {
                            app.apply_settings_action(SettingsAction::Dismiss);
                            return LRESULT(0);
                        }
                        if app.is_fullscreen {
                            app.toggle_fullscreen();
                            return LRESULT(0);
                        }
                    }
                    let ctrl = unsafe { GetKeyState(i32::from(VK_CONTROL.0)) } < 0;
                    let shift = unsafe { GetKeyState(i32::from(VK_SHIFT.0)) } < 0;
                    if ctrl && shift {
                        let handled = match vk {
                            0x54 => {
                                app.toggle_control();
                                true
                            }
                            0x50 => {
                                app.toggle_pin();
                                true
                            }
                            0x41 => {
                                app.toggle_app_mode();
                                true
                            }
                            0x46 => {
                                app.fit_window_to_content();
                                true
                            }
                            0x53 => {
                                app.perform_header_action(HeaderAction::Settings);
                                true
                            }
                            _ => false,
                        };
                        if handled {
                            return LRESULT(0);
                        }
                    }
                }
                let extended = (lparam.0 >> 24) & 1 != 0;
                if !app.on_key(vk, down, extended) {
                    return DefWindowProcW(hwnd, msg, wparam, lparam);
                }
            }
            LRESULT(0)
        }
        WM_SETCURSOR => {
            if ((lparam.0 as u32) & 0xffff) == HTCLIENT {
                {
                    let mut point = POINT::default();
                    let _ = unsafe { GetCursorPos(&mut point) };
                    let _ = unsafe { ScreenToClient(hwnd, &mut point) };
                    let mut client = RECT::default();
                    let _ = unsafe { GetClientRect(hwnd, &mut client) };
                    let (header, footer, settings_open) = app.map_or((0, 0, false), |app| {
                        (app.header_height(), app.footer_height(), app.settings_open)
                    });
                    let over_chrome = point.y < header || point.y >= client.bottom - footer;
                    let cursor = if settings_open || over_chrome {
                        unsafe { LoadCursorW(None, IDC_ARROW) }.unwrap_or_default()
                    } else {
                        HCURSOR(ptr::null_mut())
                    };
                    let _ = unsafe { SetCursor(cursor) };
                }
                LRESULT(1)
            } else {
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
        }
        WM_KILLFOCUS => {
            if let Some(app) = app {
                app.release_all_keys();
            }
            LRESULT(0)
        }
        WM_DPICHANGED => {
            if let Some(app) = app {
                app.dpi = (wparam.0 & 0xffff) as u32;
                let _ = InvalidateRect(hwnd, None, false);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_GETMINMAXINFO => {
            let info = lparam.0 as *mut MINMAXINFO;
            if !info.is_null() {
                (*info).ptMinTrackSize.x = MIN_CLIENT_W;
                (*info).ptMinTrackSize.y = MIN_CLIENT_H + CONTENT_CHROME_H;
                let monitor = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
                let mut monitor_info = MONITORINFO {
                    cbSize: size_of::<MONITORINFO>() as u32,
                    ..Default::default()
                };
                let ok = unsafe { GetMonitorInfoW(monitor, &mut monitor_info) };
                let work = if ok.as_bool() {
                    monitor_info.rcWork
                } else {
                    work_area()
                };
                (*info).ptMaxPosition = POINT { x: work.left, y: work.top };
                (*info).ptMaxSize = POINT {
                    x: work.right - work.left,
                    y: work.bottom - work.top,
                };
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            if let Some(app) = app {
                app.shutdown();
            }
            let _ = unsafe { DestroyWindow(hwnd) };
            LRESULT(0)
        }
        WM_DESTROY => {
            unsafe {
                let _ = KillTimer(hwnd, 1);
                PostQuitMessage(0);
            }
            LRESULT(0)
        }
        WM_NCDESTROY => {
            unsafe {
                let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut ViewerApp;
                if !ptr.is_null() {
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                    drop(Box::from_raw(ptr));
                }
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

fn app_icon(instance: HINSTANCE, size: i32) -> HICON {
    unsafe {
        LoadImageW(
            instance,
            PCWSTR::from_raw(1 as *const u16),
            IMAGE_ICON,
            size,
            size,
            LR_SHARED,
        )
        .map(|handle| HICON(handle.0))
        .unwrap_or_default()
    }
}

fn app_from_window(hwnd: HWND) -> Option<&'static mut ViewerApp> {
    unsafe {
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut ViewerApp;
        ptr.as_mut()
    }
}

fn set_dark_titlebar(hwnd: HWND) {
    unsafe {
        let enabled: u32 = 1;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &enabled as *const _ as *const c_void,
            size_of::<u32>() as u32,
        );
        let caption = rgb(9, 11, 15);
        let text = rgb(238, 243, 249);
        let border = rgb(9, 11, 15);
        let corner: DWM_WINDOW_CORNER_PREFERENCE = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &corner as *const _ as *const c_void,
            size_of::<DWM_WINDOW_CORNER_PREFERENCE>() as u32,
        );
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_CAPTION_COLOR,
            &caption as *const _ as *const c_void,
            size_of::<COLORREF>() as u32,
        );
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_TEXT_COLOR,
            &text as *const _ as *const c_void,
            size_of::<COLORREF>() as u32,
        );
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_BORDER_COLOR,
            &border as *const _ as *const c_void,
            size_of::<COLORREF>() as u32,
        );
    }
}

fn status_block_width(width: i32) -> i32 {
    if width < 980 { 132 } else { 198 }
}

const CAPTION_W: i32 = 138;

fn caption_buttons(width: i32, maximized: bool) -> Vec<(HeaderAction, RECT, &'static str)> {
    let top = 0;
    let bottom = HEADER_H;
    let start = width - CAPTION_W;
    let glyphs = [
        (HeaderAction::Minimize, "—"),
        (
            HeaderAction::Maximize,
            if maximized { "❐" } else { "□" },
        ),
        (HeaderAction::Close, "×"),
    ];
    glyphs
        .into_iter()
        .enumerate()
        .map(|(index, (action, glyph))| {
            let left = start + index as i32 * 46;
            (
                action,
                RECT { left, top, right: left + 46, bottom },
                glyph,
            )
        })
        .collect()
}

fn header_buttons(width: i32, read_only: bool) -> Vec<(HeaderAction, RECT, &'static str)> {
    let compact = width < 980;
    let gap = if compact { 6 } else { 8 };
    let take_width = if compact { 66 } else { 82 };
    let small_width = if compact { 42 } else { 46 };
    let mut items: Vec<(HeaderAction, i32, &'static str)> = vec![
        (
            HeaderAction::TakeControl,
            take_width,
            if read_only { "TAKE" } else { "RELEASE" },
        ),
        (HeaderAction::Pin, small_width, "PIN"),
        (HeaderAction::AppOnly, small_width, "APP"),
        (HeaderAction::Settings, if compact { 42 } else { 44 }, "SET"),
    ];
    if !compact {
        items.push((HeaderAction::Fit, 44, "FIT"));
    }

    let total = items.iter().map(|(_, w, _)| *w).sum::<i32>()
        + gap * (items.len().saturating_sub(1) as i32);
    let mut left = width - CAPTION_W - status_block_width(width) - 12 - total;
    let mut result = Vec::with_capacity(items.len());
    for (action, item_width, label) in items {
        let rect = RECT {
            left,
            top: 16,
            right: left + item_width,
            bottom: 48,
        };
        result.push((action, rect, label));
        left += item_width + gap;
    }
    result
}

const SETTINGS_W: i32 = 392;
const SETTINGS_ROW_H: i32 = 40;
const SETTINGS_ROW_GAP: i32 = 6;

fn settings_panel(content: RECT) -> RECT {
    let height = 430.min((content.bottom - content.top - 32).max(320));
    let width = SETTINGS_W.min((content.right - content.left - 48).max(280));
    let left = content.left + ((content.right - content.left) - width) / 2;
    let top = content.top + ((content.bottom - content.top) - height).max(16) / 2;
    RECT {
        left,
        top,
        right: left + width,
        bottom: top + height,
    }
}

fn settings_close_rect(panel: RECT) -> RECT {
    RECT {
        left: panel.right - 46,
        top: panel.top + 16,
        right: panel.right - 14,
        bottom: panel.top + 44,
    }
}

fn settings_rows(panel: RECT) -> Vec<(SettingsAction, RECT)> {
    const ACTIONS: [SettingsAction; 7] = [
        SettingsAction::Control,
        SettingsAction::Pin,
        SettingsAction::AppOnly,
        SettingsAction::Fit,
        SettingsAction::Fullscreen,
        SettingsAction::Reconnect,
        SettingsAction::Close,
    ];
    let start = panel.top + 64;
    let available = (panel.bottom - panel.top) - 64 - 30;
    let row_height = ((available - SETTINGS_ROW_GAP * 6) / 7).clamp(26, SETTINGS_ROW_H);
    ACTIONS
        .into_iter()
        .enumerate()
        .map(|(index, action)| {
            let top = start + index as i32 * (row_height + SETTINGS_ROW_GAP);
            (action, RECT {
                left: panel.left + 16,
                top,
                right: panel.right - 16,
                bottom: top + row_height,
            })
        })
        .collect()
}

fn draw_settings_row(hdc: HDC, rect: RECT, hovered: bool) {
    unsafe {
        let fill_color = if hovered { rgb(24, 33, 46) } else { rgb(18, 24, 33) };
        let region = CreateRoundRectRgn(rect.left, rect.top, rect.right + 1, rect.bottom + 1, 8, 8);
        let brush = CreateSolidBrush(fill_color);
        let _ = FillRgn(hdc, region, brush);
        let _ = DeleteObject(HGDIOBJ(brush.0));
        let _ = DeleteObject(HGDIOBJ(region.0));
    }
}

fn draw_chip(
    hdc: HDC,
    rect: RECT,
    label: &str,
    font: HFONT,
    active: bool,
    hovered: bool,
) {
    let (fill_color, border_color, text_color) = if active {
        (rgb(16, 34, 60), rgb(48, 87, 150), rgb(130, 178, 255))
    } else if hovered {
        (rgb(23, 32, 46), rgb(43, 60, 84), rgb(228, 238, 250))
    } else {
        (rgb(16, 21, 29), rgb(32, 41, 55), rgb(168, 182, 200))
    };
    unsafe {
        let region = CreateRoundRectRgn(
            rect.left,
            rect.top,
            rect.right + 1,
            rect.bottom + 1,
            8,
            8,
        );
        let fill_brush = CreateSolidBrush(fill_color);
        let border_brush = CreateSolidBrush(border_color);
        let _ = FillRgn(hdc, region, fill_brush);
        let _ = FrameRgn(hdc, region, border_brush, 1, 1);
        let _ = DeleteObject(HGDIOBJ(fill_brush.0));
        let _ = DeleteObject(HGDIOBJ(border_brush.0));
        let _ = DeleteObject(HGDIOBJ(region.0));
    }
    draw_text_single_centered(hdc, label, rect, font, text_color);
}

fn source_region(
    frame: &Frame,
    app_mode: bool,
    focus: Option<&FocusRect>,
) -> (i32, i32, i32, i32) {
    let full = (
        0,
        0,
        i32::from(frame.width()),
        i32::from(frame.height()),
    );
    if !app_mode {
        return full;
    }
    let Some(focus) = focus else { return full };
    let left = i32::from(focus.left).min(full.2 - 1);
    let top = i32::from(focus.top).min(full.3 - 1);
    let width = i32::from(focus.width).min(full.2 - left);
    let height = i32::from(focus.height).min(full.3 - top);
    if width < 32 || height < 32 {
        return full;
    }
    (left, top, width, height)
}

fn work_area() -> RECT {
    let mut rect = RECT::default();
    let ok = unsafe {
        SystemParametersInfoW(
            SPI_GETWORKAREA,
            0,
            Some(&mut rect as *mut RECT as *mut c_void),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    if ok.is_err() || rect.right <= rect.left || rect.bottom <= rect.top {
        return RECT {
            left: 0,
            top: 0,
            right: unsafe { GetSystemMetrics(SM_CXSCREEN) },
            bottom: unsafe { GetSystemMetrics(SM_CYSCREEN) },
        };
    }
    rect
}

fn draw_text_single_centered(
    hdc: HDC,
    text: &str,
    mut rect: RECT,
    font: HFONT,
    color: COLORREF,
) {
    unsafe {
        if font.0.is_null() {
            return;
        }
        let old = SelectObject(hdc, HGDIOBJ(font.0));
        SetBkMode(hdc, TRANSPARENT);
        SetTextColor(hdc, color);
        let mut wide: Vec<u16> = text.encode_utf16().collect();
        DrawTextW(
            hdc,
            &mut wide,
            &mut rect,
            windows::Win32::Graphics::Gdi::DT_CENTER
                | windows::Win32::Graphics::Gdi::DT_SINGLELINE
                | windows::Win32::Graphics::Gdi::DT_VCENTER
                | windows::Win32::Graphics::Gdi::DT_NOPREFIX,
        );
        let _ = SelectObject(hdc, old);
    }
}

fn fill(hdc: HDC, rect: RECT, color: COLORREF) {
    unsafe {
        let brush = CreateSolidBrush(color);
        FillRect(hdc, &rect, brush);
        let _ = DeleteObject(HGDIOBJ(brush.0));
    }
}

fn draw_soft_shadow(hdc: HDC, panel: RECT, spread: i32, opacity: f32) {
    let pw = panel.right - panel.left;
    let ph = panel.bottom - panel.top;
    if pw <= 0 || ph <= 0 {
        return;
    }
    let w = pw + spread * 2;
    let h = ph + spread * 2;
    let mut bmi = BITMAPINFO::default();
    bmi.bmiHeader = BITMAPINFOHEADER {
        biSize: size_of::<BITMAPINFOHEADER>() as u32,
        biWidth: w,
        biHeight: -h,
        biPlanes: 1,
        biBitCount: 32,
        biCompression: BI_RGB.0,
        ..Default::default()
    };
    let mut bits: *mut c_void = ptr::null_mut();
    let bitmap = unsafe { CreateDIBSection(hdc, &bmi, DIB_RGB_COLORS, &mut bits, None, 0) };
    let Ok(bitmap) = bitmap else {
        return;
    };
    if bits.is_null() {
        let _ = unsafe { DeleteObject(HGDIOBJ(bitmap.0)) };
        return;
    }
    let radius = 10.0f32;
    let hw = pw as f32 / 2.0;
    let hh = ph as f32 / 2.0;
    let pixels = unsafe { std::slice::from_raw_parts_mut(bits as *mut u8, (w * h * 4) as usize) };
    pixels.fill(0);
    for y in 0..h {
        for x in 0..w {
            let rx = x as f32 - spread as f32;
            let ry = y as f32 - spread as f32;
            let qx = (rx - hw).abs() - (hw - radius);
            let qy = (ry - hh).abs() - (hh - radius);
            let outside = qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - radius;
            let t = (1.0 - outside / spread as f32).clamp(0.0, 1.0);
            let alpha = (t * t * opacity * 255.0).round() as u8;
            if alpha == 0 {
                continue;
            }
            let idx = ((y * w + x) * 4) as usize;
            pixels[idx + 3] = alpha;
        }
    }
    let src = unsafe { CreateCompatibleDC(hdc) };
    let old = unsafe { SelectObject(src, HGDIOBJ(bitmap.0)) };
    let blend = BLENDFUNCTION {
        BlendOp: AC_SRC_OVER as u8,
        BlendFlags: 0,
        SourceConstantAlpha: 255,
        AlphaFormat: AC_SRC_ALPHA as u8,
    };
    let _ = unsafe {
        AlphaBlend(
            hdc,
            panel.left - spread,
            panel.top - spread,
            w,
            h,
            src,
            0,
            0,
            w,
            h,
            blend,
        )
    };
    unsafe {
        let _ = SelectObject(src, old);
        let _ = DeleteObject(HGDIOBJ(bitmap.0));
        let _ = DeleteDC(src);
    }
}

fn intersect(a: RECT, b: RECT) -> RECT {
    RECT {
        left: a.left.max(b.left),
        top: a.top.max(b.top),
        right: a.right.min(b.right),
        bottom: a.bottom.min(b.bottom),
    }
}

fn intersects(a: RECT, b: RECT) -> bool {
    a.right > b.left && a.left < b.right && a.bottom > b.top && a.top < b.bottom
}

fn inflate(rect: RECT, margin: i32) -> RECT {
    RECT {
        left: rect.left - margin,
        top: rect.top - margin,
        right: rect.right + margin,
        bottom: rect.bottom + margin,
    }
}

fn union_rect(previous: Option<RECT>, next: RECT) -> Option<RECT> {
    if next.right <= next.left || next.bottom <= next.top {
        return previous;
    }
    Some(match previous {
        Some(rect) => RECT {
            left: rect.left.min(next.left),
            top: rect.top.min(next.top),
            right: rect.right.max(next.right),
            bottom: rect.bottom.max(next.bottom),
        },
        None => next,
    })
}

fn union_cursor(previous: Option<RECT>, next: Option<RECT>) -> Option<RECT> {
    let mut result = None;
    if let Some(rect) = previous {
        result = union_rect(result, inflate(rect, 8));
    }
    if let Some(rect) = next {
        result = union_rect(result, inflate(rect, 8));
    }
    result
}

fn short_error(text: &str, max_chars: usize) -> String {
    let cleaned = text.split('\n').next().unwrap_or(text).trim();
    if cleaned.chars().count() <= max_chars {
        cleaned.to_owned()
    } else {
        let mut shortened: String = cleaned.chars().take(max_chars.saturating_sub(1)).collect();
        shortened.push('…');
        shortened
    }
}

fn draw_text(hdc: HDC, text: &str, mut rect: RECT, font: HFONT, color: COLORREF) {
    unsafe {
        if font.0.is_null() {
            return;
        }
        let old = SelectObject(hdc, HGDIOBJ(font.0));
        SetBkMode(hdc, TRANSPARENT);
        SetTextColor(hdc, color);
        let mut wide: Vec<u16> = text.encode_utf16().collect();
        DrawTextW(
            hdc,
            &mut wide,
            &mut rect,
            windows::Win32::Graphics::Gdi::DT_LEFT
                | windows::Win32::Graphics::Gdi::DT_SINGLELINE
                | windows::Win32::Graphics::Gdi::DT_VCENTER
                | windows::Win32::Graphics::Gdi::DT_NOPREFIX,
        );
        let _ = SelectObject(hdc, old);
    }
}

fn draw_text_cell(hdc: HDC, text: &str, mut rect: RECT, font: HFONT, color: COLORREF) {
    unsafe {
        if font.0.is_null() {
            return;
        }
        let old = SelectObject(hdc, HGDIOBJ(font.0));
        SetBkMode(hdc, TRANSPARENT);
        SetTextColor(hdc, color);
        let mut wide: Vec<u16> = text.encode_utf16().collect();
        DrawTextW(
            hdc,
            &mut wide,
            &mut rect,
            windows::Win32::Graphics::Gdi::DT_CENTER
                | windows::Win32::Graphics::Gdi::DT_SINGLELINE
                | windows::Win32::Graphics::Gdi::DT_VCENTER
                | windows::Win32::Graphics::Gdi::DT_NOPREFIX,
        );
        let _ = SelectObject(hdc, old);
    }
}

fn draw_text_centered(hdc: HDC, text: &str, mut rect: RECT, font: HFONT, color: COLORREF) {    unsafe {
        if font.0.is_null() {
            return;
        }
        let old = SelectObject(hdc, HGDIOBJ(font.0));
        SetBkMode(hdc, TRANSPARENT);
        SetTextColor(hdc, color);
        let mut wide: Vec<u16> = text.encode_utf16().collect();
        DrawTextW(
            hdc,
            &mut wide,
            &mut rect,
            windows::Win32::Graphics::Gdi::DT_CENTER
                | windows::Win32::Graphics::Gdi::DT_WORDBREAK
                | windows::Win32::Graphics::Gdi::DT_NOPREFIX,
        );
        let _ = SelectObject(hdc, old);
    }
}

unsafe fn make_font(size: i32, weight: u32) -> HFONT {
    CreateFontW(
        -size,
        0,
        0,
        0,
        weight as i32,
        0,
        0,
        0,
        DEFAULT_CHARSET.0 as u32,
        OUT_DEFAULT_PRECIS.0 as u32,
        CLIP_DEFAULT_PRECIS.0 as u32,
        CLEARTYPE_QUALITY.0 as u32,
        (DEFAULT_PITCH.0 | FF_DONTCARE.0) as u32,
        w!("Segoe UI"),
    )
}

fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    COLORREF(u32::from(r) | (u32::from(g) << 8) | (u32::from(b) << 16))
}

fn accent() -> COLORREF {
    rgb(76, 141, 255)
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}
