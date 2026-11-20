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
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DWM_WINDOW_CORNER_PREFERENCE, DWMWA_BORDER_COLOR, DWMWA_CAPTION_COLOR,
    DWMWA_TEXT_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE,
    DWMWCP_ROUND, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, AlphaBlend, BLENDFUNCTION, BeginPaint, BI_RGB, BITMAPINFO,
    BITMAPINFOHEADER, BitBlt, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, CreateCompatibleBitmap,
    CreateCompatibleDC, CreateDIBSection, CreateFontW, CreateSolidBrush, DEFAULT_CHARSET,
    DEFAULT_PITCH, DIB_RGB_COLORS, DeleteDC, DeleteObject, DrawTextW, EndPaint, FF_DONTCARE,
    FW_NORMAL, FW_SEMIBOLD, FillRect, HALFTONE, HBRUSH, HDC, HFONT, HGDIOBJ, InvalidateRect,
    OUT_DEFAULT_PRECIS, PAINTSTRUCT, SRCCOPY, SelectObject, SetBkMode, SetStretchBltMode,
    SetTextColor, StretchDIBits, TRANSPARENT, UpdateWindow,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForWindow, SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, MapVirtualKeyW, SetFocus, MAPVK_VK_TO_VSC_EX, VK_F4,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, CREATESTRUCTW, CS_HREDRAW, CS_VREDRAW, DefWindowProcW, DestroyWindow,
    DispatchMessageW, DI_NORMAL, DrawIconEx, GWLP_USERDATA, GetClientRect, GetMessageW,
    GetSystemMetrics,
    GetWindowLongPtrW, HCURSOR, HICON, HTCLIENT, ICON_BIG, ICON_SMALL, IDC_ARROW, IMAGE_ICON,
    KillTimer, LR_SHARED, LoadCursorW, LoadImageW, MINMAXINFO, MSG, PostQuitMessage,
    RegisterClassW, SM_CXICON, SM_CXSCREEN, SM_CXSMICON, SM_CYSCREEN, SW_SHOW, SendMessageW,
    SetCursor, SetTimer, SetWindowLongPtrW, ShowWindow, TranslateMessage, WM_CLOSE, WM_CREATE,
    WM_DESTROY, WM_DPICHANGED, WM_ERASEBKGND, WM_GETMINMAXINFO, WM_KEYDOWN, WM_KEYUP,
    WM_KILLFOCUS, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEACTIVATE,
    WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCCREATE, WM_NCDESTROY, WM_PAINT, WM_RBUTTONDOWN,
    WM_RBUTTONUP, WM_SETCURSOR, WM_SETICON, WM_SIZE, WM_SYSKEYDOWN, WM_SYSKEYUP, WM_TIMER,
    WNDCLASSW, WS_OVERLAPPEDWINDOW, WS_VISIBLE,
};
use windows::core::{PCWSTR, w};

use crate::childsession::{
    ChildCredential, PipeCloser, create_child_session_transport, load_child_credential,
    open_child_session_pipe,
};
use crate::rdp::{Frame, InputCommand, RdpEvent, RdpHandle};

pub const APP_TITLE: &str = "CUA Local Session";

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
            style: CS_HREDRAW | CS_VREDRAW,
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

        let screen_width = GetSystemMetrics(SM_CXSCREEN);
        let screen_height = GetSystemMetrics(SM_CYSCREEN);
        let window_width = window_width.min(screen_width - 24).max(720);
        let window_height = window_height.min(screen_height - 80).max(480);
        let x = (screen_width - window_width) / 2;
        let y = (screen_height - window_height) / 2 - 16;

        let hwnd = CreateWindowExW(
            Default::default(),
            class_name,
            PCWSTR::from_raw(wide(&APP_TITLE).as_ptr()),
            WS_OVERLAPPEDWINDOW | WS_VISIBLE,
            x,
            y,
            window_width,
            window_height,
            None,
            None,
            instance,
            Some(app_ptr as *const c_void),
        )
        .context("CreateWindowExW")?;

        let _ = ShowWindow(hwnd, SW_SHOW);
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
    pressed_keys: HashSet<u16>,
    last_mouse: Option<(u16, u16)>,
    pointer_bitmap: Option<Arc<ironrdp_graphics::pointer::DecodedPointer>>,
    pointer_visible: bool,
    pointer_known: bool,
    pointer_x: u16,
    pointer_y: u16,
    left_down: bool,
    right_down: bool,
    middle_down: bool,
    started_at: Instant,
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
            pressed_keys: HashSet::new(),
            last_mouse: None,
            pointer_bitmap: None,
            pointer_visible: false,
            pointer_known: false,
            pointer_x: 0,
            pointer_y: 0,
            left_down: false,
            right_down: false,
            middle_down: false,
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
        while let Ok(event) = self.event_rx.try_recv() {
            match event {
                RdpEvent::Status(status) => {
                    self.status = status;
                    self.error = None;
                }
                RdpEvent::Connected { width, height } => {
                    self.connected = true;
                    self.error = None;
                    self.status = format!("Connected · {width}×{height}");
                }
                RdpEvent::Frame(frame) => {
                    if self.frame.as_ref().map(|f| f.seq) != Some(frame.seq) {
                        self.frame = Some(frame);
                        self.frames_since += 1;
                        let _ = unsafe { InvalidateRect(self.hwnd, None, false) };
                    }
                }
                RdpEvent::PointerDefault => {
                    self.pointer_bitmap = None;
                    self.pointer_visible = true;
                    let _ = unsafe { InvalidateRect(self.hwnd, None, false) };
                }
                RdpEvent::PointerHidden => {
                    self.pointer_visible = false;
                    let _ = unsafe { InvalidateRect(self.hwnd, None, false) };
                }
                RdpEvent::PointerPosition { x, y } => {
                    self.pointer_x = x;
                    self.pointer_y = y;
                    self.pointer_known = true;
                    let _ = unsafe { InvalidateRect(self.hwnd, None, false) };
                }
                RdpEvent::PointerBitmap(pointer) => {
                    self.pointer_bitmap = Some(pointer);
                    self.pointer_visible = true;
                    let _ = unsafe { InvalidateRect(self.hwnd, None, false) };
                }
                RdpEvent::Error(error) => self.set_error(error),
                RdpEvent::Disconnected => {
                    self.connected = false;
                    if self.error.is_none() {
                        self.status = "Disconnected".to_owned();
                    }
                }
            }
        }

        if self.last_fps_at.elapsed() >= Duration::from_secs(1) {
            self.fps = self.frames_since as f32 / self.last_fps_at.elapsed().as_secs_f32();
            self.frames_since = 0;
            self.last_fps_at = Instant::now();
        }
        let _ = unsafe { InvalidateRect(self.hwnd, None, false) };
    }

    fn paint(&mut self) {
        unsafe {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(self.hwnd, &mut ps);
            let mut client = RECT::default();
            let _ = GetClientRect(self.hwnd, &mut client);
            let width = client.right.max(1);
            let height = client.bottom.max(1);

            let memdc = CreateCompatibleDC(hdc);
            let bmp = CreateCompatibleBitmap(hdc, width, height);
            let old = SelectObject(memdc, HGDIOBJ(bmp.0));

            fill(memdc, RECT { left: 0, top: 0, right: width, bottom: height }, rgb(9, 11, 15));

            let header = 52;
            let footer = 30;
            let content = RECT {
                left: 0,
                top: header,
                right: width,
                bottom: (height - footer).max(header + 1),
            };

            // Header: a restrained dark strip, no custom non-client drag handling.
            fill(memdc, RECT { left: 0, top: 0, right: width, bottom: header }, rgb(9, 11, 15));
            fill(memdc, RECT { left: 0, top: 0, right: 4, bottom: header }, accent());
            fill(memdc, RECT { left: 0, top: header - 1, right: width, bottom: header }, rgb(28, 34, 45));

            draw_text(memdc, "CUA", RECT { left: 20, top: 9, right: 120, bottom: 31 }, self.font_title, rgb(238, 243, 249));
            draw_text(memdc, "LOCAL CHILD SESSION", RECT { left: 21, top: 29, right: 260, bottom: 46 }, self.font_tiny, rgb(126, 139, 157));

            let status_color = if self.error.is_some() {
                rgb(248, 113, 113)
            } else if self.connected {
                rgb(52, 211, 153)
            } else {
                rgb(251, 191, 36)
            };
            let dot = RECT { left: width - 192, top: 21, right: width - 184, bottom: 29 };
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
                RECT { left: width - 176, top: 15, right: width - 16, bottom: 36 },
                self.font_small,
                rgb(206, 216, 229),
            );
            draw_text(
                memdc,
                "RDP  ·  LOOPBACK",
                RECT { left: width - 192, top: 31, right: width - 16, bottom: 47 },
                self.font_tiny,
                rgb(103, 116, 134),
            );

            // Content: near-black canvas, remote frame letterboxed without filtering surprises.
            fill(memdc, content, rgb(4, 6, 9));

            if let Some(frame) = &self.frame {
                let dst = fit_rect(content, frame.width as i32, frame.height as i32);
                let mut bmi = BITMAPINFO::default();
                bmi.bmiHeader = BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: frame.width as i32,
                    biHeight: -(frame.height as i32),
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                };
                let _ = SetStretchBltMode(memdc, HALFTONE);
                StretchDIBits(
                    memdc,
                    dst.left,
                    dst.top,
                    dst.right - dst.left,
                    dst.bottom - dst.top,
                    0,
                    0,
                    frame.width as i32,
                    frame.height as i32,
                    Some(frame.data.as_ptr() as *const c_void),
                    &bmi,
                    DIB_RGB_COLORS,
                    SRCCOPY,
                );
                self.draw_pointer(memdc, dst, frame);
            } else {
                let message = short_error(
                    self.error
                        .as_deref()
                        .unwrap_or("Establishing local RDP transport…"),
                    220,
                );
                let message_rect = RECT {
                    left: content.left + 32,
                    top: content.top + (content.bottom - content.top) / 2 - 88,
                    right: content.right - 32,
                    bottom: content.top + (content.bottom - content.top) / 2 + 88,
                };
                draw_text_centered(
                    memdc,
                    &message,
                    message_rect,
                    self.font_body,
                    if self.error.is_some() { rgb(248, 113, 113) } else { rgb(148, 163, 184) },
                );
            }

            // Footer: session telemetry, deliberately quiet.
            fill(memdc, RECT { left: 0, top: height - footer, right: width, bottom: height }, rgb(13, 16, 21));
            fill(memdc, RECT { left: 0, top: height - footer, right: width, bottom: height - footer + 1 }, rgb(28, 34, 45));
            let elapsed = self.started_at.elapsed().as_secs();
            let uptime = format!("{:02}:{:02}", elapsed / 60, elapsed % 60);
            let left_status = if let Some(error) = &self.error {
                format!("  {}", short_error(error, 92))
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
                RECT { left: 12, top: height - footer + 6, right: width - 260, bottom: height - 3 },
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
                RECT { left: width - 330, top: height - footer + 6, right: width - 12, bottom: height - 3 },
                self.font_tiny,
                rgb(92, 105, 123),
            );

            let _ = BitBlt(hdc, 0, 0, width, height, memdc, 0, 0, SRCCOPY);
            let _ = SelectObject(memdc, old);
            let _ = DeleteObject(HGDIOBJ(bmp.0));
            let _ = DeleteDC(memdc);
            let _ = EndPaint(self.hwnd, &ps);
        }
    }

    fn on_mouse_move(&mut self, x: i32, y: i32) {
        if let Some((rx, ry)) = self.map_mouse(x, y) {
            if !self.pointer_known {
                self.pointer_x = rx;
                self.pointer_y = ry;
                self.pointer_visible = true;
                let _ = unsafe { InvalidateRect(self.hwnd, None, false) };
            }
            if self.last_mouse != Some((rx, ry)) {
                self.last_mouse = Some((rx, ry));
                self.send_mouse(PointerFlags::MOVE, 0, rx, ry);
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
        let mut client = RECT::default();
        unsafe {
            let _ = GetClientRect(self.hwnd, &mut client);
        }
        let content = RECT {
            left: 0,
            top: 52,
            right: client.right.max(1),
            bottom: (client.bottom - 30).max(53),
        };
        let dst = fit_rect(content, frame.width as i32, frame.height as i32);
        if x < dst.left || x >= dst.right || y < dst.top || y >= dst.bottom {
            return None;
        }
        let nx = ((x - dst.left) as f64 / (dst.right - dst.left).max(1) as f64
            * f64::from(frame.width)) as u16;
        let ny = ((y - dst.top) as f64 / (dst.bottom - dst.top).max(1) as f64
            * f64::from(frame.height)) as u16;
        Some((nx.min(frame.width.saturating_sub(1)), ny.min(frame.height.saturating_sub(1))))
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

    fn draw_pointer(&self, hdc: HDC, dst: RECT, frame: &Frame) {
        if !self.pointer_visible {
            return;
        }

        let scale_x = (dst.right - dst.left) as f32 / frame.width.max(1) as f32;
        let scale_y = (dst.bottom - dst.top) as f32 / frame.height.max(1) as f32;

        if let Some(pointer) = &self.pointer_bitmap {
            let scale = scale_x.min(scale_y);
            let x = dst.left as f32 + (self.pointer_x as f32 * scale_x)
                - (pointer.hotspot_x as f32 * scale);
            let y = dst.top as f32 + (self.pointer_y as f32 * scale_y)
                - (pointer.hotspot_y as f32 * scale);
            draw_alpha_pointer(hdc, pointer, x.round() as i32, y.round() as i32, scale);
        } else if let Ok(cursor) = unsafe { LoadCursorW(None, IDC_ARROW) } {
            let icon = HICON(cursor.0);
            let x = (dst.left as f32 + self.pointer_x as f32 * scale_x).round() as i32;
            let y = (dst.top as f32 + self.pointer_y as f32 * scale_y).round() as i32;
            let _ = unsafe {
                DrawIconEx(
                    hdc,
                    x,
                    y,
                    icon,
                    0,
                    0,
                    0,
                    None,
                    DI_NORMAL,
                )
            };
        }
    }
}

impl Drop for ViewerApp {
    fn drop(&mut self) {
        self.shutdown();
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
            self.font_title = make_font(18, FW_SEMIBOLD.0);
            self.font_body = make_font(13, FW_NORMAL.0);
            self.font_small = make_font(11, FW_SEMIBOLD.0);
            self.font_tiny = make_font(10, FW_NORMAL.0);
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
                let extended = (lparam.0 >> 24) & 1 != 0;
                if !app.on_key(vk, down, extended) {
                    return DefWindowProcW(hwnd, msg, wparam, lparam);
                }
            }
            LRESULT(0)
        }
        WM_SETCURSOR => {
            if ((lparam.0 as u32) & 0xffff) == HTCLIENT {
                let _ = unsafe { SetCursor(HCURSOR(ptr::null_mut())) };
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
                (*info).ptMinTrackSize.x = 720;
                (*info).ptMinTrackSize.y = 480;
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

fn draw_alpha_pointer(
    hdc: HDC,
    pointer: &ironrdp_graphics::pointer::DecodedPointer,
    x: i32,
    y: i32,
    scale: f32,
) {
    let width = pointer.width as i32;
    let height = pointer.height as i32;
    if width <= 0 || height <= 0 {
        return;
    }
    let expected = (width as usize) * (height as usize) * 4;
    if pointer.bitmap_data.len() != expected {
        return;
    }

    let dest_width = ((width as f32) * scale).round().max(1.0) as i32;
    let dest_height = ((height as f32) * scale).round().max(1.0) as i32;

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
    let bitmap = unsafe {
        CreateDIBSection(hdc, &bmi, DIB_RGB_COLORS, &mut bits, None, 0)
    };
    let Ok(bitmap) = bitmap else {
        return;
    };

    unsafe {
        ptr::copy_nonoverlapping(pointer.bitmap_data.as_ptr(), bits as *mut u8, expected);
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
            x,
            y,
            dest_width,
            dest_height,
            src,
            0,
            0,
            width,
            height,
            blend,
        )
    };
    unsafe {
        let _ = SelectObject(src, old);
        let _ = DeleteObject(HGDIOBJ(bitmap.0));
        let _ = DeleteDC(src);
    }
}

fn fit_rect(bounds: RECT, src_w: i32, src_h: i32) -> RECT {
    let bw = (bounds.right - bounds.left).max(1);
    let bh = (bounds.bottom - bounds.top).max(1);
    let scale = (bw as f64 / src_w.max(1) as f64).min(bh as f64 / src_h.max(1) as f64);
    let w = (src_w as f64 * scale).round() as i32;
    let h = (src_h as f64 * scale).round() as i32;
    let x = bounds.left + (bw - w) / 2;
    let y = bounds.top + (bh - h) / 2;
    RECT {
        left: x,
        top: y,
        right: x + w,
        bottom: y + h,
    }
}

fn fill(hdc: HDC, rect: RECT, color: COLORREF) {
    unsafe {
        let brush = CreateSolidBrush(color);
        FillRect(hdc, &rect, brush);
        let _ = DeleteObject(HGDIOBJ(brush.0));
    }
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

fn draw_text_centered(hdc: HDC, text: &str, mut rect: RECT, font: HFONT, color: COLORREF) {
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
