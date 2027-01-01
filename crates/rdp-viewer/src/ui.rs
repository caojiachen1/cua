use std::collections::HashSet;
use std::ffi::c_void;
use std::mem::size_of;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::ptr;
#[cfg(windows)]
use std::os::windows::process::CommandExt;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use ironrdp_pdu::input::fast_path::{FastPathInputEvent, KeyboardFlags};
use ironrdp_pdu::input::mouse::{MousePdu, PointerFlags};
use serde_json::Value;
use tracing::info;
use windows::Win32::Foundation::{
    COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM,
};
use windows::Win32::Graphics::Dwm::{
    DWM_WINDOW_CORNER_PREFERENCE, DWMWA_BORDER_COLOR, DWMWA_CAPTION_COLOR,
    DWMWA_TEXT_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE,
    DWMWCP_ROUND, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, AlphaBlend, BLENDFUNCTION, BeginPaint, BI_RGB, BITMAPINFO,    BITMAPINFOHEADER, BitBlt, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, COLORONCOLOR,
    ClientToScreen, CreateCompatibleBitmap,
    CreateCompatibleDC, CreateDIBSection, CreateFontW, CreatePen, CreateRoundRectRgn, CreateSolidBrush,
    DEFAULT_CHARSET, DEFAULT_PITCH, DIB_RGB_COLORS, DeleteDC, DeleteObject, DrawTextW, Ellipse, EndPaint,
    FF_DONTCARE, FW_NORMAL, FW_SEMIBOLD, FillRect, FillRgn, FrameRgn, GetMonitorInfoW,
    GetTextExtentPoint32W, HALFTONE, SetDIBitsToDevice,
    HBRUSH, HDC, HFONT, HGDIOBJ, HBITMAP, InvalidateRect, IntersectClipRect,
    MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromRect, MonitorFromWindow, OUT_DEFAULT_PRECIS,
    PAINTSTRUCT, SRCCOPY, SaveDC, RestoreDC, PS_SOLID,
    SelectObject, SetBkMode, SetStretchBltMode, SetTextColor, StretchDIBits, TRANSPARENT,
    ScreenToClient, UpdateWindow,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_INFO, NIM_ADD, NIM_DELETE, NIM_MODIFY,
    NOTIFYICONDATAW, Shell_NotifyIconW,
};
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForSystem, GetDpiForWindow,
    GetDpiForMonitor, MDT_EFFECTIVE_DPI, SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, GetCapture, GetFocus, GetKeyState, MapVirtualKeyW, ReleaseCapture, SetCapture, SetFocus,
    TrackMouseEvent, TRACKMOUSEEVENT, TME_LEAVE,
    MAPVK_VK_TO_VSC_EX, VK_LBUTTON, VK_CAPITAL, VK_CONTROL, VK_ESCAPE, VK_F11, VK_F4, VK_SHIFT,
};
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, CREATESTRUCTW, CS_DBLCLKS, CS_HREDRAW,
    CS_VREDRAW, DefWindowProcW, DestroyMenu, DestroyWindow, DispatchMessageW, DI_NORMAL,
    DrawIconEx, GWLP_USERDATA, GetClientRect, GetMessageW, GetSystemMetrics, GetWindowRect,
    GetWindowLongPtrW, GetCursorPos, GetForegroundWindow, GWL_EXSTYLE, GWL_STYLE, HICON, HTCLIENT, HTCAPTION,
    HTBOTTOM, HTBOTTOMLEFT, HTBOTTOMRIGHT, HTLEFT, HTRIGHT, HTTOP, HTTOPLEFT, HTTOPRIGHT,
    HWND_NOTOPMOST, HWND_TOP, HWND_TOPMOST, ICON_BIG, IsIconic, IsWindowVisible, IsZoomed,
    ICON_SMALL, IDC_ARROW, IDC_SIZENESW, IDC_SIZENS, IDC_SIZENWSE, IDC_SIZEWE,
    IMAGE_ICON, KillTimer, LR_SHARED, LoadCursorW, LoadImageW, SetCursor, WM_SETCURSOR,
    MF_CHECKED, MF_GRAYED, MF_OWNERDRAW, MF_STRING, MINMAXINFO, MSG,
    MIM_BACKGROUND, MIM_APPLYTOSUBMENUS, MENUINFO, SetMenuInfo,
    MessageBoxW, MB_YESNO, MB_ICONWARNING, MB_DEFBUTTON2, IDYES,
    PostMessageW,
    PostQuitMessage, RegisterClassW, SetForegroundWindow, SM_CXICON, SM_CXSCREEN,
    SM_CXSMICON, SM_CYSCREEN, SPI_GETWORKAREA, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE,
    SWP_NOSIZE, SWP_NOZORDER, SW_HIDE, SW_MAXIMIZE, SW_MINIMIZE, SW_RESTORE, SW_SHOW,
    SW_SHOWNOACTIVATE, SW_SHOWNA, MA_ACTIVATE, MA_NOACTIVATE, WS_EX_APPWINDOW, WS_EX_NOACTIVATE, WS_EX_TOPMOST,
    SendMessageW, SetTimer, SetWindowLongPtrW, SetWindowPos, ShowWindow,
    SystemParametersInfoW, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, TPM_RETURNCMD, TPM_RIGHTBUTTON,
    TrackPopupMenuEx, TranslateMessage, WM_CLOSE,
    WM_CREATE, WM_CAPTURECHANGED, WM_DESTROY, WM_DPICHANGED,
    WM_DRAWITEM, WM_MEASUREITEM, WM_ERASEBKGND, WM_GETMINMAXINFO, WM_KEYDOWN, WM_KEYUP, WM_KILLFOCUS, WM_LBUTTONDOWN,
    WM_LBUTTONDBLCLK, WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEACTIVATE,
    WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_MOVE, WM_NCMOUSEMOVE,
    WM_NCCREATE, WM_NCDESTROY, WM_NCCALCSIZE, WM_NCHITTEST, WM_NCLBUTTONDOWN, WM_PAINT,
    WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SETICON,
    WM_SIZE, WM_SYSKEYDOWN, WM_SYSKEYUP, WM_SYSCOMMAND, WM_TIMER, WINDOW_EX_STYLE, WINDOW_STYLE, WNDCLASSW,
    WM_SIZING, WM_EXITSIZEMOVE,
    WS_MAXIMIZEBOX, WS_MINIMIZEBOX, WS_POPUP, WS_SYSMENU, WS_VISIBLE,
};
use windows::core::{PCWSTR, w};

mod pip;
mod scale;
mod settings_window;

use crate::childsession::{
    ChildCredential, PipeCloser, create_child_session_transport, load_child_credential,
    open_child_session_pipe,
};
use crate::appfocus::{AppFocusWatcher, WgcStream};
use crate::wgc::{WgcFrame, WgcReader};
use crate::rdp::{DirtyRect, FocusRect, Frame, InputCommand, RdpCodec, RdpEvent, RdpHandle, WM_APP_FRAME};
use crate::hostpipe::{HostCommand, HostPipeHandle, HostRequest};
use crate::cursorpipe::CursorPipeHandle;

pub const APP_TITLE: &str = "Cua 观察窗";

fn wgc_log(message: &str) {
    use std::io::Write;
    let path = std::env::var_os("LOCALAPPDATA")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("cua")
        .join("viewer-wgc.log");
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = writeln!(
            file,
            "{} {message}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0)
        );
    }
}

fn windowed_style() -> WINDOW_STYLE {
    // No WS_THICKFRAME: the shell paints a light 1px sizing frame around a
    // thick-frame window even when the caption is dark, and that is the white
    // outline around the picture-in-picture. Edge resizing is handled in
    // WM_NCLBUTTONDOWN / WM_MOUSEMOVE instead.
    WS_POPUP | WS_MINIMIZEBOX | WS_MAXIMIZEBOX | WS_SYSMENU
}

const HEADER_H: i32 = 32;
const FOOTER_H: i32 = 26;
const MIN_CLIENT_W: i32 = 360;
const MIN_CLIENT_H: i32 = 220;
// Keep this clear of WM_APP_FRAME (0x8001), which the RDP client posts for
// every frame. Sharing that value made Explorer's tray callbacks land in the
// frame handler, so right-clicking the tray icon never opened the menu.
const WM_TRAY: u32 = 0x8003;
// Destroy only after the current callback has unwound. WM_NCDESTROY
// frees ViewerApp, including the channel used to acknowledge host requests.
const WM_EXIT_VIEWER: u32 = 0x8004;
const WM_TRAY_REFRESH: u32 = 0x8002;
const TRAY_MENU_SCALE: f32 = 0.92;

#[repr(C)]
struct MenuMeasureItem {
    ctl_type: u32,
    ctl_id: u32,
    item_id: u32,
    item_width: u32,
    item_height: u32,
    item_data: usize,
}

#[repr(C)]
struct MenuDrawItem {
    ctl_type: u32,
    ctl_id: u32,
    item_id: u32,
    item_action: u32,
    item_state: u32,
    hwnd_item: HWND,
    hdc: HDC,
    rc_item: RECT,
    item_data: usize,
}

const ODS_SELECTED: u32 = 0x0001;
const ODS_GRAYED: u32 = 0x0002;
const ODS_DISABLED: u32 = 0x0004;
const ODS_CHECKED: u32 = 0x0008;

#[derive(Clone, Debug)]
pub struct Args {
    pub width: u16,
    pub height: u16,
    pub window_width: i32,
    pub window_height: i32,
    pub scale_factor: u32,
    pub title: String,
    pub pipe: Option<Vec<u16>>,
    pub username: Option<String>,
    pub password: Option<String>,
    pub domain: Option<String>,
    pub read_only: bool,
    pub no_cursor: bool,
    pub codec: RdpCodec,
    pub host_pipe: Option<String>,
    pub data_dir: Option<PathBuf>,
    pub window_width_explicit: bool,
    pub codec_explicit: bool,
    pub start_maximized: bool,
    pub fit_desktop_to_window: bool,
    /// Start in the tray. `cua session start` keeps the viewer hidden by
    /// default, so the session can run in the background without covering the
    /// console desktop.
    pub start_hidden: bool,
    /// Leave the console user's Run lists and logon tasks alone. `cua session
    /// start --keep-startup` sets this; otherwise the viewer quarantines them
    /// so the child session does not replay the user's startup apps.
    pub keep_startup: bool,
    /// Watchdog mode: restore an interrupted startup quarantine and exit.
    pub restore_startup: bool,
}

impl Args {
    pub fn parse() -> Result<Self> {
        Self::parse_from(std::env::args().skip(1))
    }

    fn parse_from(mut iter: impl Iterator<Item = String>) -> Result<Self> {
        let mut args = Self {
            width: 0,
            height: 0,
            window_width: 1280,
            window_height: 900,
            scale_factor: 100,
            title: APP_TITLE.to_owned(),
            pipe: None,
            username: None,
            password: None,
            domain: None,
            read_only: true,
            no_cursor: false,
            codec: RdpCodec::Clear,
            host_pipe: None,
            data_dir: None,
            window_width_explicit: false,
            codec_explicit: false,
            start_maximized: false,
            fit_desktop_to_window: false,
            start_hidden: false,
            keep_startup: false,
            restore_startup: false,
        };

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
                "--window-width" => {
                    args.window_width = iter
                        .next()
                        .context("missing value for --window-width")?
                        .parse()
                        .context("invalid --window-width")?;
                    args.window_width_explicit = true;
                }
                "--window-height" => {
                    args.window_height = iter
                        .next()
                        .context("missing value for --window-height")?
                        .parse()
                        .context("invalid --window-height")?;
                    args.window_width_explicit = true;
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
                "--interactive" => args.read_only = false,
                "--no-cursor" => args.no_cursor = true,
                "--read-only" => {
                    args.read_only = true;
                }
                "--start-hidden" => {
                    args.start_hidden = true;
                }
                "--keep-startup" => {
                    args.keep_startup = true;
                }
                "--restore-startup" => {
                    args.restore_startup = true;
                }
                "--host-pipe" => {
                    args.host_pipe = Some(iter.next().context("missing value for --host-pipe")?);
                }
                "--data-dir" => {
                    args.data_dir = Some(PathBuf::from(
                        iter.next().context("missing value for --data-dir")?,
                    ));
                }
                "--codec" => {
                    let value = iter.next().context("missing value for --codec")?;
                    args.codec = RdpCodec::parse(&value)
                        .ok_or_else(|| anyhow!("invalid --codec (expected clear or smooth): {value}"))?;
                    args.codec_explicit = true;
                }
                "--maximize" => args.start_maximized = true,
                "--fit-desktop" => args.fit_desktop_to_window = true,
                "--no-maximize" | "--windowed" => {
                    args.start_maximized = false;
                }
                "--keep-desktop" => {
                    args.fit_desktop_to_window = false;
                }
                "--help" | "-h" => {
                    println!(
                        "{APP_TITLE}\n\n\
                         --width <px>       remote desktop width (default: console width)\n\
                         --height <px>      remote desktop height (default: console height)\n\
                         --maximize         start maximized (default: restored window)\n\
                         --fit-desktop      size remote desktop to initial window content\n\
                         --window-width <px>  override initial viewer width\n\
                         --window-height <px> override initial viewer height\n\
                         --title <text>     window title\n\
                         --pipe <path>      attach to an existing child-session pipe\n\
                         --username <name>  override child-session credential\n\
                         --password <pass>  override child-session credential\n\
                         --domain <domain>  override credential domain\n\
                         --host-pipe <name> named pipe used by `cua session ...`\n\
                         --data-dir <path>  directory holding session.json\n\
                         --codec <mode>     RDP fallback: clear (H.264 4:4:4, default) or smooth (RemoteFX)\n\
                         --interactive      start with foreground keyboard and mouse control\n\
                         --no-cursor        hide the child agent pointer overlay\n\
                         --read-only        observe without sending mouse or keyboard (default)\n\
                         --keep-startup     do not quarantine the console startup apps\n\
                         --restore-startup  watchdog mode: restore startup quarantine and exit"
                    );
                    std::process::exit(0);
                }
                other => bail!("unknown argument: {other}"),
            }
        }

        if !args.codec_explicit {
            if let Some(codec) = load_viewer_codec() {
                args.codec = codec;
            }
        }

        if args.width == 0 || args.height == 0 {
            // No explicit remote size: mirror the console session exactly. The
            // window stays smaller and letterboxes the frame, but the child
            // desktop itself must be the real panel resolution or apps render
            // at half size.
            let (width, height) = unsafe {
                (
                    GetSystemMetrics(SM_CXSCREEN).max(640),
                    GetSystemMetrics(SM_CYSCREEN).max(480),
                )
            };
            if args.width == 0 {
                args.width = width as u16;
            }
            if args.height == 0 {
                args.height = height as u16;
            }
        }
        if args.width < 640 || args.height < 480 {
            bail!("desktop size must be at least 640x480");
        }
        let dpi = unsafe { GetDpiForSystem() }.max(96);
        args.scale_factor = ((u32::from(dpi) * 100 + 48) / 96).clamp(100, 500);
        args.window_width = args.window_width.clamp(MIN_CLIENT_W, 4096);
        args.window_height = args.window_height.clamp(MIN_CLIENT_H, 4096);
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

fn default_data_dir(args: &Args) -> PathBuf {
    args.data_dir.clone().unwrap_or_else(|| {
        std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir)
            .join("cua")
    })
}

pub fn run(args: Args) -> Result<()> {
    if args.restore_startup {
        // Watchdog copy of this executable: undoes an interrupted quarantine.
        crate::quarantine::restore_after_delay(&default_data_dir(&args), 90);
        return Ok(());
    }
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }

    let window_width = args.window_width;
    let window_height = args.window_height;
    let window_width_explicit = args.window_width_explicit;
    let start_hidden = args.start_hidden;
    let read_only = args.read_only;
    force_dark_menu_theme();
    // The viewer owns the child session for its whole lifetime. Keep the
    // system out of idle sleep; the guard is released when run() returns.
    let keep_awake = crate::power::KeepAwake::acquire();
    let power_requested = keep_awake.active();
    let app = Box::new(ViewerApp::new(args, power_requested));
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

        let saved = if window_width_explicit { None } else { load_viewer_geometry() };
        let work = saved.map(|(x, y, w, h)| {
            let rect = RECT { left: x, top: y, right: x.saturating_add(w), bottom: y.saturating_add(h) };
            monitor_work_area(rect)
        }).unwrap_or_else(work_area);
        let monitor = MonitorFromRect(&work, MONITOR_DEFAULTTONEAREST);
        let (mut dpi, mut dpi_y) = (0, 0);
        if GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi, &mut dpi_y).is_err() {
            dpi = GetDpiForSystem();
        }
        let scale = (dpi as f32 / 96.0).clamp(1.0, 2.5);
        let (x, y, fitted_width, fitted_height) = if window_width_explicit {
            let x = work.left + (work.right - work.left - window_width) / 2;
            let y = work.top + (work.bottom - work.top - window_height) / 2;
            constrain_bounds(work, (x, y, window_width, window_height), scale)
        } else {
            initial_pip_bounds(work, saved, scale)
        };

        // Create hidden even for an immediate show. WS_VISIBLE can activate
        // the observation window before its first WM_MOUSEACTIVATE.
        let hwnd = CreateWindowExW(
            viewer_ex_style(read_only),
            class_name,
            PCWSTR::from_raw(wide(&APP_TITLE).as_ptr()),
            windowed_style(),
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

        if !start_hidden {
            if let Some(app) = app_from_window(hwnd) {
                app.show_viewer();
            }
            let _ = UpdateWindow(hwnd);
        }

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
            app.init_tray();
            app.start_host_pipe();
            // Window geometry never changes the remote resolution unless
            // explicitly requested. Resizing only changes local presentation.
            app.update_scale();
            if app.args.fit_desktop_to_window {
                if let Some(content) = app.content_rect() {
                    let width = (content.right - content.left).clamp(640, 8192);
                    let height = (content.bottom - content.top).clamp(480, 8192);
                    app.args.width = (width & !1) as u16;
                    app.args.height = (height & !1) as u16;
                }
            }
            // Quarantine before the transport exists: the child session logs on
            // the moment the transport is created, and the Run lists have to be
            // ignored by then.
            app.quarantine_startup();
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
    desktop: crate::desktop::Desktop,
    scaler: scale::Scaler,
    picture_revision: u64,
    painted_revision: u64,
    status: String,
    error: Option<String>,
    connected: bool,
    fps: f32,
    last_fps_at: Instant,
    frames_since: u32,
    rx_fps: f32,
    last_rx_fps_at: Instant,
    frames_rx_since: u32,
    last_frame_age_ms: u64,
    paint_us: u64,
    dpi: u32,
    ui_scale: f32,
    font_title: HFONT,
    font_body: HFONT,
    font_small: HFONT,
    font_menu: HFONT,
    font_tiny: HFONT,
    font_icon: HFONT,
    back_dc: HDC,
    back_bmp: HBITMAP,
    back_old: HGDIOBJ,
    back_width: i32,
    back_height: i32,
    pressed_keys: HashSet<u16>,
    vnc_pressed: HashSet<u32>,
    last_mouse: Option<(u16, u16)>,
    pending_move: Option<(u16, u16)>,
    last_move_sent: Instant,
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
    /// Bounds of the picture-in-picture window before it was maximized. A
    /// popup window has no normal placement, so SW_RESTORE otherwise falls
    /// back to a Windows default size and destroys the saved geometry.
    pip_bounds: Option<RECT>,
    pip_bar: pip::HoverBar,
    was_maximized: bool,
    drag_started: bool,
    resize_hit: Option<u32>,
    resize_origin: Option<(i32, i32, RECT)>,
    tray_added: bool,
    app_mode: bool,
    app_focus: Option<FocusRect>,
    app_watcher: Option<AppFocusWatcher>,
    app_message: Option<String>,
    app_error: Option<String>,
    shield: bool,
    shield_at: Instant,
    wgc_reader: Option<WgcReader>,
    wgc_frame: Option<WgcFrame>,
    wgc_stream: Option<WgcStream>,
    wgc_error: Option<String>,
    wgc_starting: bool,
    wgc_request: u64,
    wgc_target: Option<isize>,
    session_id: Option<u32>,
    owned_session: Option<u32>,
    session_busy: bool,
    view_mode: ViewMode,
    rdp_frame: Option<Frame>,
    vnc_frame: Option<Frame>,
    vnc: Option<crate::vnc::VncHandle>,
    vnc_status: Option<String>,
    credential_user: Option<String>,
    credential_saved: bool,
    headless_auto_disable: bool,
    gfx_label: String,
    hover_action: Option<HeaderAction>,
    settings_inline: bool,
    settings_window: HWND,
    settings_hover: Option<SettingsAction>,
    settings_notice: Option<String>,
    settings_position: Option<(i32, i32)>,
    settings_drag: Option<SettingsDrag>,
    mouse_inside: bool,
    mouse_local: Option<(i32, i32)>,
    tracking_leave: bool,
    edge_status: String,
    edge_pending: Option<Receiver<String>>,
    is_fullscreen: bool,
    windowed_rect: RECT,
    windowed_style: u32,
    started_at: Instant,
    power_requested: bool,
    host_pipe: Option<HostPipeHandle>,
    host_cmd_rx: Option<Receiver<HostRequest>>,
    host_pipe_name: String,
    last_state_write: Instant,
    viewer_shown: bool,
    agent_cursor: Option<(i32, i32)>,
    agent_cursor_click_at: Option<Instant>,
    agent_cursor_last_at: Option<Instant>,
    agent_cursor_events: u64,
    agent_ready: bool,
    agent_session: Option<u32>,
    cursor_pipe: Option<CursorPipeHandle>,
    cursor_pipe_session: Option<u32>,
    reconnect_at: Option<Instant>,
    reconnect_attempts: u32,
    vnc_fallback_tried: bool,
    /// Console startup apps are quarantined while the child session logs on.
    startup: Option<crate::quarantine::StartupQuarantine>,
    startup_release_at: Option<Instant>,
    glow: Option<GlowSurface>,
    glow_at: Instant,
    glow_painted: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ViewMode {
    Rdp,
    Vnc,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HeaderAction {
    TakeControl,
    ReleaseControl,
    Pin,
    AppOnly,
    Mode,
    Edge,
    Fit,
    Settings,
    Minimize,
    Maximize,
    Close,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SettingsAction {
    OpenEdge,
    RefreshEdge,
    BackupEdge,
    DeleteEdge,
    CodecClear,
    CodecSmooth,
    TakeControl,
    ReleaseControl,
    HideToTray,
    Credentials,
    StartSession,
    RestartSession,
    LogoffSession,
    ExitViewer,
    CloseWindow,
    Headless,
    Dismiss,
}

#[derive(Clone, Copy, Debug)]
struct SettingsDrag {
    start_x: i32,
    start_y: i32,
    panel_left: i32,
    panel_top: i32,
}

/// Cached 32bpp premultiplied surface for the control mask, plus the per-pixel
/// falloff factors (signed distance field of the rounded rect) and the list of
/// edge pixels that actually carry glow. Rebuilt only when the content size or
/// the glow depth changes; every frame rewrites the same edge pixels.
struct GlowSurface {
    dc: HDC,
    bmp: HBITMAP,
    old: HGDIOBJ,
    bits: *mut u8,
    key: [i32; 6],
    tint_f: Vec<u8>,
    haze_f: Vec<u8>,
    rim_f: Vec<u8>,
    band: Vec<u32>,
    composed_tick: Option<u64>,
}

fn glow_clamp01(value: f64) -> f64 {
    value.clamp(0.0, 1.0)
}

/// Cosine falloff: 1 at the edge, smoothly 0 at `depth` (zero derivative at
/// both ends, which is why the wash has no visible banding).
fn glow_falloff(inward: f64, depth: i32) -> f64 {
    if inward <= 0.0 {
        return 1.0;
    }
    let t = inward / depth as f64;
    if t >= 1.0 {
        return 0.0;
    }
    0.5 * (1.0 + (std::f64::consts::PI * t).cos())
}

/// Four-stop tint cycle (sky → violet → pink → amber), the 9 s `cua-tint-cycle`.
fn glow_tint(t: f64, brightness: f64) -> (f32, f32, f32) {
    const STOPS: [(f64, f64, f64); 4] = [
        (125.0, 211.0, 252.0),
        (167.0, 139.0, 250.0),
        (244.0, 114.0, 182.0),
        (251.0, 191.0, 36.0),
    ];
    let p = (t % 1.0) * STOPS.len() as f64;
    let index = p as usize;
    let f = p - index as f64;
    let a = STOPS[index % STOPS.len()];
    let b = STOPS[(index + 1) % STOPS.len()];
    let mix = |a: f64, b: f64| ((a + (b - a) * f) * brightness).clamp(0.0, 255.0) as f32;
    (mix(a.0, b.0), mix(a.1, b.1), mix(a.2, b.2))
}

impl GlowSurface {
    fn new(hdc: HDC, key: [i32; 6]) -> Option<Self> {
        let (w, h) = (key[0], key[1]);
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
        let Ok(bitmap) = bitmap else { return None };
        if bits.is_null() {
            let _ = unsafe { DeleteObject(HGDIOBJ(bitmap.0)) };
            return None;
        }
        let dc = unsafe { CreateCompatibleDC(hdc) };
        let old = unsafe { SelectObject(dc, HGDIOBJ(bitmap.0)) };
        // Interior must stay fully transparent: it is never written again.
        unsafe { ptr::write_bytes(bits as *mut u8, 0, (w * h * 4) as usize) };
        Some(Self {
            dc,
            bmp: bitmap,
            old,
            bits: bits as *mut u8,
            key,
            tint_f: Vec::new(),
            haze_f: Vec::new(),
            rim_f: Vec::new(),
            band: Vec::new(),
            composed_tick: None,
        })
    }

    fn build_mask(&mut self) {
        let [w, h, radius, rim, haze, tint] = self.key;
        let (w, h) = (w as usize, h as usize);
        let n = w * h;
        self.tint_f = vec![0; n];
        self.haze_f = vec![0; n];
        self.rim_f = vec![0; n];
        self.band.clear();
        let hw = w as f64 / 2.0;
        let hh = h as f64 / 2.0;
        let rad = radius as f64;
        for y in 0..h {
            let py = y as f64 + 0.5 - hh;
            let row = y * w;
            for x in 0..w {
                let px = x as f64 + 0.5 - hw;
                let qx = px.abs() - (hw - rad);
                let qy = py.abs() - (hh - rad);
                let ox = qx.max(0.0);
                let oy = qy.max(0.0);
                let sdf = (ox * ox + oy * oy).sqrt() + qx.max(qy).min(0.0) - rad;
                let inward = -sdf;
                // 1 px anti-aliasing coverage at the rim; outside stays clear.
                let cov = glow_clamp01(0.5 - sdf);
                let tf = (255.0 * cov * glow_falloff(inward, tint)).round() as u8;
                let hf = (255.0 * cov * glow_falloff(inward, haze)).round() as u8;
                let rf = (255.0 * cov * glow_clamp01(rim as f64 + 0.5 - inward)).round() as u8;
                let idx = row + x;
                self.tint_f[idx] = tf;
                self.haze_f[idx] = hf;
                self.rim_f[idx] = rf;
                if (tf | hf | rf) != 0 {
                    self.band.push(idx as u32);
                }
            }
        }
    }

    /// tint → white haze → white rim, premultiplied, exactly the .NET order.
    fn compose(&mut self, tr: f32, tg: f32, tb: f32, opacity: f64) {
        let kt = (0.92 * opacity) as f32;
        let kh = (0.55 * opacity) as f32;
        let kr = (0.98 * opacity) as f32;
        let pixels = unsafe {
            std::slice::from_raw_parts_mut(self.bits, (self.key[0] as usize * self.key[1] as usize) * 4)
        };
        for &idx in &self.band {
            let idx = idx as usize;
            let at = f32::from(self.tint_f[idx]) * kt / 255.0;
            let ah = f32::from(self.haze_f[idx]) * kh / 255.0;
            let ar = f32::from(self.rim_f[idx]) * kr / 255.0;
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
            let offset = idx * 4;
            pixels[offset] = pb as u8;
            pixels[offset + 1] = pg as u8;
            pixels[offset + 2] = pr as u8;
            pixels[offset + 3] = (pa * 255.0) as u8;
        }
    }
}

impl Drop for GlowSurface {
    fn drop(&mut self) {
        unsafe {
            if !self.dc.0.is_null() {
                let _ = SelectObject(self.dc, self.old);
                let _ = DeleteDC(self.dc);
            }
            if !self.bmp.0.is_null() {
                let _ = DeleteObject(HGDIOBJ(self.bmp.0));
            }
        }
    }
}

impl ViewerApp {
    fn new(args: Args, power_requested: bool) -> Self {
        let saved_credential = crate::childsession::load_saved_child_credential();
        let credential_saved = saved_credential.is_some();
        let credential_user = saved_credential
            .map(|credential| credential.username)
            .or_else(|| args.credential().map(|credential| credential.username));
        let session_id = crate::appfocus::session_id().ok();
        let owned_session = session_id.filter(|id| session_state_owned(*id));
        Self::with_session(args, power_requested, session_id, owned_session, credential_user, credential_saved, read_headless_setting())
    }

    fn with_session(args: Args, power_requested: bool, session_id: Option<u32>,
                    owned_session: Option<u32>, credential_user: Option<String>, credential_saved: bool,
                    headless_auto_disable: bool) -> Self {
        let (event_tx, event_rx) = mpsc::channel();
        let host_pipe_name = args
            .host_pipe
            .clone()
            .unwrap_or_else(|| format!("cua-session-viewer-{}", std::process::id()));
        Self {
            hwnd: HWND::default(),
            args,
            event_tx,
            event_rx,
            rdp: None,
            closer: None,
            frame: None,
            desktop: Default::default(),
            scaler: Default::default(),
            picture_revision: 0,
            painted_revision: 0,
            status: "Starting local child session".to_owned(),
            error: None,
            connected: false,
            fps: 0.0,
            last_fps_at: Instant::now(),
            frames_since: 0,
            rx_fps: 0.0,
            last_rx_fps_at: Instant::now(),
            frames_rx_since: 0,
            last_frame_age_ms: 0,
            paint_us: 0,
            dpi: 96,
            ui_scale: 1.0,
            font_title: HFONT(ptr::null_mut()),
            font_body: HFONT(ptr::null_mut()),
            font_small: HFONT(ptr::null_mut()),
            font_menu: HFONT(ptr::null_mut()),
            font_tiny: HFONT(ptr::null_mut()),
            font_icon: HFONT(ptr::null_mut()),
            back_dc: HDC(ptr::null_mut()),
            back_bmp: HBITMAP(ptr::null_mut()),
            back_old: HGDIOBJ(ptr::null_mut()),
            back_width: 0,
            back_height: 0,
            pressed_keys: HashSet::new(),
            vnc_pressed: HashSet::new(),
            last_mouse: None,
            pending_move: None,
            last_move_sent: Instant::now() - Duration::from_secs(1),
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
            always_on_top: false,
            pip_bounds: None,
            pip_bar: Default::default(),
            was_maximized: false,
            drag_started: false,
            resize_hit: None,
            resize_origin: None,
            tray_added: false,
            app_mode: false,
            app_focus: None,
            app_watcher: None,
            app_message: None,
            app_error: None,
            shield: false,
            shield_at: Instant::now(),
            wgc_reader: None,
            wgc_frame: None,
            wgc_stream: None,
            wgc_error: None,
            wgc_starting: false,
            wgc_request: 0,
            wgc_target: None,
            session_id,
            owned_session,
            session_busy: false,
            view_mode: ViewMode::Rdp,
            rdp_frame: None,
            vnc_frame: None,
            vnc: None,
            vnc_status: None,
            credential_user,
            credential_saved,
            headless_auto_disable,
            gfx_label: String::new(),
            hover_action: None,
            settings_inline: false,
            settings_window: HWND::default(),
            settings_hover: None,
            settings_notice: None,
            settings_position: None,
            settings_drag: None,
            mouse_inside: false,
            mouse_local: None,
            tracking_leave: false,
            edge_status: "浏览器状态：尚未读取".to_owned(),
            edge_pending: None,
            is_fullscreen: false,
            windowed_rect: RECT::default(),
            windowed_style: windowed_style().0,
            started_at: Instant::now(),
            power_requested,
            host_pipe: None,
            host_cmd_rx: None,
            host_pipe_name,
            last_state_write: Instant::now() - Duration::from_secs(5),
            viewer_shown: false,
            agent_cursor: None,
            agent_cursor_click_at: None,
            agent_cursor_last_at: None,
            agent_cursor_events: 0,
            agent_ready: false,
            agent_session: None,
            cursor_pipe: None,
            cursor_pipe_session: None,
            reconnect_at: None,
            reconnect_attempts: 0,
            vnc_fallback_tried: false,
            startup: None,
            startup_release_at: None,
            glow: None,
            glow_at: Instant::now(),
            glow_painted: false,
        }
    }

    fn start_host_pipe(&mut self) {
        if self.host_pipe.is_some() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        let initial = serde_json::json!({
            "host_pid": std::process::id(),
            "host_pipe": self.host_pipe_name,
            "view_only": self.args.read_only,
            "width": self.args.width,
            "height": self.args.height,
            "scale": self.args.scale_factor,
            "viewer_visible": self.viewer_shown,
            "viewer_shown": self.viewer_shown,
            "child_owned": self.owned_session.is_some(),
            "power_request": self.power_requested,
            "viewer_mode": if self.view_mode == ViewMode::Vnc { "vnc" } else { "rdp" },
        });
        match crate::hostpipe::start(
            self.host_pipe_name.clone(),
            self.data_dir(),
            initial,
            tx,
        ) {
            Ok(pipe) => {
                self.host_pipe = Some(pipe);
                self.host_cmd_rx = Some(rx);
                self.sync_host_state(true);
            }
            Err(error) => {
                tracing::warn!(?error, "start host pipe");
            }
        }
    }

    fn data_dir(&self) -> PathBuf {
        default_data_dir(&self.args)
    }

    fn sync_host_state(&mut self, force: bool) {
        let Some(pipe) = &self.host_pipe else { return };
        if !force && self.last_state_write.elapsed() < Duration::from_millis(800) {
            return;
        }
        self.last_state_write = Instant::now();
        let mut outer = RECT::default();
        let _ = unsafe { GetWindowRect(self.hwnd, &mut outer) };
        let session_id = self.session_id.or_else(crate::childsession::child_session_id);
        let child_owned = matches!(
            (self.owned_session, session_id),
            (Some(owned), Some(id)) if owned == id
        );
        let frame = self.frame.as_ref();
        let width = frame.map(|f| f.width()).unwrap_or(self.args.width);
        let height = frame.map(|f| f.height()).unwrap_or(self.args.height);
        let video_source = if self.desktop.active() {
            "local-bgrx"
        } else if self.view_mode == ViewMode::Vnc {
            "vnc"
        } else if self.app_mode && self.wgc_frame.is_some() {
            "wgc"
        } else {
            "rdp"
        };
        let (input_latency_us, bitmap_copy_us) = frame
            .map(|f| {
                (
                    f.surface.input_latency_us(),
                    f.surface.bitmap_copy_us(),
                )
            })
            .unwrap_or((0, 0));
        let cursor_idle_ms = self
            .agent_cursor_last_at
            .map(|at| at.elapsed().as_millis().min(u128::from(u64::MAX)) as u64)
            .unwrap_or(0);
        let cursor_visible = !self.args.no_cursor && self.mouse_inside && !self.mouse_over_titlebar()
            && self.agent_cursor.is_some()
            && cursor_idle_ms < 8_000
            && unsafe { IsWindowVisible(self.hwnd).as_bool() && !IsIconic(self.hwnd).as_bool() };
        let mut state = serde_json::json!({
            "host_pid": std::process::id(),
            "host_pipe": self.host_pipe_name,
            "host_alive": true,
            "schema": "cua-session-v1",
            "child_owned": child_owned,
            "view_only": self.args.read_only,
            "width": width,
            "height": height,
            "scale": self.args.scale_factor,
            "viewer_visible": unsafe { IsWindowVisible(self.hwnd).as_bool() && !IsIconic(self.hwnd).as_bool() },
            "viewer_shown": self.viewer_shown,
            "viewer_maximized": unsafe { IsZoomed(self.hwnd).as_bool() },
            "power_request": self.power_requested,
            "viewer_x": outer.left,
            "viewer_y": outer.top,
            "viewer_width": outer.right - outer.left,
            "viewer_height": outer.bottom - outer.top,
            "viewer_mode": if self.view_mode == ViewMode::Vnc { "vnc" } else { "rdp" },
            "codec": self.args.codec.as_str(),
            "video_source": video_source,
            "capture_us": self.desktop.capture_us(),
            "settings_open": self.settings_visible(),
            "read_only": self.args.read_only,
            "viewer_input_enabled": self.accepts_input(),
            "connected": self.connected,
            "fps": self.fps,
            "rx_fps": self.rx_fps,
            "frame_age_ms": self.wgc_frame.is_none().then_some(self.last_frame_age_ms),
            "paint_us": self.paint_us,
            "input_latency_us": input_latency_us,
            "bitmap_copy_us": bitmap_copy_us,
            "credential_saved": self.credential_saved,
            "headless": self.headless_auto_disable,
            "cursor_overlay": !self.args.no_cursor,
            "cursor_events": self.agent_cursor_events,
            "cursor_visible": cursor_visible,
            "cursor_idle_ms": cursor_idle_ms,
            "cursor_pipe": if session_id.is_some() {
                format!("cua-cursor-{}", session_id.unwrap_or_default())
            } else {
                String::new()
            },
            "last_error": self.error.clone().unwrap_or_default(),
            "updated_at": std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0),
        });
        if let Some(session_id) = session_id {
            state["child_session_id"] = serde_json::json!(session_id);
            state["remote_session"] = serde_json::json!(session_id);
            state["agent_pipe"] = serde_json::json!(format!("cua-child-agent-{session_id}"));
            state["agent_ready"] = serde_json::json!(self.agent_ready);
        }
        if let Some(user) = &self.credential_user {
            state["credential_user"] = serde_json::json!(user);
        }
        pipe.update(state);
    }

    fn process_host_commands(&mut self) {
        loop {
            let command = self
                .host_cmd_rx
                .as_ref()
                .and_then(|rx| rx.try_recv().ok());
            let Some(request) = command else { break };
            if Instant::now() >= request.deadline {
                continue;
            }
            match request.command {
                HostCommand::View { view_only: true } => self.show_viewer_shielded(),
                HostCommand::Hide => self.hide_to_tray(),
                HostCommand::View { view_only: false } | HostCommand::Takeover => {
                    self.take_control();
                }
                HostCommand::Release => self.observe(),
                HostCommand::VncChild => {
                    self.show_viewer_shielded();
                    self.switch_view_mode(ViewMode::Vnc);
                }
                HostCommand::Stop => {
                    self.hide_to_tray();
                    self.logoff_current_session(true);
                }
            }
            self.sync_host_state(true);
            let _ = request.applied.send(());
        }
    }

    fn init_tray(&mut self) {
        if self.tray_added {
            return;
        }
        unsafe {
            let Ok(module) = GetModuleHandleW(None) else {
                return;
            };
            let instance = HINSTANCE(module.0);
            let icon = app_icon(instance, GetSystemMetrics(SM_CXSMICON));
            if icon.is_invalid() {
                return;
            }
            let mut data = NOTIFYICONDATAW {
                cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
                hWnd: self.hwnd,
                uID: 1,
                uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
                uCallbackMessage: WM_TRAY,
                hIcon: icon,
                ..Default::default()
            };
            write_wide_tip(&mut data.szTip, &self.tray_text());
            self.tray_added = Shell_NotifyIconW(NIM_ADD, &data).as_bool();
            if self.tray_added {
                // Windows 11 parks new icons in the overflow area; say once
                // where the viewer went instead of letting "no tray icon" be
                // a mystery. Failure is harmless.
                let mut balloon = NOTIFYICONDATAW {
                    cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
                    hWnd: self.hwnd,
                    uID: 1,
                    uFlags: NIF_INFO,
                    dwInfoFlags: NIIF_INFO,
                    ..Default::default()
                };
                balloon.Anonymous.uTimeout = 5000;
                write_wide_tip(&mut balloon.szInfoTitle, "cua 子会话");
                write_wide_tip(
                    &mut balloon.szInfo,
                    "关掉观察窗只会隐藏到托盘（Windows 11 在 ^ 溢出区），子会话继续运行；双击托盘图标可恢复。",
                );
                let _ = Shell_NotifyIconW(NIM_MODIFY, &balloon);
                // NotifyIconSettings is written by Explorer only after NIM_ADD
                // returns, so the entry cannot be promoted synchronously. Wait
                // for it, promote it, then re-register so the icon moves out of
                // the Windows 11 overflow area immediately.
                let hwnd_raw = self.hwnd.0 as usize;
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis(1200));
                    promote_tray_icon();
                    let hwnd = HWND(hwnd_raw as *mut _);
                    let _ = unsafe {
                        PostMessageW(hwnd, WM_TRAY_REFRESH, WPARAM(0), LPARAM(0))
                    };
                });
            }
        }
    }

    fn tray_text(&self) -> String {
        format!(
            "cua child session · session {} · {}",
            self.session_id
                .map(|id| id.to_string())
                .unwrap_or_else(|| "—".to_owned()),
            if self.args.read_only {
                "view only"
            } else {
                "user control"
            }
        )
    }

    fn refresh_tray_icon(&mut self) {
        if !self.tray_added {
            return;
        }
        unsafe {
            let mut data = NOTIFYICONDATAW {
                cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
                hWnd: self.hwnd,
                uID: 1,
                ..Default::default()
            };
            let _ = Shell_NotifyIconW(NIM_DELETE, &data);
            let Ok(module) = GetModuleHandleW(None) else {
                self.tray_added = false;
                return;
            };
            let icon = app_icon(HINSTANCE(module.0), GetSystemMetrics(SM_CXSMICON));
            if icon.is_invalid() {
                self.tray_added = false;
                return;
            }
            let mut data = NOTIFYICONDATAW {
                cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
                hWnd: self.hwnd,
                uID: 1,
                uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
                uCallbackMessage: WM_TRAY,
                hIcon: icon,
                ..Default::default()
            };
            write_wide_tip(&mut data.szTip, &self.tray_text());
            self.tray_added = Shell_NotifyIconW(NIM_ADD, &data).as_bool();
        }
    }

    fn update_tray(&mut self) {
        if !self.tray_added {
            return;
        }
        unsafe {
            let mut data = NOTIFYICONDATAW {
                cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
                hWnd: self.hwnd,
                uID: 1,
                uFlags: NIF_TIP,
                ..Default::default()
            };
            write_wide_tip(&mut data.szTip, &self.tray_text());
            let _ = Shell_NotifyIconW(NIM_MODIFY, &data);
        }
    }

    fn remove_tray(&mut self) {
        if !self.tray_added {
            return;
        }
        unsafe {
            let data = NOTIFYICONDATAW {
                cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
                hWnd: self.hwnd,
                uID: 1,
                ..Default::default()
            };
            let _ = Shell_NotifyIconW(NIM_DELETE, &data);
        }
        self.tray_added = false;
    }

    fn show_viewer(&mut self) {
        let maximize = self.args.start_maximized && !self.viewer_shown;
        self.viewer_shown = true;
        unsafe {
            if maximize {
                self.remember_pip_bounds();
                let _ = ShowWindow(self.hwnd, SW_MAXIMIZE);
            } else if self.args.read_only {
                let how = if IsIconic(self.hwnd).as_bool() { SW_SHOWNOACTIVATE } else { SW_SHOWNA };
                let _ = ShowWindow(self.hwnd, how);
                let _ = SetWindowPos(self.hwnd, HWND_TOP, 0, 0, 0, 0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
            } else {
                let how = if IsIconic(self.hwnd).as_bool() { SW_RESTORE } else { SW_SHOW };
                let _ = ShowWindow(self.hwnd, how);
            }
            if !self.args.read_only && SetForegroundWindow(self.hwnd).as_bool() {
                let _ = SetFocus(self.hwnd);
            }
            let _ = InvalidateRect(self.hwnd, None, false);
        }
    }

    fn show_viewer_shielded(&mut self) {
        self.observe();
        self.show_viewer();
    }

    fn hide_to_tray(&mut self) {
        self.pip_bar.hide();
        self.set_settings_open(false);
        self.observe();
        if self.resizing() {
            self.cancel_resize();
            if unsafe { GetCapture() } == self.hwnd {
                let _ = unsafe { ReleaseCapture() };
            }
        }
        self.mouse_inside = false;
        self.mouse_local = None;
        self.tracking_leave = false;
        self.cursor_rect = None;
        let _ = unsafe { ShowWindow(self.hwnd, SW_HIDE) };
    }

    fn show_tray_menu(&mut self) {
        unsafe {
            let Ok(menu) = CreatePopupMenu() else {
                return;
            };
            let mut add = |flags, id: u32| {
                let _ = AppendMenuW(
                    menu,
                    flags | MF_OWNERDRAW,
                    id as usize,
                    PCWSTR::null(),
                );
            };
            add(MF_STRING, 1);
            add(MF_STRING, 2);
            add(MF_STRING, 3);
            add(MF_STRING | if self.view_mode == ViewMode::Rdp { MF_CHECKED } else { MF_STRING }, 4);
            add(MF_STRING | if self.view_mode == ViewMode::Vnc { MF_CHECKED } else { MF_STRING }, 5);
            let headless_flags = if self.headless_auto_disable {
                MF_STRING | MF_CHECKED
            } else {
                MF_STRING
            };
            add(headless_flags, 6);
            add(MF_STRING, 0);
            let takeover_flags = if self.args.read_only {
                MF_STRING
            } else {
                MF_STRING | MF_GRAYED
            };
            add(takeover_flags, 7);
            let release_flags = if self.args.read_only {
                MF_STRING | MF_GRAYED
            } else {
                MF_STRING
            };
            add(release_flags, 8);
            add(MF_STRING, 0);
            let start_flags = if self.connected {
                MF_STRING | MF_GRAYED
            } else {
                MF_STRING
            };
            add(start_flags, 9);
            let restart_flags = if self.connected {
                MF_STRING
            } else {
                MF_STRING | MF_GRAYED
            };
            add(restart_flags, 10);
            add(restart_flags, 11);
            add(MF_STRING, 0);
            add(restart_flags, 12);

            // Win32's stock popup is light even with ForceDark in some
            // Explorer themes, so every row is owner-drawn with the old
            // viewer's palette and the popup itself gets the same dark surface.
            let background = CreateSolidBrush(rgb(8, 8, 8));
            let info = MENUINFO {
                cbSize: size_of::<MENUINFO>() as u32,
                fMask: MIM_BACKGROUND | MIM_APPLYTOSUBMENUS,
                hbrBack: background,
                ..Default::default()
            };
            let _ = SetMenuInfo(menu, &info);

            let mut point = POINT::default();
            if GetCursorPos(&mut point).is_err() {
                let _ = DeleteObject(background);
                let _ = DestroyMenu(menu);
                return;
            }
            let _ = SetForegroundWindow(self.hwnd);
            let command = TrackPopupMenuEx(
                menu,
                TPM_RETURNCMD.0 | TPM_RIGHTBUTTON.0,
                point.x,
                point.y,
                self.hwnd,
                None,
            )
            .0 as u32;
            let _ = DestroyMenu(menu);
            let _ = DeleteObject(background);
            // Required by the shell so the menu closes when the user clicks
            // elsewhere and the next right click still reaches us.
            let _ = PostMessageW(self.hwnd, 0, WPARAM(0), LPARAM(0));
            self.handle_tray_command(command);
        }
    }

    fn draw_tray_menu_item(&self, lparam: LPARAM) {
        let item = unsafe { &*(lparam.0 as *const MenuDrawItem) };
        let hdc = item.hdc;
        let rect = item.rc_item;
        let background = unsafe { CreateSolidBrush(rgb(8, 8, 8)) };
        unsafe {
            FillRect(hdc, &rect, background);
        }
        let _ = unsafe { DeleteObject(background) };
        if item.item_id == 0 {
            let y = (rect.top + rect.bottom) / 2;
            fill(
                hdc,
                RECT {
                    left: rect.left + 12,
                    top: y,
                    right: rect.right - 12,
                    bottom: y + 1,
                },
                rgb(44, 44, 44),
            );
            return;
        }
        let selected = item.item_state & ODS_SELECTED != 0;
        let disabled = item.item_state & (ODS_DISABLED | ODS_GRAYED) != 0;
        if selected && !disabled {
            let hover = unsafe {
                CreateRoundRectRgn(
                    rect.left + 5,
                    rect.top + 2,
                    rect.right - 5,
                    rect.bottom - 2,
                    10,
                    10,
                )
            };
            let brush = unsafe { CreateSolidBrush(rgb(32, 32, 32)) };
            unsafe {
                FillRgn(hdc, hover, brush);
                let _ = DeleteObject(brush);
                let _ = DeleteObject(hover);
            }
        }
        let label = self.tray_menu_label(item.item_id);
        let color = if disabled {
            rgb(110, 110, 110)
        } else {
            rgb(255, 255, 255)
        };
        draw_text_single_centered(hdc, label, rect, self.font_menu, color);
        if item.item_state & ODS_CHECKED != 0 && !disabled {
            draw_text_single_centered(
                hdc,
                "✓",
                RECT {
                    left: rect.left + 12,
                    top: rect.top,
                    right: rect.left + 40,
                    bottom: rect.bottom,
                },
                self.font_menu,
                rgb(255, 255, 255),
            );
        }
    }

    fn handle_tray_command(&mut self, command: u32) {
        match command {
            0 => {}
            1 => self.show_viewer_shielded(),
            2 => {
                self.show_viewer_shielded();
                self.set_settings_open(true);
            }
            3 => self.open_edge(),
            4 => self.switch_view_mode(ViewMode::Rdp),
            5 => self.switch_view_mode(ViewMode::Vnc),
            6 => {
                self.headless_auto_disable = !self.headless_auto_disable;
                write_headless_setting(self.headless_auto_disable);
                self.update_tray();
                self.settings_notice = Some(format!(
                    "启动后自动关闭路由：{}",
                    if self.headless_auto_disable { "开" } else { "关" }
                ));
            }
            7 => {
                if self.args.read_only {
                    self.toggle_control();
                }
            }
            8 => {
                if !self.args.read_only {
                    self.toggle_control();
                }
            }
            9 => self.apply_settings_action(SettingsAction::StartSession),
            10 => self.apply_settings_action(SettingsAction::RestartSession),
            11 => self.apply_settings_action(SettingsAction::LogoffSession),
            12 => self.apply_settings_action(SettingsAction::ExitViewer),
            _ => {}
        }
    }

    fn tray_menu_label(&self, id: u32) -> &'static str {
        match id {
            1 => "打开观察窗",
            2 => "子会话设置…",
            3 => "在子会话打开浏览器",
            4 => "观察模式：RDP（子会话）",
            5 => "观察模式：VNC（子会话）",
            6 => "下次启动后自动关闭路由（无头模式：远程软件接管主会话）",
            7 => "接管控制",
            8 => "释放控制",
            9 => {
                if self.connected {
                    "启动子会话（已连接）"
                } else {
                    "启动子会话"
                }
            }
            10 => "重新启动子会话…",
            11 => "注销子会话…",
            12 => "注销并退出观察器…",
            20 => "观察模式：RDP（子会话）",
            21 => "观察模式：VNC（子会话）",
            _ => "",
        }
    }

    fn show_mode_menu(&mut self) {
        let mut client = RECT::default();
        if unsafe { GetClientRect(self.hwnd, &mut client) }.is_err() {
            return;
        }
        let compact = client.right.max(1) < self.s(820);
        let Some((_, rect, _)) = header_buttons(
            client.right.max(1),
            self.header_height(),
            self.args.read_only,
            self.app_mode,
            self.ui_scale,
            self.hover_action,
            compact,
        )
        .into_iter()
        .find(|(action, _, _)| *action == HeaderAction::Mode)
        else {
            return;
        };
        unsafe {
            let Ok(menu) = CreatePopupMenu() else {
                return;
            };
            let mut add = |flags, id: u32| {
                let _ = AppendMenuW(
                    menu,
                    flags | MF_OWNERDRAW,
                    id as usize,
                    PCWSTR::null(),
                );
            };
            add(
                MF_STRING
                    | if self.view_mode == ViewMode::Rdp {
                        MF_CHECKED
                    } else {
                        MF_STRING
                    },
                20,
            );
            add(
                MF_STRING
                    | if self.view_mode == ViewMode::Vnc {
                        MF_CHECKED
                    } else {
                        MF_STRING
                    },
                21,
            );
            let background = CreateSolidBrush(rgb(8, 8, 8));
            let info = MENUINFO {
                cbSize: size_of::<MENUINFO>() as u32,
                fMask: MIM_BACKGROUND | MIM_APPLYTOSUBMENUS,
                hbrBack: background,
                ..Default::default()
            };
            let _ = SetMenuInfo(menu, &info);
            let mut point = POINT {
                x: rect.left,
                y: rect.bottom + 4,
            };
            let _ = ClientToScreen(self.hwnd, &mut point);
            self.release_inputs();
            let command = TrackPopupMenuEx(
                menu,
                TPM_RETURNCMD.0 | TPM_RIGHTBUTTON.0,
                point.x,
                point.y,
                self.hwnd,
                None,
            )
            .0 as u32;
            let _ = DestroyMenu(menu);
            let _ = DeleteObject(background);
            let _ = PostMessageW(self.hwnd, 0, WPARAM(0), LPARAM(0));
            match command {
                20 => self.switch_view_mode(ViewMode::Rdp),
                21 => self.switch_view_mode(ViewMode::Vnc),
                _ => {}
            }
        }
    }

    fn switch_view_mode(&mut self, mode: ViewMode) {
        if self.view_mode == mode {
            return;
        }
        self.observe();
        self.picture_revision = self.picture_revision.wrapping_add(1);
        if mode == ViewMode::Vnc {
            self.desktop.stop();
            if self.app_mode {
                self.toggle_app_mode();
            }
            let Some(session_id) = self.session_id.or_else(crate::childsession::child_session_id)
            else {
                self.settings_notice = Some("VNC 需要先连接子会话".to_owned());
                return;
            };
            self.view_mode = ViewMode::Vnc;
            self.vnc_status = None;
            self.vnc_frame = None;
            self.frame = None;
            self.status = "VNC · 正在连接".to_owned();
            match crate::vnc::spawn(self.event_tx.clone(), session_id) {
                Ok(handle) => self.vnc = Some(handle),
                Err(error) => {
                    self.set_error(format!("启动 VNC 客户端失败：{error:#}"));
                    self.view_mode = ViewMode::Rdp;
                    return;
                }
            }
            self.frame = self.vnc_frame.clone();
        } else {
            self.view_mode = ViewMode::Rdp;
            self.stop_vnc();
            self.vnc_status = None;
            self.frame = self.rdp_frame.clone();
            self.status = if self.connected {
                "Connected".to_owned()
            } else {
                "未连接".to_owned()
            };
        }
        self.pointer_known = false;
        self.cursor_rect = None;
        self.update_tray();
        let _ = unsafe { InvalidateRect(self.hwnd, None, false) };
    }

    fn start_rdp(&mut self) -> Result<()> {
        let credential = self
            .args
            .credential()
            .ok_or_else(|| anyhow!("no child-session credential found; pass --username/--password"))?;
        if self.session_id.is_none() && std::env::var_os("CUA_CREATE_HEADLESS").is_some() {
            let parent = unsafe {
                windows::Win32::System::RemoteDesktop::WTSGetActiveConsoleSessionId()
            };
            let session_id =
                crate::childsession::create_headless_child_session(Some(&credential), 1, parent)
                    .context("create headless child session")?;
            if session_id > 0 {
                self.session_id = Some(session_id as u32);
                self.owned_session = self.session_id;
            }
        }
        let path = match &self.args.pipe {
            Some(path) => path.clone(),
            None => create_child_session_transport().context("create child session")?,
        };
        let pipe = open_child_session_pipe(&path)?;
        let closer = pipe.closer();
        self.gfx_label = match self.args.codec {
            RdpCodec::Clear => "GFX · H.264".to_owned(),
            RdpCodec::Smooth => "GFX · RFX".to_owned(),
        };
        let handle = crate::rdp::spawn(
            pipe,
            closer.clone(),
            self.event_tx.clone(),
            self.args.width,
            self.args.height,
            self.args.scale_factor,
            credential,
            self.args.codec,
            self.hwnd.0 as isize,
        )?;
        self.closer = Some(closer);
        self.rdp = Some(handle);
        self.status = "Negotiating local child session".to_owned();
        info!("viewer session thread started");
        Ok(())
    }

    fn set_error(&mut self, error: String) {
        self.observe();
        self.error = Some(error);
        self.connected = false;
        self.status = "Connection failed".to_owned();
    }

    fn start_wgc(&mut self, hwnd: isize) {
        self.stop_wgc();
        self.wgc_request = self.wgc_request.wrapping_add(1);
        let request = self.wgc_request;
        self.wgc_starting = true;
        self.wgc_target = Some(hwnd);
        self.wgc_error = None;
        self.app_message = Some("正在建立应用视频流…".to_owned());
        self.status = "正在建立应用视频流".to_owned();
        let events = self.event_tx.clone();
        wgc_log(&format!("start request hwnd={hwnd} request={request}"));
        let _ = std::thread::Builder::new()
            .name("cua-wgc-start".to_owned())
            .spawn(move || {
                let result = crate::appfocus::start_wgc(hwnd, 60)
                    .map(|info| {
                        (
                            info.path,
                            info.width,
                            info.height,
                            info.origin_x,
                            info.origin_y,
                        )
                    })
                    .map_err(|error| format!("{error:#}"));
                if let Err(error) = &result {
                    wgc_log(&format!("start failed hwnd={hwnd}: {error}"));
                }
                let _ = events.send(crate::rdp::RdpEvent::WgcStart {
                    request,
                    hwnd,
                    result,
                });
            });
        let _ = unsafe { InvalidateRect(self.hwnd, None, false) };
    }

    fn finish_wgc_start(
        &mut self,
        request: u64,
        hwnd: isize,
        result: Result<(String, u32, u32, i32, i32), String>,
    ) {
        if request != self.wgc_request || self.wgc_target != Some(hwnd) {
            return;
        }
        self.wgc_starting = false;
        match result {
            Ok((path, width, height, origin_x, origin_y)) => {
                let info = WgcStream {
                    path,
                    width,
                    height,
                    origin_x,
                    origin_y,
                };
                match WgcReader::open(&info.path) {
                    Ok(reader) => {
                        self.wgc_stream = Some(info);
                        self.wgc_reader = Some(reader);
                        self.wgc_frame = None;
                        self.picture_revision = self.picture_revision.wrapping_add(1);
                        self.wgc_error = None;
                        self.app_error = None;
                        self.app_message = None;
                        self.status = "已连接 · 应用视频流".to_owned();
                    }
                    Err(error) => {
                        self.wgc_error = Some(format!("应用视频流共享内存不可用：{error:#}"));
                        self.app_error = self.wgc_error.clone();
                    }
                }
            }
            Err(error) => {
                wgc_log(&format!(
                    "finish request={request} hwnd={hwnd}: {error}"
                ));
                self.wgc_error = Some(format!("应用视频流不可用：{error}"));
                self.app_error = self.wgc_error.clone();
            }
        }
        let _ = unsafe { InvalidateRect(self.hwnd, None, false) };
    }

    fn stop_wgc(&mut self) {
        self.wgc_request = self.wgc_request.wrapping_add(1);
        self.wgc_starting = false;
        self.wgc_target = None;
        self.wgc_reader = None;
        if self.wgc_frame.take().is_some() {
            self.picture_revision = self.picture_revision.wrapping_add(1);
        }
        self.wgc_stream = None;
        self.wgc_error = None;
        crate::appfocus::stop_wgc();
    }

    fn poll_wgc(&mut self) -> bool {
        let Some(reader) = self.wgc_reader.as_mut() else {
            return false;
        };
        let Some(frame) = reader.read_new() else {
            return false;
        };
        self.wgc_frame = Some(frame);
        self.picture_revision = self.picture_revision.wrapping_add(1);
        true
    }

    fn shield_color(&self) -> COLORREF {
        // The shield used to cycle cyan/violet/pink/amber. Keep the same
        // unmistakable "mask is on" edge in pure white; the banding below
        // supplies the depth in neutral grey.
        rgb(255, 255, 255)
    }

    fn draw_shield(&self, memdc: HDC, content: RECT) {
        if self.is_pip() || content.right <= content.left || content.bottom <= content.top {
            return;
        }
        let color = self.shield_color();
        let bright = mix(color, rgb(255, 255, 255), 0.45);
        // White-hot rim, then a coloured wash stepping inward. This is the same
        // visual language as the browser shield: the edge is unmistakably on.
        fill(
            memdc,
            RECT { left: content.left, top: content.top, right: content.right, bottom: content.top + 2 },
            rgb(255, 255, 255),
        );
        fill(
            memdc,
            RECT { left: content.left, top: content.bottom - 2, right: content.right, bottom: content.bottom },
            rgb(255, 255, 255),
        );
        fill(
            memdc,
            RECT { left: content.left, top: content.top, right: content.left + 2, bottom: content.bottom },
            rgb(255, 255, 255),
        );
        fill(
            memdc,
            RECT { left: content.right - 2, top: content.top, right: content.right, bottom: content.bottom },
            rgb(255, 255, 255),
        );
        let bands = [self.s(14).max(4), self.s(10).max(3), self.s(6).max(2)];
        for (index, inset) in bands.iter().enumerate() {
            let shade = mix(color, rgb(4, 6, 9), index as f32 * 0.18);
            let edge = RECT {
                left: content.left + *inset,
                top: content.top + *inset,
                right: content.right - *inset,
                bottom: content.bottom - *inset,
            };
            if edge.right <= edge.left || edge.bottom <= edge.top {
                continue;
            }
            fill(memdc, RECT { left: edge.left, top: edge.top, right: edge.right, bottom: edge.top + 2 }, shade);
            fill(memdc, RECT { left: edge.left, top: edge.bottom - 2, right: edge.right, bottom: edge.bottom }, shade);
            fill(memdc, RECT { left: edge.left, top: edge.top, right: edge.left + 2, bottom: edge.bottom }, shade);
            fill(memdc, RECT { left: edge.right - 2, top: edge.top, right: edge.right, bottom: edge.bottom }, shade);
        }
        let Some(pill) = self.shield_pill_rect() else {
            return;
        };
        draw_soft_shadow(memdc, pill, self.s(10).max(4), 0.5);
        fill_round_rect(memdc, pill, self.s(4).max(2), rgb(10, 10, 10), Some(rgb(80, 80, 80)));
        fill(
            memdc,
            RECT { left: pill.left, top: pill.top, right: pill.left + self.s(4).max(2), bottom: pill.bottom },
            bright,
        );
        draw_text_single_centered(
            memdc,
            "只读观察 · 键鼠已屏蔽",
            RECT {
                left: pill.left + self.s(14).max(6),
                top: pill.top,
                right: pill.right - self.s(8),
                bottom: pill.bottom,
            },
            self.font_small,
            rgb(255, 255, 255),
        );
    }

    fn shield_target_rect(&self) -> Option<RECT> {
        let content = self.content_rect()?;
        if let Some(frame) = &self.wgc_frame {
            return Some(self.fitted_rect(content, frame.width as i32, frame.height as i32));
        }
        if self.app_mode {
            if let Some(frame) = &self.frame {
                return Some(self.fitted_rect(
                    content,
                    frame.width() as i32,
                    frame.height() as i32,
                ));
            }
        }
        Some(content)
    }

    fn shield_pill_rect(&self) -> Option<RECT> {
        let target = self.shield_target_rect()?;
        let pill_w = self.s(236).max(120);
        let pill_h = self.s(36).max(20);
        Some(RECT {
            left: target.right - pill_w - self.s(14).max(6),
            top: target.top + self.s(14).max(6),
            right: target.right - self.s(14).max(6),
            bottom: target.top + self.s(14).max(6) + pill_h,
        })
    }

    /// Control mask (the .NET viewer's BorderGlow): a breathing gradient frame
    /// drawn along the content edge while the viewer is observing. Same
    /// geometry, same two phase cycles (2.8 s breathe, 9 s tint) and the same
    /// per-pixel composition as the ActiveX host had, so the two viewers look
    /// identical.
    fn glow_active(&self) -> bool {
        self.args.read_only && self.connected && !self.is_pip()
    }

    fn glow_geometry(&self, content: RECT) -> (i32, i32, i32, i32, i32, i32) {
        let w = (content.right - content.left).max(1);
        let h = (content.bottom - content.top).max(1);
        let ui = self.ui_scale;
        let radius = ((18.0 * ui).round() as i32)
            .max(2)
            .min(w.min(h) / 2);
        // The glow thins with the window: full thickness at 1600 device px,
        // 35% floor so a small PiP is not swallowed by a fat frame.
        let glow_scale = (w as f32 / 1600.0).clamp(0.35, 1.0);
        let rim = ((1.0 * ui * glow_scale).round() as i32).max(1);
        let haze = ((10.0 * ui * glow_scale).round() as i32).max(1);
        let tint = ((30.0 * ui * glow_scale).round() as i32).max(1);
        (w, h, radius, rim, haze, tint)
    }

    fn draw_glow(&mut self, memdc: HDC, content: RECT, clip: RECT) {
        if !self.glow_active() {
            return;
        }
        let (w, h, radius, rim, haze, tint) = self.glow_geometry(content);
        if w < 2 || h < 2 {
            return;
        }
        let key = [w, h, radius, rim, haze, tint];
        let mismatch = self
            .glow
            .as_ref()
            .map(|surface| surface.key != key)
            .unwrap_or(true);
        if mismatch {
            self.glow = GlowSurface::new(memdc, key);
            let Some(surface) = self.glow.as_mut() else { return };
            surface.build_mask();
        }
        let Some(surface) = self.glow.as_mut() else { return };

        // The mask animates at 30 Hz independently of the video cadence.
        let tick = self.started_at.elapsed().as_millis() as u64 / 33;
        if surface.composed_tick != Some(tick) {
            let phase = (tick * 33) as f64;
            let breathe_t = (phase % 2800.0) / 2800.0;
            let tint_t = (phase % 9000.0) / 9000.0;
            let ease = 0.5 - 0.5 * (2.0 * std::f64::consts::PI * breathe_t).cos();
            let (tr, tg, tb) = glow_tint(tint_t, 0.85 + 0.40 * ease);
            surface.compose(tr, tg, tb, 0.38 + 0.62 * ease);
            surface.composed_tick = Some(tick);
        }

        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        // Do not blend the transparent center or blend a corner twice.
        for band in Self::edge_bands(content, tint + 2) {
            let r = intersect(band, clip);
            let (bw, bh) = (r.right - r.left, r.bottom - r.top);
            if bw > 0 && bh > 0 {
                let _ = unsafe {
                    AlphaBlend(
                        memdc, r.left, r.top, bw, bh, surface.dc,
                        r.left - content.left, r.top - content.top, bw, bh, blend,
                    )
                };
            }
        }
    }

    fn edge_bands(content: RECT, depth: i32) -> [RECT; 4] {
        let top = (content.top + depth).min(content.bottom);
        let bottom = (content.bottom - depth).max(top);
        let left = (content.left + depth).min(content.right);
        let right = (content.right - depth).max(left);
        [
            RECT { bottom: top, ..content },
            RECT { top: bottom, ..content },
            RECT { top, bottom, right: left, ..content },
            RECT { top, bottom, left: right, ..content },
        ]
    }

    fn glow_strips(&self, content: RECT) -> [RECT; 4] {
        let (_, _, _, _, _, tint) = self.glow_geometry(content);
        Self::edge_bands(content, tint + 2)
    }

    fn disarm_shield(&mut self) {
        self.set_read_only(false);
        self.show_viewer();
    }

    fn shutdown(&mut self) {
        self.release_inputs();
        self.remove_tray();
        self.stop_transport();
        self.stop_vnc();
        self.release_startup_quarantine();
    }

    /// Only the child session needed this, so the quarantine starts just before
    /// the transport and disappears as soon as the agent is up (plus a short
    /// grace period for the logon shell to finish spawning its own items).
    fn quarantine_startup(&mut self) {
        if self.args.keep_startup || self.startup.is_some() {
            return;
        }
        let data_dir = self.data_dir();
        crate::quarantine::restore_stale(&data_dir);
        let mut quarantine = crate::quarantine::StartupQuarantine::new(data_dir);
        match quarantine.activate() {
            Ok(()) => {
                self.startup = Some(quarantine);
                self.startup_release_at = None;
            }
            Err(error) => {
                tracing::warn!(?error, "startup quarantine failed");
                self.startup = None;
            }
        }
    }

    fn release_startup_quarantine(&mut self) {
        self.startup_release_at = None;
        if let Some(mut quarantine) = self.startup.take() {
            quarantine.restore();
            tracing::info!("startup quarantine released");
        }
    }

    fn on_timer(&mut self) {
        self.process_host_commands();
        let mut full_repaint = false;
        if let Some(rx) = &self.edge_pending {
            match rx.try_recv() {
                Ok(summary) => {
                    self.edge_status = summary;
                    self.repaint_settings_window();
                    self.edge_pending = None;
                    full_repaint = self.settings_inline;
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.edge_status = "读取浏览器状态失败".into();
                    self.repaint_settings_window();
                    self.edge_pending = None;
                    full_repaint = self.settings_inline;
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        let mut damage: Option<RECT> = None;
        if self.poll_wgc() {
            if let Some(content) = self.content_rect() {
                damage = union_rect(damage, content);
            }
        }
        if self.app_mode && self.shield && !self.is_pip() && self.shield_at.elapsed() >= Duration::from_millis(140) {
            self.shield_at = Instant::now();
            if let Some(content) = self.content_rect() {
                damage = union_rect(damage, content);
            }
        }
        // A static desktop still needs its animated border refreshed.
        let glow_on = self.glow_active()
            && unsafe {
                IsWindowVisible(self.hwnd).as_bool() && !IsIconic(self.hwnd).as_bool()
            };
        if glow_on {
            if self.glow_at.elapsed() >= Duration::from_millis(33) {
                self.glow_at = Instant::now();
                if let Some(content) = self.content_rect() {
                    for strip in self.glow_strips(content) {
                        let _ = unsafe { InvalidateRect(self.hwnd, Some(&strip), false) };
                    }
                }
            }
            self.glow_painted = true;
        } else if self.glow_painted {
            self.glow_painted = false;
            if let Some(content) = self.content_rect() {
                let _ = unsafe { InvalidateRect(self.hwnd, Some(&content), false) };
            }
        }
        if let Some(at) = self.startup_release_at {
            if Instant::now() >= at {
                self.release_startup_quarantine();
            }
        }
        if self
            .agent_cursor_click_at
            .map(|at| at.elapsed() < Duration::from_millis(520))
            .unwrap_or(false)
        {
            if let Some(content) = self.content_rect() {
                damage = union_rect(damage, content);
            }
        }
        let mut events = Vec::new();
        while let Ok(event) = self.event_rx.try_recv() {
            events.push(event);
        }
        let last_frame = events
            .iter()
            .rposition(|event| matches!(event, RdpEvent::Frame(_)));
        let last_vnc_frame = events
            .iter()
            .rposition(|event| matches!(event, RdpEvent::VncFrame(_)));
        for (index, event) in events.into_iter().enumerate() {
            if matches!(&event, RdpEvent::Connected { .. } | RdpEvent::Disconnected
                | RdpEvent::AgentReady(_) | RdpEvent::ChildStarted(_) | RdpEvent::Error(_)) {
                self.repaint_settings_window();
            }
            match event {
                RdpEvent::Status(status) => {
                    self.status = status;
                    self.error = None;
                    full_repaint = true;
                }
                RdpEvent::Connected { width, height } => {
                    self.connected = true;
                    self.session_busy = false;
                    self.error = None;
                    self.settings_notice = None;
                    self.reconnect_at = None;
                    self.reconnect_attempts = 0;
                    self.status = format!("Connected · {width}×{height}");
                    self.ensure_cursor_pipe();
                    full_repaint = true;
                }
                RdpEvent::GfxStatus {
                    active,
                    avc420,
                    avc444,
                } => {
                    self.gfx_label = if active {
                        if avc444 {
                            "GFX · H.264 4:4:4".to_owned()
                        } else if avc420 {
                            "GFX · H.264".to_owned()
                        } else {
                            "GFX · RFX".to_owned()
                        }
                    } else {
                        "GFX · OFF".to_owned()
                    };
                    full_repaint = true;
                }
                RdpEvent::Frame(frame) => {
                    self.frames_rx_since += 1;
                    // Under a fast stream, painting every queued frame adds
                    // latency without improving what the user sees. Keep only
                    // the newest frame for this tick; the full repaint picks up
                    // damage from the skipped ones.
                    if Some(index) != last_frame {
                        if self.view_mode == ViewMode::Rdp && !self.desktop.active() && self.wgc_frame.is_none() {
                            full_repaint = true;
                        }
                        self.rdp_frame = Some(frame);
                        continue;
                    }
                    self.rdp_frame = Some(frame.clone());
                    if self.view_mode != ViewMode::Rdp {
                        continue;
                    }
                    if self.desktop.active() || self.wgc_frame.is_some() {
                        self.frame = Some(frame);
                        continue;
                    }
                    if self.frame.as_ref().is_none_or(|f| {
                        f.seq != frame.seq || !Arc::ptr_eq(&f.surface, &frame.surface)
                    }) {
                        let first = self.frame.as_ref().is_none_or(|f| {
                            !Arc::ptr_eq(&f.surface, &frame.surface)
                        });
                        let dirty = if first || self.settings_inline {
                            None
                        } else {
                            frame.dirty
                        };
                        if !first && !self.settings_inline {
                            if let Some(rect) = self.remote_damage_client_rect(&frame, dirty) {
                                damage = union_rect(damage, rect);
                            } else if frame.dirty.is_some() {
                                full_repaint = true;
                            }
                        }
                        self.frame = Some(frame);
                        self.picture_revision = self.picture_revision.wrapping_add(1);
                        if first || self.settings_inline || dirty.is_none() {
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
                    let previous_hwnd = self.app_focus.as_ref().map(|f| f.hwnd);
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
                        match self.app_focus.as_ref().map(|f| f.hwnd) {
                            Some(hwnd) if previous_hwnd != Some(hwnd) => self.start_wgc(hwnd),
                            None => self.stop_wgc(),
                            _ => {}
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
                RdpEvent::WgcStart {
                    request,
                    hwnd,
                    result,
                } => {
                    self.finish_wgc_start(request, hwnd, result);
                    if self.app_mode {
                        full_repaint = true;
                    }
                }
                RdpEvent::VncConnected { width, height } => {
                    self.vnc_status = None;
                    self.status = format!("VNC · {width}×{height}");
                    full_repaint = true;
                }
                RdpEvent::VncFrame(frame) => {
                    // A decoded frame proves the RFB connection is live even
                    // if a transient reconnect status is still queued behind it.
                    self.vnc_status = None;
                    if Some(index) != last_vnc_frame {
                        if self.view_mode == ViewMode::Vnc {
                            full_repaint = true;
                        }
                        self.vnc_frame = Some(frame);
                        continue;
                    }
                    self.vnc_frame = Some(frame.clone());
                    if self.view_mode == ViewMode::Vnc
                        && self
                            .frame
                            .as_ref()
                            .map(|current| {
                                !Arc::ptr_eq(&current.surface, &frame.surface)
                                    || current.seq != frame.seq
                            })
                            .unwrap_or(true)
                    {
                        self.frame = Some(frame);
                        self.picture_revision = self.picture_revision.wrapping_add(1);
                        full_repaint = true;
                    }
                }
                RdpEvent::VncStatus(message) => {
                    self.vnc_status = Some(message.clone());
                    if self.view_mode == ViewMode::Vnc {
                        self.observe();
                        self.status = message;
                        full_repaint = true;
                    }
                }
                RdpEvent::AgentCursor { x, y, click } => {
                    let changed = self.agent_cursor != Some((x, y));
                    self.agent_cursor = Some((x, y));
                    self.agent_cursor_last_at = Some(Instant::now());
                    self.agent_cursor_events = self.agent_cursor_events.saturating_add(1);
                    if click {
                        self.agent_cursor_click_at = Some(Instant::now());
                        full_repaint = true;
                    }
                    if changed {
                        if let Some(content) = self.content_rect() {
                            damage = union_rect(damage, content);
                        }
                    }
                }
                RdpEvent::AgentReady(result) => {
                    match &result {
                        Ok(pipe) => {
                            tracing::info!(pipe, "child agent ready");
                            self.agent_ready = true;
                            // 20 s after the agent reports in, the logon shell
                            // has spawned everything it is going to spawn; give
                            // it that window before handing the Run lists back.
                            if self.startup.is_some() && self.startup_release_at.is_none() {
                                self.startup_release_at =
                                    Some(Instant::now() + Duration::from_secs(20));
                            }
                        }
                        Err(error) => {
                            tracing::warn!(%error, "child agent launch failed");
                            self.agent_ready = false;
                            if self.settings_visible() {
                                self.settings_notice =
                                    Some(format!("子会话代理启动失败：{error}"));
                            }
                        }
                    }
                    self.sync_host_state(true);
                    if self.settings_visible() && result.is_ok() {
                        self.refresh_edge_status();
                    }
                    full_repaint = true;
                }
                RdpEvent::ChildStarted(result) => {
                    self.session_busy = false;
                    match result {
                        Ok(session_id) => {
                            if session_id == 0 {
                                self.session_busy = false;
                                self.session_id = None;
                                self.owned_session = None;
                                self.status = "正在创建新的子会话".to_owned();
                                match self.attach_child_session() {
                                    Ok(()) => {
                                        self.status = "正在连接子会话".to_owned();
                                    }
                                    Err(error) => {
                                        self.set_error(format!("启动子会话失败:{error:#}"));
                                    }
                                }
                            } else {
                                self.session_id = Some(session_id);
                                self.owned_session = Some(session_id);
                                self.status = format!("子会话 {session_id} · 正在连接");
                                self.error = None;
                                self.ensure_cursor_pipe();
                                self.attach_child_session();
                            }
                        }
                        Err(error) => {
                            self.set_error(format!("启动子会话失败：{error}"));
                        }
                    }
                    full_repaint = true;
                }
                RdpEvent::Error(error) => {
                    let locked = error.contains("STATUS_ACCOUNT_LOCKED_OUT")
                        || error.to_ascii_lowercase().contains("0xc0000234");
                    self.set_error(error);
                    if locked {
                        // CredSSP failure repeats the failed logon and extends
                        // the account lockout. Do not auto-reconnect in this
                        // state; the operator must unlock the account first.
                        self.reconnect_at = None;
                        self.status = "账户已锁定 · 解锁后再重试".to_owned();
                    } else {
                        self.schedule_reconnect();
                    }
                    full_repaint = true;
                }
                RdpEvent::Disconnected => {
                    self.observe();
                    self.connected = false;
                    if self.error.is_none() {
                        self.status = "Disconnected".to_owned();
                    }
                    self.schedule_reconnect();
                    full_repaint = true;
                }
            }
        }

        let visible = unsafe { IsWindowVisible(self.hwnd).as_bool() && !IsIconic(self.hwnd).as_bool() };
        let target = if visible && self.connected && self.agent_ready && !self.app_mode
            && self.view_mode == ViewMode::Rdp && self.args.pipe.is_none()
        {
            self.session_id.zip(self.frame.as_ref()).map(|(id, f)| (id, f.width(), f.height()))
        } else {
            None
        };
        let was_local = self.desktop.active();
        if self.desktop.update(self.hwnd, target) {
            self.picture_revision = self.picture_revision.wrapping_add(1);
            if was_local != self.desktop.active() {
                full_repaint = true;
            } else if let Some(content) = self.content_rect() {
                damage = union_rect(damage, content);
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
        if self.last_rx_fps_at.elapsed() >= Duration::from_secs(1) {
            self.rx_fps = self.frames_rx_since as f32 / self.last_rx_fps_at.elapsed().as_secs_f32();
            self.frames_rx_since = 0;
            self.last_rx_fps_at = Instant::now();
        }
        self.flush_mouse_move(false);
        self.maybe_retry();
        self.sync_host_state(false);
        // Keep consuming transport events while hidden, but defer painting
        // until show/restore, which always invalidates the entire surface.
        if !visible {
            return;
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

    fn s(&self, value: i32) -> i32 {
        ((value as f32) * self.ui_scale).round() as i32
    }

    fn apply_topmost(&self) {
        if self.is_fullscreen {
            return;
        }
        let maximized = unsafe { IsZoomed(self.hwnd) }.as_bool();
        let hidden = unsafe { IsIconic(self.hwnd) }.as_bool();
        if hidden {
            return;
        }
        let topmost = unsafe { GetWindowLongPtrW(self.hwnd, GWL_EXSTYLE) } as u32 & WS_EX_TOPMOST.0 != 0;
        if topmost == (self.always_on_top && !maximized) {
            return;
        }
        let insert_after = if self.always_on_top && !maximized {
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
    }

    fn apply_sizing_rule(&self, edge: u32, lparam: LPARAM) {
        // Old HostForm only resizes from corners and locks the child aspect
        // while Shift is held. Anchor the fixed edge/corner so dragging a
        // top-left or bottom-left grip does not jump to another corner.
        if unsafe { GetAsyncKeyState(i32::from(VK_SHIFT.0)) } >= 0 {
            return;
        }
        let Some(frame) = self.frame.as_ref() else {
            return;
        };
        let source_w = i32::from(frame.width()).max(1);
        let source_h = i32::from(frame.height()).max(1);
        let rect = lparam.0 as *mut RECT;
        if rect.is_null() {
            return;
        }
        let anchor_left = matches!(edge, 1 | 4 | 7); // LEFT / TOPLEFT / BOTTOMLEFT
        let anchor_top = matches!(edge, 3 | 4 | 5); // TOP / TOPLEFT / TOPRIGHT
        unsafe {
            let current = *rect;
            let min_h = self.header_height() + self.s(120).max(60);
            let mut width = (current.right - current.left).max(MIN_CLIENT_W);
            let chrome = self.header_height() + self.footer_height();
            let mut height = ((width as f64) * f64::from(source_h) / f64::from(source_w))
                .round() as i32
                + chrome;
            if height < min_h {
                height = min_h;
                width = (((height - chrome) as f64) * f64::from(source_w)
                    / f64::from(source_h))
                    .round() as i32;
                width = width.max(MIN_CLIENT_W);
            }
            if anchor_left {
                (*rect).left = current.right - width;
            } else {
                (*rect).right = current.left + width;
            }
            if anchor_top {
                (*rect).top = current.bottom - height;
            } else {
                (*rect).bottom = current.top + height;
            }
        }
    }

    // Background windows may receive capture messages only while the
    // pointer is over them. Sample only during an explicit local drag, and
    // finish on release even if the pointer left the window between frames.
    fn track_drag(&mut self) {
        if self.resizing() {
            if unsafe { GetAsyncKeyState(i32::from(VK_LBUTTON.0)) } < 0 {
                self.update_resize();
            } else {
                self.finish_resize(None);
            }
        }
    }

    fn begin_resize(&mut self, hit: u32) {
        self.release_inputs();
        let mut point = POINT::default();
        let mut rect = RECT::default();
        unsafe {
            let _ = GetCursorPos(&mut point);
            let _ = GetWindowRect(self.hwnd, &mut rect);
            let _ = SetCapture(self.hwnd);
        }
        self.resize_hit = Some(hit);
        self.resize_origin = Some((point.x, point.y, rect));
        self.drag_started = hit != HTCAPTION;
    }

    fn resizing(&self) -> bool {
        self.resize_hit.is_some()
    }

    fn update_resize(&mut self) {
        let mut point = POINT::default();
        if unsafe { GetCursorPos(&mut point) }.is_ok() {
            self.resize_to(point);
        }
    }

    fn resize_to(&mut self, point: POINT) {
        let (Some(hit), Some((origin_x, origin_y, start))) =
            (self.resize_hit, self.resize_origin)
        else {
            return;
        };
        let dx = point.x - origin_x;
        let dy = point.y - origin_y;
        if !self.drag_started && hit == HTCAPTION {
            if dx.abs() < self.s(4) && dy.abs() < self.s(4) {
                return;
            }
            self.drag_started = true;
            self.pip_bar.pressed = None;
            if unsafe { IsZoomed(self.hwnd) }.as_bool() {
                self.restore_for_drag(start, origin_x, origin_y, point);
                return;
            }
        }
        let min_w = self.s(MIN_CLIENT_W).max(320);
        let min_h = self.s(MIN_CLIENT_H).max(220);
        let mut rect = start;
        match hit {
            HTCAPTION => {
                rect.left += dx;
                rect.right += dx;
                rect.top += dy;
                rect.bottom += dy;
            }
            HTLEFT => {
                rect.left = (start.left + dx).min(start.right - min_w);
            }
            HTRIGHT => {
                rect.right = (start.right + dx).max(start.left + min_w);
            }
            HTTOP => {
                rect.top = (start.top + dy).min(start.bottom - min_h);
            }
            HTBOTTOM => {
                rect.bottom = (start.bottom + dy).max(start.top + min_h);
            }
            HTTOPLEFT => {
                rect.left = (start.left + dx).min(start.right - min_w);
                rect.top = (start.top + dy).min(start.bottom - min_h);
            }
            HTTOPRIGHT => {
                rect.right = (start.right + dx).max(start.left + min_w);
                rect.top = (start.top + dy).min(start.bottom - min_h);
            }
            HTBOTTOMLEFT => {
                rect.left = (start.left + dx).min(start.right - min_w);
                rect.bottom = (start.bottom + dy).max(start.top + min_h);
            }
            HTBOTTOMRIGHT => {
                rect.right = (start.right + dx).max(start.left + min_w);
                rect.bottom = (start.bottom + dy).max(start.top + min_h);
            }
            _ => {}
        }
        let mut current = RECT::default();
        if unsafe { GetWindowRect(self.hwnd, &mut current) }.is_ok() && rect == current {
            return;
        }
        let _ = unsafe {
            SetWindowPos(
                self.hwnd,
                HWND_TOP,
                rect.left,
                rect.top,
                rect.right - rect.left,
                rect.bottom - rect.top,
                SWP_NOZORDER | SWP_NOACTIVATE,
            )
        };
    }

    fn finish_resize(&mut self, release: Option<(HWND, LPARAM)>) {
        let moved = self.drag_started;
        let click = self.pip_bar.released_action(self.ui_scale, release);
        self.cancel_resize();
        if unsafe { GetCapture() } == self.hwnd {
            let _ = unsafe { ReleaseCapture() };
        }
        if moved {
            self.save_bounds();
        } else if let Some(action) = click {
            self.perform_header_action(action);
        }
    }

    fn cancel_resize(&mut self) {
        self.resize_hit = None;
        self.resize_origin = None;
        self.drag_started = false;
        self.pip_bar.pressed = None;
    }

    fn save_bounds(&self) {
        if self.is_fullscreen || self.settings_inline || unsafe { IsZoomed(self.hwnd).as_bool() || IsIconic(self.hwnd).as_bool() } {
            return;
        }
        save_viewer_geometry(self.hwnd);
    }

    fn update_scale(&mut self) {
        // Match the DPI scale of the interactive console (150% on the 2560x1440
        // desktop this viewer runs on), instead of shrinking the chrome to the
        // window width. A 1480px viewer was being drawn at 1.03x while every
        // other app on the desktop was at 1.5x, which made the title bar and
        // settings look like a 1990s utility.
        //
        // Query the window every time: WM_CREATE can fire before the HWND is
        // associated with its monitor and GetDpiForWindow may return 0 there.
        // Falling back to GetDpiForSystem makes the first paint land at the
        // real 150% instead of silently sticking at 1.0 forever.
        let window_dpi = unsafe { GetDpiForWindow(self.hwnd) };
        let dpi = if window_dpi > 0 {
            window_dpi
        } else if self.dpi > 0 {
            self.dpi
        } else {
            unsafe { GetDpiForSystem() }.max(96)
        };
        self.dpi = dpi.max(96);
        let scale = (self.dpi as f32 / 96.0).clamp(1.0, 2.5);
        if (scale - self.ui_scale).abs() < 0.015 {
            return;
        }
        self.ui_scale = scale;
        self.init_fonts();
        let _ = unsafe { InvalidateRect(self.hwnd, None, false) };
    }

    fn header_height(&self) -> i32 {
        if self.is_fullscreen || self.is_pip() {
            0
        } else {
            self.s(HEADER_H).max(30)
        }
    }

    fn footer_height(&self) -> i32 {
        if self.is_fullscreen || self.is_pip() { 0 } else { self.s(FOOTER_H).max(18) }
    }

    fn mouse_over_titlebar(&self) -> bool {
        if self.is_fullscreen {
            return false;
        }
        self.mouse_local
            .map(|(_, y)| y < self.header_height())
            .unwrap_or(false)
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

    fn fitted_rect(&self, content: RECT, source_w: i32, source_h: i32) -> RECT {
        let cw = (content.right - content.left).max(1);
        let ch = (content.bottom - content.top).max(1);
        let sw = source_w.max(1);
        let sh = source_h.max(1);
        let scale = (cw as f32 / sw as f32).min(ch as f32 / sh as f32);
        let w = ((sw as f32) * scale).round().max(1.0) as i32;
        let h = ((sh as f32) * scale).round().max(1.0) as i32;
        RECT {
            left: content.left + (cw - w) / 2,
            top: content.top + (ch - h) / 2,
            right: content.left + (cw - w) / 2 + w,
            bottom: content.top + (ch - h) / 2 + h,
        }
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
        let fit = self.fitted_rect(content, i32::from(frame.width()), i32::from(frame.height()));
        let dst_w = (fit.right - fit.left).max(1) as f32;
        let dst_h = (fit.bottom - fit.top).max(1) as f32;
        let scale_x = dst_w / i32::from(frame.width()).max(1) as f32;
        let scale_y = dst_h / i32::from(frame.height()).max(1) as f32;
        // Include the convolution kernel on both sides of a dirty region.
        let pad = (scale_x.max(scale_y).max(1.0) * 3.0).ceil() as i32;
        let x0 = fit.left + ((left - src_x) as f32 * scale_x).floor() as i32 - pad;
        let y0 = fit.top + ((top - src_y) as f32 * scale_y).floor() as i32 - pad;
        let x1 = fit.left + ((right - src_x) as f32 * scale_x).ceil() as i32 + pad;
        let y1 = fit.top + ((bottom - src_y) as f32 * scale_y).ceil() as i32 + pad;
        let rect = RECT {
            left: x0.clamp(fit.left, fit.right),
            top: y0.clamp(fit.top, fit.bottom),
            right: x1.clamp(fit.left, fit.right),
            bottom: y1.clamp(fit.top, fit.bottom),
        };
        if rect.right <= rect.left || rect.bottom <= rect.top {
            return None;
        }
        let area = i64::from(rect.right - rect.left) * i64::from(rect.bottom - rect.top);
        let total = i64::from(fit.right - fit.left) * i64::from(fit.bottom - fit.top);
        if area * 3 >= total * 2 {
            return Some(fit);
        }
        Some(rect)
    }

    fn cursor_rect_now(&self) -> Option<RECT> {
        if !self.mouse_inside
            || self.mouse_over_titlebar()
            || !self.pointer_visible
            || self.app_mode && self.app_focus.is_none()
        {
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
        let fit = self.fitted_rect(content, i32::from(frame.width()), i32::from(frame.height()));
        let scale_x = (fit.right - fit.left) as f32 / i32::from(frame.width()).max(1) as f32;
        let scale_y = (fit.bottom - fit.top) as f32 / i32::from(frame.height()).max(1) as f32;
        let scale = scale_x.min(scale_y);
        let (local_x, local_y) = ((px - src_x) as f32, (py - src_y) as f32);
        let (x, y, w, h) = if let Some(pointer) = &self.pointer_bitmap {
            (
                fit.left as f32 + local_x * scale_x - pointer.hotspot_x as f32 * scale,
                fit.top as f32 + local_y * scale_y - pointer.hotspot_y as f32 * scale,
                pointer.width as f32 * scale,
                pointer.height as f32 * scale,
            )
        } else {
            (
                fit.left as f32 + local_x * scale_x,
                fit.top as f32 + local_y * scale_y,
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
            self.paint_to(hdc, ps.rcPaint);
            let _ = EndPaint(self.hwnd, &ps);
            if (self.frame.is_some() || self.wgc_frame.is_some())
                && self.painted_revision != self.picture_revision
            {
                self.last_frame_age_ms = self.desktop.frame_age_ms().unwrap_or_else(|| {
                    self.frame.as_ref().map_or(0, |f| f.created_at.elapsed().as_millis() as u64)
                });
                self.painted_revision = self.picture_revision;
                self.frames_since += 1;
            }
        }
    }

    fn paint_to(&mut self, hdc: HDC, damage: RECT) {
        let paint_started = Instant::now();
        unsafe {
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

            let damage_full = damage.left <= 0
                && damage.top <= 0
                && damage.right >= width
                && damage.bottom >= height;
            let damage_chrome = damage.top < header || damage.bottom > height - footer;
            if !had_backbuffer || damage_full || damage_chrome || self.settings_inline {
                if header > 0 {
                    self.draw_header(memdc, width);
                }
                fill(memdc, content, rgb(0, 0, 0));
                self.draw_content(memdc, content, content);
                self.draw_glow(memdc, content, content);
                if footer > 0 {
                    self.draw_footer(memdc, width, height);
                }
                if self.settings_inline {
                    let panel = self.current_settings_panel(content);
                    draw_soft_shadow(memdc, panel, self.s(18).max(8), 0.42);
                    self.draw_settings(memdc, panel);
                }
                let _ = BitBlt(hdc, 0, 0, width, height, memdc, 0, 0, SRCCOPY);
            } else {
                // StretchDIBits only replaces the fitted image. Reset the black
                // bars too, or each animation tick blends over the last glow.
                fill(memdc, damage, rgb(0, 0, 0));
                self.draw_content(memdc, content, damage);
                self.draw_glow(memdc, content, damage);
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
        }
        self.paint_us = paint_started.elapsed().as_micros() as u64;
    }

    fn draw_header(&self, memdc: HDC, width: i32) {
        unsafe {
            let header = self.header_height();
            let maximized = IsZoomed(self.hwnd).as_bool();
            // Pure monochrome Fluent chrome: one flat black caption, one
            // hairline separator, no coloured brand stripe or gradient.
            fill(
                memdc,
                RECT { left: 0, top: 0, right: width, bottom: header },
                rgb(0, 0, 0),
            );
            fill(
                memdc,
                RECT { left: 0, top: header - 1, right: width, bottom: header },
                rgb(36, 36, 36),
            );

            let pad = self.s(12).max(8);
            let compact = width < self.s(820);
            let icon_tile = self.s(28).max(20);
            let text_left = pad + icon_tile + self.s(10).max(6);
            let title = APP_TITLE;
            if !compact {
                let tile_rect = RECT {
                    left: pad,
                    top: (header - icon_tile) / 2,
                    right: pad + icon_tile,
                    bottom: (header + icon_tile) / 2,
                };
                fill_round_rect(
                    memdc,
                    tile_rect,
                    self.s(7).max(4),
                    rgb(10, 10, 10),
                    Some(rgb(52, 52, 52)),
                );
                self.draw_app_mark(memdc, tile_rect);
                draw_text(
                    memdc,
                    title,
                    RECT {
                        left: text_left,
                        top: 0,
                        right: width - self.s(440).max(120),
                        bottom: header,
                    },
                    self.font_title,
                    rgb(255, 255, 255),
                );
            }

            let state_text = if width < self.s(480) {
                if self.error.is_some() { "连接错误" }
                else if self.args.read_only { "只读" } else { "可控" }
            } else if self.app_mode && self.shield {
                "只读观察 · 键鼠已屏蔽"
            } else if self.view_mode == ViewMode::Vnc {
                if self.vnc_status.is_some() {
                    "VNC · 连接中"
                } else if self.args.read_only {
                    "VNC 观察"
                } else {
                    "VNC · 可控制"
                }
            } else if self.args.read_only {
                "只读观察"
            } else if self.error.is_some() {
                "连接错误"
            } else if self.connected {
                "已连接 · 可控制"
            } else {
                "正在连接子会话"
            };
            // Error / online state is carried by the label and dot weight,
            // never by hue: the whole app stays black, white and neutral grey.
            let state_color = if self.error.is_some() {
                rgb(255, 255, 255)
            } else if self.app_mode && self.shield {
                rgb(205, 205, 205)
            } else if self.connected {
                rgb(255, 255, 255)
            } else {
                rgb(140, 140, 140)
            };
            let pill_h = self.s(24).max(16);
            let pill_x = if compact {
                pad
            } else {
                text_left + text_width(self.font_title, title) + self.s(14).max(6)
            };
            let pill_w = self.s(24).max(12)
                + text_width(self.font_small, state_text)
                + self.s(10).max(6);
            let pill_right_limit = width - self.s(if width < self.s(480) { 258 } else if compact { 310 } else { 512 });
            if pill_x + pill_w < pill_right_limit {
                draw_status_pill(
                    memdc,
                    RECT {
                        left: pill_x,
                        top: (header - pill_h) / 2,
                        right: pill_x + pill_w,
                        bottom: (header + pill_h) / 2,
                    },
                    state_text,
                    state_color,
                    self.font_small,
                    self.s(6).max(3),
                );
            }

            if !compact {
                let meta_left = pill_x + pill_w + self.s(12);
                let meta = format!(
                    "Session {}  ·  {}×{}",
                    self.session_id
                        .map(|id| id.to_string())
                        .unwrap_or_else(|| "—".to_owned()),
                    self.args.width,
                    self.args.height,
                );
                draw_text(
                    memdc,
                    &meta,
                    RECT {
                        left: meta_left,
                        top: 0,
                        right: pill_right_limit,
                        bottom: header,
                    },
                    self.font_tiny,
                    rgb(150, 150, 150),
                );
            }

            for (action, rect, label) in header_buttons(
                width,
                header,
                self.args.read_only,
                self.app_mode,
                self.ui_scale,
                self.hover_action,
                compact,
            ) {
                let accent_button = match action {
                    HeaderAction::TakeControl => self.args.read_only,
                    HeaderAction::ReleaseControl => !self.args.read_only,
                    HeaderAction::AppOnly => self.app_mode,
                    HeaderAction::Mode => self.view_mode == ViewMode::Vnc,
                    _ => false,
                };
                draw_fluent_button(
                    memdc,
                    rect,
                    label,
                    self.font_small,
                    accent_button,
                    self.hover_action == Some(action),
                    false,
                    self.s(6).max(3),
                );
            }

            for (action, rect, glyph) in
                caption_buttons(width, header, self.ui_scale, maximized)
            {
                let hovered = self.hover_action == Some(action);
                draw_caption_button(
                    memdc,
                    rect,
                    glyph,
                    self.font_icon,
                    hovered,
                    action == HeaderAction::Close,
                );
            }
        }
    }

    fn draw_app_mark(&self, hdc: HDC, tile: RECT) {
        // A small line-art monitor replaces the blue raster app icon inside
        // the caption, keeping the title bar strictly monochrome.
        let stroke = self.s(1).max(1);
        let inset = self.s(6).max(4);
        let screen = RECT {
            left: tile.left + inset,
            top: tile.top + inset,
            right: tile.right - inset,
            bottom: tile.bottom - inset - self.s(3),
        };
        if screen.right <= screen.left || screen.bottom <= screen.top {
            return;
        }
        fill(
            hdc,
            RECT { left: screen.left, top: screen.top, right: screen.right, bottom: screen.top + stroke },
            rgb(255, 255, 255),
        );
        fill(
            hdc,
            RECT { left: screen.left, top: screen.bottom - stroke, right: screen.right, bottom: screen.bottom },
            rgb(255, 255, 255),
        );
        fill(
            hdc,
            RECT { left: screen.left, top: screen.top, right: screen.left + stroke, bottom: screen.bottom },
            rgb(255, 255, 255),
        );
        fill(
            hdc,
            RECT { left: screen.right - stroke, top: screen.top, right: screen.right, bottom: screen.bottom },
            rgb(255, 255, 255),
        );
        let cx = (screen.left + screen.right) / 2;
        fill(
            hdc,
            RECT {
                left: cx - stroke,
                top: screen.bottom,
                right: cx + stroke,
                bottom: screen.bottom + self.s(3),
            },
            rgb(255, 255, 255),
        );
        fill(
            hdc,
            RECT {
                left: cx - self.s(5).max(2),
                top: screen.bottom + self.s(3),
                right: cx + self.s(5).max(2),
                bottom: screen.bottom + self.s(3) + stroke,
            },
            rgb(255, 255, 255),
        );
    }

    fn draw_wgc_frame(&mut self, memdc: HDC, dst: RECT, clip: RECT) -> bool {
        let Some(frame) = &self.wgc_frame else {
            return false;
        };
        let clip = intersect(clip, dst);
        if clip.right <= clip.left || clip.bottom <= clip.top {
            return true;
        }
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
        let saved = unsafe { SaveDC(memdc) };
        let _ = unsafe { IntersectClipRect(memdc, clip.left, clip.top, clip.right, clip.bottom) };
        let dst_w = (dst.right - dst.left).max(1);
        let dst_h = (dst.bottom - dst.top).max(1);
        let src_w = frame.width as i32;
        let src_h = frame.height as i32;
        if src_w <= dst_w && src_h <= dst_h {
            // Native 1:1 presentation when the panel is smaller than the app.
            let x = dst.left + (dst_w - src_w) / 2;
            let y = dst.top + (dst_h - src_h) / 2;
            fill(memdc, dst, rgb(0, 0, 0));
            unsafe {
                SetDIBitsToDevice(
                    memdc,
                    x,
                    y,
                    src_w as u32,
                    src_h as u32,
                    0,
                    0,
                    0,
                    frame.height,
                    frame.bgra.as_ptr() as *const c_void,
                    &bmi,
                    DIB_RGB_COLORS,
                );
            }
        } else {
            let scaled = self.scaler.image(
                self.picture_revision,
                &frame.bgra,
                (frame.width, frame.height),
                (dst_w as u32, dst_h as u32),
            );
            if scaled.is_some() {
                bmi.bmiHeader.biWidth = dst_w;
                bmi.bmiHeader.biHeight = -dst_h;
            }
            let _ = unsafe { SetStretchBltMode(memdc, COLORONCOLOR) };
            unsafe {
                StretchDIBits(
                    memdc,
                    dst.left,
                    dst.top,
                    dst_w,
                    dst_h,
                    0,
                    0,
                    bmi.bmiHeader.biWidth,
                    -bmi.bmiHeader.biHeight,
                    Some(scaled.unwrap_or(&frame.bgra).as_ptr().cast()),
                    &bmi,
                    DIB_RGB_COLORS,
                    SRCCOPY,
                );
            }
        }
        if saved != 0 {
            let _ = unsafe { RestoreDC(memdc, saved) };
        }
        true
    }

    fn draw_content(&mut self, memdc: HDC, content: RECT, clip: RECT) {
        let clip = intersect(clip, content);
        if clip.right <= clip.left || clip.bottom <= clip.top {
            return;
        }
        if self.app_mode && self.wgc_reader.is_some() && self.wgc_frame.is_some() {
            let frame = self.wgc_frame.as_ref();
            if let Some(frame) = frame {
                let fit = self.fitted_rect(
                    content,
                    frame.width as i32,
                    frame.height as i32,
                );
                if self.draw_wgc_frame(memdc, fit, clip) {
                    self.cursor_rect = None;
                    if self.shield {
                        self.draw_shield(memdc, fit);
                    }
                    return;
                }
            }
        }
        if self.app_mode && self.wgc_reader.is_some() && self.wgc_error.is_none() {
            self.draw_content_message(
                memdc,
                clip,
                content,
                "APP · 正在建立 WGC 视频流",
                false,
                true,
            );
            self.cursor_rect = None;
            if self.shield {
                self.draw_shield(memdc, content);
            }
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
                        .unwrap_or("等待前台应用…"),
                    self.app_error.is_some(),
                    true,
                );
                self.cursor_rect = None;
                if self.app_mode && self.shield {
                    self.draw_shield(memdc, content);
                }
            } else {
                let (src_x, src_y, _, _) =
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
                let fit = self.fitted_rect(
                    content,
                    frame.width() as i32,
                    frame.height() as i32,
                );
                let dst_w = (fit.right - fit.left).max(1);
                let dst_h = (fit.bottom - fit.top).max(1);
                let scale_x = dst_w as f32 / frame.width().max(1) as f32;
                let scale_y = dst_h as f32 / frame.height().max(1) as f32;
                let full_w = (frame.width() as f32 * scale_x).round() as i32;
                let full_h = (frame.height() as f32 * scale_y).round() as i32;
                let origin_x = fit.left - (src_x as f32 * scale_x).round() as i32;
                let origin_y = fit.top - (src_y as f32 * scale_y).round() as i32;
                let saved = unsafe { SaveDC(memdc) };
                let _ = unsafe {
                    IntersectClipRect(memdc, clip.left, clip.top, clip.right, clip.bottom)
                };
                // Downsample on the GPU before readback only if the entire
                // window fits at half resolution. Keep input in desktop coordinates.
                self.desktop.request_half(
                    full_w * 2 <= i32::from(frame.width()) && full_h * 2 <= i32::from(frame.height()),
                );
                let remote;
                let (pixels, divisor) = if let Some(local) = self.desktop.pixels() {
                    local
                } else {
                    remote = frame.surface.pixels();
                    (remote.as_slice(), 1)
                };
                let src = (u32::from(frame.width()) / divisor, u32::from(frame.height()) / divisor);
                bmi.bmiHeader.biWidth = src.0 as i32;
                bmi.bmiHeader.biHeight = -(src.1 as i32);
                let scaled = self.scaler.image(
                    self.picture_revision, pixels, src, (full_w as u32, full_h as u32),
                );
                if scaled.is_some() {
                    bmi.bmiHeader.biWidth = full_w;
                    bmi.bmiHeader.biHeight = -full_h;
                }
                unsafe {
                    SetStretchBltMode(memdc, COLORONCOLOR);
                    StretchDIBits(
                        memdc, origin_x, origin_y, full_w, full_h, 0, 0,
                        bmi.bmiHeader.biWidth, -bmi.bmiHeader.biHeight,
                        Some(scaled.unwrap_or(pixels).as_ptr().cast()), &bmi, DIB_RGB_COLORS, SRCCOPY,
                    );
                }
                if saved != 0 {
                    let _ = unsafe { RestoreDC(memdc, saved) };
                }
                // Windows owns the real arrow, including during control.
                // Only the child agent's independent marker belongs in the frame.
                if !self.args.no_cursor {
                    self.draw_agent_cursor(memdc, fit, &frame, src_x, src_y, clip);
                }
                if self.app_mode && self.shield {
                    self.draw_shield(memdc, fit);
                }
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
        let footer = self.footer_height();
        let pad = self.s(10).max(5);
        let bg = rgb(0, 0, 0);
        fill(
            memdc,
            RECT { left: 0, top: height - footer, right: width, bottom: height },
            bg,
        );
        fill(
            memdc,
            RECT { left: 0, top: height - footer, right: width, bottom: height - footer + 1 },
            rgb(34, 34, 34),
        );
        let elapsed = self.started_at.elapsed().as_secs();
        let uptime = format!("{:02}:{:02}", elapsed / 60, elapsed % 60);
        let left_status = if let Some(error) = &self.error {
            format!("  {}", short_error(error, 92))
        } else {
            let rate = if self.fps >= 0.5 {
                format!("{:.0} fps", self.fps)
            } else if self.connected {
                "idle".to_owned()
            } else {
                "…".to_owned()
            };
            let mode_label = if self.view_mode == ViewMode::Vnc {
                "VNC"
            } else if self.app_mode {
                if self.wgc_reader.is_some() {
                    "WGC"
                } else if self.wgc_starting {
                    "APP 连接中"
                } else if self.wgc_error.is_some() {
                    "APP · WGC 降级"
                } else {
                    "APP"
                }
            } else {
                "RDP"
            };
            format!(
                "{}  ·  {}  ·  {}",
                mode_label, rate, uptime
            )
        };
        let text_top = height - footer + self.s(4);
        draw_text(
            memdc,
            &left_status,
            RECT {
                left: pad,
                top: text_top,
                right: if width < self.s(580) { width - pad } else { width - self.s(250) },
                bottom: height - self.s(2),
            },
            self.font_tiny,
            if self.error.is_some() { rgb(255, 255, 255) } else { rgb(160, 160, 160) },
        );
        if width < self.s(580) {
            return;
        }
        let right = if !self.gfx_label.is_empty() {
            format!(
                "{}  ·  {}  ·  UI {:.0}%",
                if self.desktop.active() { "本地无损" } else { &self.gfx_label },
                if self.args.read_only { "只读" } else { "可控" },
                self.ui_scale * 100.0,
            )
        } else if self.args.read_only {
            format!("本地子会话  ·  只读  ·  UI {:.0}%", self.ui_scale * 100.0)
        } else {
            format!("本地子会话  ·  可控  ·  UI {:.0}%", self.ui_scale * 100.0)
        };
        draw_text(
            memdc,
            &right,
            RECT {
                left: width - self.s(250).max(90),
                top: text_top,
                right: width - pad,
                bottom: height - self.s(2),
            },
            self.font_tiny,
            rgb(130, 130, 130),
        );
    }

    fn draw_settings(&self, memdc: HDC, panel: RECT) {
        let s = self.ui_scale;
        let radius = self.s(14).max(7);
        fill_round_rect(memdc, panel, radius, rgb(48, 48, 48), None);
        let inner = RECT {
            left: panel.left + 1,
            top: panel.top + 1,
            right: panel.right - 1,
            bottom: panel.bottom - 1,
        };
        fill_round_rect(memdc, inner, radius - 1, rgb(8, 8, 8), None);

        let cap_h = self.s(42).max(28);
        let cap_rect = RECT {
            left: inner.left,
            top: inner.top,
            right: inner.right,
            bottom: panel.top + cap_h,
        };
        fill_round_rect(memdc, cap_rect, radius - 1, rgb(12, 12, 12), None);
        // Keep the caption's bottom edge square so the body continues
        // seamlessly below it.
        fill(
            memdc,
            RECT {
                left: cap_rect.left,
                top: cap_rect.top + radius,
                right: cap_rect.right,
                bottom: cap_rect.bottom,
            },
            rgb(12, 12, 12),
        );
        fill(
            memdc,
            RECT {
                left: cap_rect.left,
                top: cap_rect.bottom - 1,
                right: cap_rect.right,
                bottom: cap_rect.bottom,
            },
            rgb(40, 40, 40),
        );
        let pad = self.s(22).max(10);
        draw_text(
            memdc,
            "Cua · 子会话设置",
            RECT {
                left: panel.left + pad,
                top: panel.top + self.s(11),
                right: panel.right - self.s(54),
                bottom: panel.top + cap_h,
            },
            self.font_small,
            rgb(255, 255, 255),
        );
        let close = settings_close_rect(panel, s);
        let close_hover = self.settings_hover == Some(SettingsAction::Dismiss);
        let close_visual = RECT {
            left: close.left + self.s(2),
            top: close.top + self.s(2),
            right: close.right - self.s(2),
            bottom: close.bottom - self.s(2),
        };
        draw_caption_button(
            memdc,
            close_visual,
            "\u{E8BB}",
            self.font_icon,
            close_hover,
            true,
        );

        let heading_top = panel.top + self.s(58);
        draw_text(
            memdc,
            "子会话设置",
            RECT {
                left: panel.left + pad,
                top: heading_top,
                right: panel.right - pad,
                bottom: heading_top + self.s(24),
            },
            self.font_title,
            rgb(255, 255, 255),
        );
        draw_text(
            memdc,
            "这些操作作用于同一个 Windows 子会话。注销和重新启动会关闭其中的所有应用，执行前会再次确认。",
            RECT {
                left: panel.left + pad,
                top: panel.top + self.s(90),
                right: panel.right - pad,
                bottom: panel.top + self.s(134),
            },
            self.font_tiny,
            rgb(150, 150, 150),
        );

        draw_text(
            memdc,
            "回退",
            RECT {
                left: panel.left + self.s(270),
                top: panel.top + self.s(62),
                right: panel.left + self.s(316),
                bottom: panel.top + self.s(84),
            },
            self.font_tiny,
            rgb(130, 130, 130),
        );
        for (action, rect, label, active) in
            settings_codec_buttons(panel, s, self.args.codec)
        {
            let hovered = self.settings_hover == Some(action);
            draw_fluent_button(
                memdc,
                rect,
                label,
                self.font_tiny,
                active,
                hovered,
                false,
                self.s(6).max(3),
            );
        }

        let info = RECT {
            left: panel.left + pad,
            top: panel.top + self.s(140),
            right: panel.right - pad,
            bottom: panel.top + self.s(194),
        };
        fill_round_rect(memdc, info, self.s(8).max(4), rgb(12, 12, 12), Some(rgb(42, 42, 42)));
        let info_text = format!(
            "Session {}  ·  {}×{}  ·  {}\n凭据：{}",
            self.session_id
                .map(|id| id.to_string())
                .unwrap_or_else(|| "—".to_owned()),
            self.args.width,
            self.args.height,
            if self.args.read_only { "只读观察" } else { "用户控制" },
            self.credential_user
                .as_deref()
                .map(|user| if self.credential_saved {
                    format!("{user}（Windows Credential Manager）")
                } else {
                    format!("{user}（Windows 自动登录）")
                })
                .unwrap_or_else(|| "未设置自动登录凭据".to_owned()),
        );
        draw_text(
            memdc,
            &info_text,
            RECT {
                left: info.left + self.s(12),
                top: info.top + self.s(6),
                right: info.right - self.s(12),
                bottom: info.bottom - self.s(4),
            },
            self.font_tiny,
            rgb(230, 230, 230),
        );

        let edge = RECT {
            left: panel.left + pad,
            top: panel.top + self.s(202),
            right: panel.right - pad,
            bottom: panel.top + self.s(276),
        };
        fill_round_rect(memdc, edge, self.s(8).max(4), rgb(12, 12, 12), Some(rgb(42, 42, 42)));
        draw_text(
            memdc,
            &self.edge_status,
            RECT {
                left: edge.left + self.s(12),
                top: edge.top + self.s(7),
                right: edge.right - self.s(12),
                bottom: edge.bottom - self.s(5),
            },
            self.font_tiny,
            rgb(230, 230, 230),
        );

        for (action, rect, label, accent, danger) in settings_buttons(
            panel,
            s,
            self.args.read_only,
            self.connected,
        ) {
            let hovered = self.settings_hover == Some(action);
            draw_fluent_button(
                memdc,
                rect,
                label,
                self.font_small,
                accent,
                hovered,
                danger,
                self.s(6).max(3),
            );
        }

        let check = settings_checkbox_rect(panel, s);
        let checked = self.headless_auto_disable;
        fill_round_rect(
            memdc,
            check,
            self.s(4).max(2),
            if checked { rgb(255, 255, 255) } else { rgb(10, 10, 10) },
            Some(if checked { rgb(255, 255, 255) } else { rgb(70, 70, 70) }),
        );
        if checked {
            draw_text_cell(memdc, "✓", check, self.font_small, rgb(0, 0, 0));
        }
        draw_text(
            memdc,
            "下次启动后自动关闭路由（无头模式：远程软件接管主会话）",
            RECT {
                left: check.right + self.s(8),
                top: check.top - self.s(3),
                right: panel.right - pad,
                bottom: check.bottom + self.s(3),
            },
            self.font_tiny,
            rgb(230, 230, 230),
        );

        if let Some(notice) = &self.settings_notice {
            draw_text(
                memdc,
                notice,
                RECT {
                    left: panel.left + pad,
                    top: panel.top + self.s(497),
                    right: panel.right - pad,
                    bottom: panel.top + self.s(512),
                },
                self.font_tiny,
                rgb(255, 255, 255),
            );
        }
    }

    fn set_settings_open(&mut self, open: bool) {
        if open && !self.settings_window.is_invalid() {
            let _ = unsafe { SetForegroundWindow(self.settings_window) };
            return;
        }
        if self.settings_visible() == open {
            return;
        }
        self.release_inputs();
        self.settings_hover = None;
        if open {
            self.pip_bar.hide();
            if !self.is_fullscreen && !unsafe { IsZoomed(self.hwnd).as_bool() } {
                if let Err(error) = self.show_settings_window() {
                    tracing::error!(?error, "failed to create settings window");
                    return;
                }
            } else {
                self.settings_inline = true;
            }
            self.refresh_edge_status();
        } else {
            self.settings_inline = false;
            self.end_settings_drag();
            if !self.settings_window.is_invalid() {
                let hwnd = std::mem::take(&mut self.settings_window);
                let _ = unsafe { DestroyWindow(hwnd) };
            }
        }
        let _ = unsafe { InvalidateRect(self.hwnd, None, false) };
    }

    fn current_settings_panel(&self, content: RECT) -> RECT {
        let base = settings_panel(content, self.ui_scale);
        let Some((left, top)) = self.settings_position else {
            return base;
        };
        let width = base.right - base.left;
        let height = base.bottom - base.top;
        let left = left.clamp(content.left, (content.right - width).max(content.left));
        let top = top.clamp(content.top, (content.bottom - height).max(content.top));
        RECT {
            left,
            top,
            right: left + width,
            bottom: top + height,
        }
    }

    fn begin_settings_drag(&mut self, x: i32, y: i32, panel: RECT) -> bool {
        if !self.settings_inline
            || x < panel.left
            || x >= panel.right
            || y < panel.top
            || y >= panel.bottom
        {
            return false;
        }
        self.settings_position = Some((panel.left, panel.top));
        self.settings_drag = Some(SettingsDrag {
            start_x: x,
            start_y: y,
            panel_left: panel.left,
            panel_top: panel.top,
        });
        self.settings_hover = None;
        let _ = unsafe { SetCapture(self.hwnd) };
        let _ = unsafe { InvalidateRect(self.hwnd, None, false) };
        true
    }

    fn update_settings_drag(&mut self, x: i32, y: i32) -> bool {
        let Some(drag) = self.settings_drag else {
            return false;
        };
        let Some(content) = self.content_rect() else {
            return true;
        };
        let base = settings_panel(content, self.ui_scale);
        let width = base.right - base.left;
        let height = base.bottom - base.top;
        let left = (drag.panel_left + x - drag.start_x)
            .clamp(content.left, (content.right - width).max(content.left));
        let top = (drag.panel_top + y - drag.start_y)
            .clamp(content.top, (content.bottom - height).max(content.top));
        if self.settings_position != Some((left, top)) {
            self.settings_position = Some((left, top));
            let _ = unsafe { InvalidateRect(self.hwnd, None, false) };
        }
        true
    }

    fn end_settings_drag(&mut self) -> bool {
        if self.settings_drag.take().is_some() {
            let _ = unsafe { ReleaseCapture() };
            let _ = unsafe { InvalidateRect(self.hwnd, None, false) };
            true
        } else {
            false
        }
    }

    fn settings_hit(&self, x: i32, y: i32) -> Option<SettingsAction> {
        let content = self.content_rect()?;
        let panel = self.current_settings_panel(content);
        self.settings_panel_hit(panel, x, y)
    }

    fn settings_panel_hit(&self, panel: RECT, x: i32, y: i32) -> Option<SettingsAction> {
        if x < panel.left || x >= panel.right || y < panel.top || y >= panel.bottom {
            return None;
        }
        let close = settings_close_rect(panel, self.ui_scale);
        if x >= close.left && x < close.right && y >= close.top && y < close.bottom {
            return Some(SettingsAction::Dismiss);
        }
        let check = settings_checkbox_rect(panel, self.ui_scale);
        if x >= check.left - self.s(4)
            && x < panel.right - self.s(22)
            && y >= check.top - self.s(6)
            && y < check.bottom + self.s(6)
        {
            return Some(SettingsAction::Headless);
        }
        if let Some((action, _, _, _)) = settings_codec_buttons(panel, self.ui_scale, self.args.codec)
            .into_iter()
            .find(|(_, rect, _, _)| {
                x >= rect.left && x < rect.right && y >= rect.top && y < rect.bottom
            })
        {
            return Some(action);
        }
        settings_buttons(panel, self.ui_scale, self.args.read_only, self.connected)
            .into_iter()
            .find(|(_, rect, _, _, _)| {
                x >= rect.left && x < rect.right && y >= rect.top && y < rect.bottom
            })
            .map(|(action, _, _, _, _)| action)
    }

    fn caption_hit(&self, x: i32, y: i32) -> Option<HeaderAction> {
        if self.is_fullscreen || y < 0 || y >= self.header_height() {
            return None;
        }
        let mut client = RECT::default();
        let _ = unsafe { GetClientRect(self.hwnd, &mut client) };
        let width = client.right.max(1);
        let maximized = unsafe { IsZoomed(self.hwnd) }.as_bool();
        caption_buttons(width, self.header_height(), self.ui_scale, maximized)
            .into_iter()
            .find(|(_, rect, _)| {
                x >= rect.left && x < rect.right && y >= rect.top && y < rect.bottom
            })
            .map(|(action, _, _)| action)
    }

    fn hit_header(&self, x: i32, y: i32) -> Option<HeaderAction> {
        if self.is_fullscreen || y < 0 || y >= self.header_height() {
            return None;
        }
        if let Some(action) = self.caption_hit(x, y) {
            return Some(action);
        }
        let mut client = RECT::default();
        let _ = unsafe { GetClientRect(self.hwnd, &mut client) };
        let width = client.right.max(1);
        let header = self.header_height();
        let compact = width < self.s(820);
        header_buttons(
            width,
            header,
            self.args.read_only,
            self.app_mode,
            self.ui_scale,
            self.hover_action,
            compact,
        )
        .into_iter()
        .find(|(_, rect, _)| {
            x >= rect.left && x < rect.right && y >= rect.top && y < rect.bottom
        })
        .map(|(action, _, _)| action)
    }

    fn perform_header_action(&mut self, action: HeaderAction) {
        match action {
            HeaderAction::TakeControl | HeaderAction::ReleaseControl => self.toggle_control(),
            HeaderAction::Pin => self.toggle_pin(),
            HeaderAction::AppOnly => self.toggle_app_mode(),
            HeaderAction::Mode => self.show_mode_menu(),
            HeaderAction::Edge => self.open_edge(),
            HeaderAction::Fit => self.fit_window_to_content(),
            HeaderAction::Settings => self.set_settings_open(!self.settings_inline),
            HeaderAction::Minimize => {
                // Normal app semantics: minimize keeps the taskbar button,
                // so the user can restore from the taskbar. Closing (or the
                // tray command) is what hides the window to the tray.
                self.set_settings_open(false);
                let _ = unsafe { ShowWindow(self.hwnd, SW_MINIMIZE) };
            }
            HeaderAction::Maximize => {
                self.set_settings_open(false);
                let maximized = unsafe { IsZoomed(self.hwnd) }.as_bool();
                if !maximized {
                    self.remember_pip_bounds();
                    let _ = unsafe { ShowWindow(self.hwnd, SW_MAXIMIZE) };
                } else {
                    let how = if self.args.read_only { SW_SHOWNOACTIVATE } else { SW_RESTORE };
                    let _ = unsafe { ShowWindow(self.hwnd, how) };
                    if let Some(bounds) = self.pip_bounds {
                        let _ = unsafe {
                            SetWindowPos(
                                self.hwnd,
                                HWND_TOP,
                                bounds.left,
                                bounds.top,
                                (bounds.right - bounds.left).max(self.s(MIN_CLIENT_W)),
                                (bounds.bottom - bounds.top).max(self.s(MIN_CLIENT_H)),
                                SWP_NOZORDER | SWP_NOACTIVATE,
                            )
                        };
                    }
                    if !self.resizing() {
                        self.save_bounds();
                    }
                }
                // SW_RESTORE leaves a previously topmost small window in the
                // normal z-order on some shells; old HostForm stayed topmost.
                self.apply_topmost();
            }
            HeaderAction::Close => {
                let _ = unsafe { PostMessageW(self.hwnd, WM_CLOSE, WPARAM(0), LPARAM(0)) };
            }
        }
    }

    fn toggle_control(&mut self) {
        if self.args.read_only {
            self.take_control();
        } else {
            self.observe();
        }
    }

    fn take_control(&mut self) {
        if self.app_mode {
            self.toggle_app_mode();
        }
        self.set_settings_open(false);
        // Keep an observation window passive even when control was requested
        // from its floating caption or the tray.
        if self.is_pip() {
            self.remember_pip_bounds();
            let _ = unsafe { ShowWindow(self.hwnd, SW_MAXIMIZE) };
        }
        self.set_read_only(false);
        self.show_viewer();
    }

    fn observe(&mut self) {
        self.set_read_only(true);
    }

    fn set_read_only(&mut self, read_only: bool) {
        self.release_inputs();
        self.shield = read_only && self.app_mode;
        if self.args.read_only == read_only {
            return;
        }
        self.args.read_only = read_only;
        unsafe {
            let style = GetWindowLongPtrW(self.hwnd, GWL_EXSTYLE) as u32;
            let style = (style & !WS_EX_NOACTIVATE.0) | viewer_ex_style(read_only).0;
            SetWindowLongPtrW(self.hwnd, GWL_EXSTYLE, style as isize);
            let _ = InvalidateRect(self.hwnd, None, false);
        }
        if self.connected {
            self.status = if read_only { "Connected · observing" } else { "Connected · control" }.into();
        }
        self.update_tray();
    }

    fn toggle_pin(&mut self) {
        self.always_on_top = !self.always_on_top;
        self.apply_topmost();
        if self.pip_bar.visible() {
            let _ = unsafe { InvalidateRect(self.pip_bar.hwnd, None, false) };
        }
        let _ = unsafe { InvalidateRect(self.hwnd, None, false) };
    }

    fn toggle_app_mode(&mut self) {
        self.observe();
        self.desktop.stop();
        self.picture_revision = self.picture_revision.wrapping_add(1);
        self.app_mode = !self.app_mode;
        self.cursor_rect = None;
        if self.app_mode {
            self.shield = true;
            self.shield_at = Instant::now();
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
            self.stop_wgc();
            self.app_watcher = None;
            self.app_focus = None;
            self.app_message = None;
            self.app_error = None;
            self.shield = false;
        }
        let _ = unsafe { InvalidateRect(self.hwnd, None, false) };
    }

    fn toggle_fullscreen(&mut self) {
        self.set_settings_open(false);
        self.pip_bar.hide();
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

    fn open_edge(&mut self) {
        if !self.connected {
            self.settings_notice = Some("子会话未连接，无法打开浏览器".to_owned());
            return;
        }
        self.settings_notice = Some("正在子会话中打开浏览器…".to_owned());
        let _ = unsafe { InvalidateRect(self.hwnd, None, false) };
        match crate::appfocus::open_edge() {
            Ok(_) => {
                self.settings_notice = Some("已请求在子会话打开 CuaEdge 浏览器".to_owned());
                self.refresh_edge_status();
            }
            Err(error) => self.settings_notice = Some(format!("打开浏览器失败：{error:#}")),
        }
    }

    fn refresh_edge_status(&mut self) {
        if self.edge_pending.is_some() {
            return;
        }
        self.edge_status = "浏览器状态：读取中…".to_owned();
        let (tx, rx) = mpsc::channel();
        self.edge_pending = Some(rx);
        let _ = std::thread::Builder::new().name("viewer-browser-status".into()).spawn(move || {
            let _ = tx.send(Self::edge_summary());
        });
        let _ = unsafe { InvalidateRect(self.hwnd, None, false) };
    }

    fn edge_summary() -> String {
        match crate::appfocus::edge_status() {
            Ok(value) => {
                let profile = value
                    .get("profile")
                    .and_then(Value::as_str)
                    .unwrap_or("—");
                let browser = value
                    .get("browser")
                    .and_then(Value::as_str)
                    .unwrap_or("edge");
                let browser_label = if browser.eq_ignore_ascii_case("chrome") {
                    "Chrome"
                } else {
                    "Edge"
                };
                let exe = value
                    .get("browser_exe")
                    .and_then(Value::as_str)
                    .or_else(|| value.get("edge_exe").and_then(Value::as_str))
                    .unwrap_or("");
                let version = if exe.is_empty() {
                    "未安装".to_owned()
                } else {
                    let exe_name = Path::new(exe)
                        .file_name()
                        .and_then(|name| name.to_str())
                        .unwrap_or(exe);
                    match file_version(Path::new(exe)) {
                        Some(version) => format!("{browser_label} {version}"),
                        None => format!("{exe_name}（版本未知）"),
                    }
                };
                let cdp = value
                    .get("cdp")
                    .and_then(|v| v.get("port"))
                    .and_then(Value::as_u64)
                    .filter(|port| *port > 0)
                    .map(|port| format!("127.0.0.1:{port}"))
                    .unwrap_or_else(|| "未开启".to_owned());
                let holders = value
                    .get("holders")
                    .and_then(Value::as_array)
                    .map(|items| items.len())
                    .unwrap_or(0);
                let state = if holders > 0 {
                    let first = value
                        .get("holders")
                        .and_then(Value::as_array)
                        .and_then(|items| items.first());
                    let pid = first
                        .and_then(|item| item.get("pid"))
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    let session = first
                        .and_then(|item| item.get("session"))
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    if holders > 1 {
                        format!("被占用：PID {pid}（session {session}），另有 {} 个进程", holders - 1)
                    } else {
                        format!("被占用：PID {pid}（session {session}）")
                    }
                } else {
                    let lockfile = value
                        .get("lockfile")
                        .and_then(Value::as_str)
                        .unwrap_or("absent");
                    if lockfile == "locked" || lockfile == "unknown" {
                        format!("lockfile {lockfile}，未识别持有者")
                    } else {
                        "空闲".to_owned()
                    }
                };
                let exists = Path::new(profile).is_dir();
                format!(
                    "{browser_label} profile：{profile}{}\n版本：{version}\n状态：{state}\nCDP：{cdp}（仅浏览器运行时）",
                    if exists { "" } else { "（未创建）" }
                )
            }
            Err(error) => format!("读取浏览器状态失败：{error:#}"),
        }
    }

    fn reconnect(&mut self) {
        self.observe();
        if self.is_fullscreen {
            self.toggle_fullscreen();
        }
        self.stop_transport();
        self.stop_vnc();
        self.frame = None;
        self.rdp_frame = None;
        self.vnc_frame = None;
        self.connected = false;
        self.error = None;
        self.pointer_bitmap = None;
        self.pointer_known = false;
        self.cursor_rect = None;
        self.release_pointer_cache();
        self.status = "正在连接子会话".to_owned();
        match self.attach_child_session() {
            Ok(()) => {}
            Err(error) => self.set_error(format!("{error:#}")),
        }
        let _ = unsafe { InvalidateRect(self.hwnd, None, false) };
    }

    fn set_codec(&mut self, codec: RdpCodec) {
        if self.args.codec == codec {
            return;
        }
        self.args.codec = codec;
        save_viewer_codec(codec);
        let detail = match codec {
            RdpCodec::Clear => "H.264 4:4:4",
            RdpCodec::Smooth => "RemoteFX",
        };
        self.settings_notice = Some(format!("RDP 回退编码已切换为 {detail}，正在重连…"));
        self.reconnect();
    }

    fn attach_child_session(&mut self) -> Result<()> {
        if let Some(id) = self.session_id.or_else(crate::childsession::child_session_id) {
            self.session_id = Some(id);
            self.ensure_cursor_pipe();
        }
        self.start_rdp()
    }

    fn ensure_cursor_pipe(&mut self) {
        let Some(session_id) = self.session_id.or_else(crate::childsession::child_session_id)
        else {
            return;
        };
        let was_unset = self.session_id.is_none();
        self.session_id = Some(session_id);
        if was_unset && self.owned_session.is_none() {
            self.owned_session = Some(session_id);
        }
        self.ensure_child_agent(session_id);
        if self.cursor_pipe_session == Some(session_id) {
            return;
        }
        match crate::cursorpipe::start(session_id, self.event_tx.clone()) {
            Ok(pipe) => {
                tracing::info!(session_id, name = pipe.name(), "cursor pipe ready");
                self.cursor_pipe = Some(pipe);
                self.cursor_pipe_session = Some(session_id);
            }
            Err(error) => tracing::warn!(?error, "cursor pipe"),
        }
        self.sync_host_state(true);
    }

    fn ensure_child_agent(&mut self, session_id: u32) {
        if self.agent_session == Some(session_id) {
            return;
        }
        self.agent_session = Some(session_id);
        self.agent_ready = false;
        let data_dir = self.data_dir();
        let events = self.event_tx.clone();
        let _ = std::thread::Builder::new()
            .name(format!("cua-agent-{session_id}"))
            .spawn(move || {
                let result = crate::childagent::ensure_agent(session_id, &data_dir)
                    .map_err(|error| format!("{error:#}"));
                let _ = events.send(RdpEvent::AgentReady(result));
            });
    }

    fn schedule_reconnect(&mut self) {
        if self.reconnect_at.is_none()
            && self.session_id.or_else(crate::childsession::child_session_id).is_some()
        {
            self.reconnect_at = Some(Instant::now() + Duration::from_secs(10));
            self.status = format!(
                "连接中断 · {} 秒后第 {}/3 次重连",
                10,
                self.reconnect_attempts + 1
            );
            let _ = unsafe { InvalidateRect(self.hwnd, None, false) };
        }
    }

    fn maybe_retry(&mut self) {
        if self.connected || self.session_busy {
            self.reconnect_at = None;
            return;
        }
        if self.session_id.or_else(crate::childsession::child_session_id).is_none() {
            return;
        }
        let Some(at) = self.reconnect_at else { return };
        if Instant::now() < at {
            return;
        }
        self.reconnect_at = None;
        if self.reconnect_attempts >= 3 {
            // The old host gave up on RDP after three attempts and fell back to
            // the child-side RFB server; keep that behavior exactly.
            if !self.vnc_fallback_tried {
                self.vnc_fallback_tried = true;
                self.status = "RDP 重连失败，切换到 VNC".to_owned();
                self.switch_view_mode(ViewMode::Vnc);
            } else if self.vnc.is_none() {
                self.status = "子会话已转为无头运行（VNC 不可用）".to_owned();
                self.set_vnc_failure_status();
            }
            return;
        }
        self.reconnect_attempts = self.reconnect_attempts.saturating_add(1);
        self.reconnect();
        if !self.connected {
            self.reconnect_at = Some(Instant::now() + Duration::from_secs(10));
        }
    }

    fn set_vnc_failure_status(&mut self) {
        self.connected = false;
        self.error = None;
        self.status = "子会话无可用画面（无头模式）".to_owned();
        let _ = unsafe { InvalidateRect(self.hwnd, None, false) };
    }

    fn stop_transport(&mut self) {
        self.desktop.stop();
        self.release_inputs();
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

    fn stop_vnc(&mut self) {
        self.vnc = None;
    }

    fn confirm(&self, message: &str) -> bool {
        let text = wide(message);
        let title = wide("cua 子会话");
        unsafe {
            MessageBoxW(
                self.settings_owner(),
                PCWSTR::from_raw(text.as_ptr()),
                PCWSTR::from_raw(title.as_ptr()),
                MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2,
            )
            .0 == IDYES.0
        }
    }

    fn start_child_session_action(&mut self) {
        if self.connected {
            self.settings_notice = Some("子会话已经连接".to_owned());
            return;
        }
        if self.session_busy {
            self.settings_notice = Some("正在处理子会话，请稍候".to_owned());
            return;
        }
        if self.args.credential().is_none() {
            self.settings_notice =
                Some("没有可用的自动登录凭据，请先设置“自动登录凭据…”".to_owned());
            return;
        }
        self.session_busy = true;
        self.error = None;
        self.status = "正在创建子会话".to_owned();
        self.stop_transport();
        self.stop_vnc();
        self.connected = false;
        self.session_id = None;
        self.owned_session = None;
        self.rdp_frame = None;
        self.vnc_frame = None;
        self.frame = None;
        // The RDP child-session transport asks TermService to create the child
        // session; WTSCreateHeadlessSession needs privileges this viewer does
        // not have and fails with access denied for a normal user.
        match self.attach_child_session() {
            Ok(()) => {
                self.status = "正在连接子会话".to_owned();
            }
            Err(error) => {
                self.session_busy = false;
                self.set_error(format!("启动子会话失败:{error:#}"));
            }
        }
        let _ = unsafe { InvalidateRect(self.hwnd, None, false) };
    }

    fn exit_viewer(&mut self) {
        if let Some(session_id) = self.session_id.or_else(crate::childsession::child_session_id) {
            if self.session_is_owned(session_id) {
                self.stop_transport();
                self.stop_vnc();
                if let Err(error) = crate::childsession::logoff_child_session(session_id) {
                    self.set_error(format!("log off failed: {error:#}"));
                }
            } else {
                self.settings_notice = Some(format!(
                    "已跳过注销：子会话 {session_id} 不是本进程创建的"
                ));
            }
        }
        self.shutdown();
        let _ = unsafe { PostMessageW(self.hwnd, WM_EXIT_VIEWER, WPARAM(0), LPARAM(0)) };
    }

    fn logoff_current_session(&mut self, exit: bool) {
        self.observe();
        let Some(session_id) = self.session_id.or_else(crate::childsession::child_session_id)
        else {
            self.settings_notice = Some("当前没有可注销的子会话".to_owned());
            return;
        };
        let owned = self.session_is_owned(session_id);
        if !owned {
            self.settings_notice = Some(format!(
                "已跳过注销：子会话 {session_id} 不是本进程创建的"
            ));
        }
        self.stop_transport();
        self.stop_vnc();
        self.connected = false;
        self.session_id = None;
        self.owned_session = None;
        self.rdp_frame = None;
        self.vnc_frame = None;
        self.frame = None;
        self.status = if owned {
            "子会话已注销".to_owned()
        } else {
            "已停止观察（子会话保留）".to_owned()
        };
        if owned {
            if let Err(error) = crate::childsession::logoff_child_session(session_id) {
                self.set_error(format!("log off failed: {error:#}"));
            }
        }
        if exit {
            self.shutdown();
            let _ = unsafe { PostMessageW(self.hwnd, WM_EXIT_VIEWER, WPARAM(0), LPARAM(0)) };
        } else {
            self.update_tray();
            let _ = unsafe { InvalidateRect(self.hwnd, None, false) };
        }
    }

    fn session_is_owned(&self, session_id: u32) -> bool {
        self.owned_session == Some(session_id) || session_state_owned(session_id)
    }

    fn restart_child_session(&mut self) {
        self.observe();
        if !self.connected {
            self.start_child_session_action();
            return;
        }
        if self.session_busy {
            return;
        }
        let Some(session_id) = self.session_id.or_else(crate::childsession::child_session_id)
        else {
            self.start_child_session_action();
            return;
        };
        if !self.session_is_owned(session_id) {
            self.settings_notice = Some(format!(
                "已跳过重新启动：子会话 {session_id} 不是本进程创建的"
            ));
            return;
        }
        if !self.confirm(
            "重新启动会先注销当前子会话，关闭其中的所有应用，然后创建一个新的子会话。\n\n确定继续？",
        ) {
            return;
        }
        self.session_busy = true;
        self.stop_transport();
        self.stop_vnc();
        self.connected = false;
        self.session_id = None;
        self.frame = None;
        self.rdp_frame = None;
        self.vnc_frame = None;
        self.status = "正在重新启动子会话".to_owned();
        let events = self.event_tx.clone();
        let _ = std::thread::Builder::new()
            .name("cua-child-restart".to_owned())
            .spawn(move || {
                let result = (|| -> Result<u32, String> {
                    crate::childsession::logoff_child_session(session_id)
                        .map_err(|error| format!("log off failed: {error:#}"))?;
                    std::thread::sleep(Duration::from_millis(800));
                    // The event handler reconnects through the RDP child
                    // transport, which creates the new child session.
                    Ok(0)
                })();
                let _ = events.send(RdpEvent::ChildStarted(result));
            });
        let _ = unsafe { InvalidateRect(self.hwnd, None, false) };
    }

    fn apply_settings_action(&mut self, action: SettingsAction) {
        match action {
            SettingsAction::OpenEdge => self.open_edge(),
            SettingsAction::RefreshEdge => self.refresh_edge_status(),
            SettingsAction::BackupEdge => self.backup_edge_profile(),
            SettingsAction::DeleteEdge => self.delete_edge_profile(),
            SettingsAction::CodecClear => self.set_codec(RdpCodec::Clear),
            SettingsAction::CodecSmooth => self.set_codec(RdpCodec::Smooth),
            SettingsAction::TakeControl => {
                if self.args.read_only {
                    self.toggle_control();
                }
            }
            SettingsAction::ReleaseControl => {
                if !self.args.read_only {
                    self.toggle_control();
                }
            }
            SettingsAction::HideToTray => {
                self.set_settings_open(false);
                self.hide_to_tray();
            }
            SettingsAction::Credentials => self.open_credentials_dialog(),
            SettingsAction::StartSession => self.start_child_session_action(),
            SettingsAction::RestartSession => self.restart_child_session(),
            SettingsAction::LogoffSession => {
                if self.connected
                    && self.confirm(
                        "注销子会话会关闭其中的所有应用（包括哔哩哔哩、文档等）。观察窗和托盘图标会保留，之后可以再启动。\n\n确定注销？",
                    )
                {
                    self.logoff_current_session(false);
                }
            }
            SettingsAction::ExitViewer => {
                if self.confirm(
                    "注销并退出观察器会关闭子会话中的所有应用，并移除托盘图标。\n\n确定继续？",
                ) {
                    self.exit_viewer();
                }
            }
            SettingsAction::Headless => {
                self.headless_auto_disable = !self.headless_auto_disable;
                write_headless_setting(self.headless_auto_disable);
                self.settings_notice = Some(format!(
                    "下次启动后自动关闭路由：{}",
                    if self.headless_auto_disable { "开" } else { "关" }
                ));
            }
            SettingsAction::CloseWindow | SettingsAction::Dismiss => {
                self.set_settings_open(false);
            }
        }
        self.repaint_settings_window();
        let _ = unsafe { InvalidateRect(self.hwnd, None, false) };
    }

    fn open_credentials_dialog(&mut self) {
        self.status = "正在等待自动登录凭据".to_owned();
        let result = crate::credential_dialog::show(self.settings_owner());
        match result {
            Ok(crate::credential_dialog::CredentialOutcome::Saved) => {
                if let Some(credential) = crate::childsession::load_saved_child_credential() {
                    self.credential_user = Some(credential.username.clone());
                    self.credential_saved = true;
                    self.settings_notice = Some(format!("自动登录凭据已更新：{}", credential.username));
                } else {
                    self.credential_saved = false;
                    self.settings_notice = Some("自动登录凭据已更新".to_owned());
                }
            }
            Ok(crate::credential_dialog::CredentialOutcome::Cleared) => {
                self.credential_saved = false;
                self.credential_user = crate::childsession::load_child_credential()
                    .map(|credential| credential.username);
                self.settings_notice = Some("已清除保存的自动登录凭据".to_owned());
            }
            Ok(crate::credential_dialog::CredentialOutcome::Cancelled) => {
                self.settings_notice = Some("凭据设置已取消".to_owned());
            }
            Err(error) => {
                self.settings_notice = Some(format!("打开凭据对话框失败：{error}"));
            }
        }
        self.status = if self.connected {
            "Connected".to_owned()
        } else {
            "未连接".to_owned()
        };
    }

    fn backup_edge_profile(&mut self) {
        let Ok(value) = crate::appfocus::edge_status() else {
            self.settings_notice = Some("读取浏览器状态失败，无法备份 profile".to_owned());
            return;
        };
        let profile = value
            .get("profile")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        if profile.is_empty() {
            self.settings_notice = Some("没有找到 CuaEdge profile".to_owned());
            return;
        }
        let source = PathBuf::from(&profile);
        if !source.is_dir() {
            self.settings_notice = Some(format!("profile 目录不存在：{profile}"));
            return;
        }
        let busy = value
            .get("browser_processes")
            .and_then(Value::as_array)
            .map(|items| !items.is_empty())
            .unwrap_or(false)
            || value
                .get("lockfile")
                .and_then(Value::as_str)
                .map(|state| state != "absent" && state != "stale")
                .unwrap_or(false);
        let message = if busy {
            "备份会复制该 profile 的 cookie 和已保存密码，仍然保存在本机同一用户目录。\n检测到浏览器仍在子会话运行，备份可能不一致。\n\n继续备份？"
        } else {
            "备份会复制该 profile 的 cookie 和已保存密码，仍然保存在本机同一用户目录。\n\n继续备份？"
        };
        if !self.confirm(message) {
            return;
        }
        let destination = source.with_file_name(format!(
            "{}-backup-{}",
            source
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("CuaEdge"),
            timestamp_suffix()
        ));
        self.status = "正在备份浏览器 profile".to_owned();
        let _ = unsafe { InvalidateRect(self.hwnd, None, false) };
        match copy_directory(&source, &destination) {
            Ok(()) => {
                self.settings_notice = Some(format!(
                    "profile 已备份到 {}",
                    destination.display()
                ));
            }
            Err(error) => self.settings_notice = Some(format!("备份 profile 失败：{error:#}")),
        }
        self.status = if self.connected {
            "Connected".to_owned()
        } else {
            "未连接".to_owned()
        };
    }

    fn delete_edge_profile(&mut self) {
        if !self.confirm(
            "删除浏览器 profile 会删除其中的 cookie 和已保存密码，无法撤销。\n子会话之后需要重新登录。\n\n确定删除？",
        ) {
            return;
        }
        let Some(cua) = crate::appfocus::find_cua_exe() else {
            self.settings_notice = Some("找不到 cua.exe，无法删除 profile".to_owned());
            return;
        };
        self.status = "正在删除浏览器 profile".to_owned();
        let _ = unsafe { InvalidateRect(self.hwnd, None, false) };
        let output = Command::new(cua)
            .args(["session", "edge", "--delete-profile", "--confirm"])
            .creation_flags(0x0800_0000)
            .output();
        match output {
            Ok(output) if output.status.success() => {
                self.settings_notice = Some("浏览器 profile 已删除".to_owned());
                self.refresh_edge_status();
            }
            Ok(output) => {
                let reason = String::from_utf8_lossy(&output.stderr);
                self.settings_notice = Some(format!(
                    "删除 profile 失败：{}",
                    reason.trim().chars().take(180).collect::<String>()
                ));
            }
            Err(error) => self.settings_notice = Some(format!("删除 profile 失败：{error}")),
        }
        self.status = if self.connected {
            "Connected".to_owned()
        } else {
            "未连接".to_owned()
        };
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
        let outer_h = source_h + self.header_height() + self.footer_height();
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
        fill(hdc, clip, rgb(0, 0, 0));
        let center_x = (content.left + content.right) / 2;
        let center_y = content.top + (content.bottom - content.top) / 2;
        let icon_size = self.s(56).max(24);
        let mark = RECT {
            left: center_x - icon_size / 2,
            top: center_y - self.s(108),
            right: center_x + icon_size / 2,
            bottom: center_y - self.s(108) + icon_size,
        };
        self.draw_app_mark(hdc, mark);
        let heading = if is_error && self.app_mode {
            "应用暂不可用"
        } else if is_error {
            "子会话暂不可用"
        } else if self.app_mode {
            "仅应用观察"
        } else {
            "本地子会话"
        };
        draw_text_centered(
            hdc,
            heading,
            RECT {
                left: content.left + self.s(40),
                top: center_y - self.s(34),
                right: content.right - self.s(40),
                bottom: center_y + self.s(8),
            },
            self.font_title,
            rgb(255, 255, 255),
        );
        draw_text_centered(
            hdc,
            message,
            RECT {
                left: content.left + self.s(60),
                top: center_y + self.s(12),
                right: content.right - self.s(60),
                bottom: center_y + self.s(58),
            },
            self.font_body,
            if is_error { rgb(255, 255, 255) } else { rgb(160, 160, 160) },
        );
        if show_progress && !is_error {
            let track_w = self.s(220).max(80);
            let track = RECT {
                left: center_x - track_w / 2,
                top: center_y + self.s(74),
                right: center_x + track_w / 2,
                bottom: center_y + self.s(77),
            };
            fill(hdc, track, rgb(24, 24, 24));
            let phase = (self.started_at.elapsed().as_millis() / 4) as i32
                % (track_w + self.s(40)).max(1);
            let segment_left = track.left + phase - self.s(28);
            let segment = RECT {
                left: segment_left.max(track.left),
                top: track.top,
                right: (segment_left + self.s(56)).min(track.right),
                bottom: track.bottom,
            };
            if segment.right > segment.left {
                fill(hdc, segment, accent());
            }
            draw_text_centered(
                hdc,
                "WINSTA CHILD TRANSPORT  ·  RDP",
                RECT {
                    left: content.left + self.s(40),
                    top: center_y + self.s(92),
                    right: content.right - self.s(40),
                    bottom: center_y + self.s(112),
                },
                self.font_tiny,
                rgb(120, 120, 120),
            );
        }
    }

    fn note_mouse_enter(&mut self) {
        if !self.mouse_inside {
            self.mouse_inside = true;
            let _ = unsafe { InvalidateRect(self.hwnd, None, false) };
        }
        if !self.tracking_leave {
            let mut track = TRACKMOUSEEVENT {
                cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: self.hwnd,
                dwHoverTime: 0,
            };
            if unsafe { TrackMouseEvent(&mut track) }.is_ok() {
                self.tracking_leave = true;
            }
        }
    }

    fn on_mouse_leave(&mut self) {
        self.pending_move = None;
        self.mouse_inside = false;
        self.mouse_local = None;
        self.tracking_leave = false;
        self.cursor_rect = None;
        let _ = unsafe { InvalidateRect(self.hwnd, None, false) };
    }

    fn on_mouse_move(&mut self, x: i32, y: i32) {
        let was_over_titlebar = self.mouse_over_titlebar();
        self.mouse_local = Some((x, y));
        if was_over_titlebar != self.mouse_over_titlebar() {
            let _ = unsafe { InvalidateRect(self.hwnd, None, false) };
        }
        if self.update_settings_drag(x, y) {
            return;
        }
        if self.settings_inline {
            let hover = self.settings_hit(x, y);
            if hover != self.settings_hover {
                self.settings_hover = hover;
                let _ = unsafe { InvalidateRect(self.hwnd, None, false) };
            }
            return;
        }
        if y < self.header_height() {
            self.pending_move = None;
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
        if self.app_mode && self.shield {
            return;
        }
        // Observation is passive: moving the local pointer over the picture
        // must never move the remote pointer. Sending MOVE here made the
        // remote cursor chase the local one over RDP and was the main source
        // of the "viewer steals the mouse and lags" feeling.
        if !self.accepts_input() {
            self.pending_move = None;
            return;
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
                // WM_MOUSEMOVE can arrive at several hundred Hz while RDP is
                // still writing the previous PDU. Keep only the newest point
                // and flush at most every 4 ms; otherwise the mpsc queue grows
                // faster than the RDP thread can drain it and every queued
                // move arrives late, which is the classic "remote cursor
                // trailing the local pointer" feel.
                self.pending_move = Some((rx, ry));
                self.flush_mouse_move(false);
            }
            if let Some(rect) = union_cursor(old, self.cursor_rect_now()) {
                let _ = unsafe { InvalidateRect(self.hwnd, Some(&rect), false) };
            }
        } else {
            self.pending_move = None;
        }
    }

    fn accepts_input(&self) -> bool {
        !self.args.read_only && !self.shield && !self.settings_visible() && !self.resizing()
            && self.frame.is_some()
            && match self.view_mode {
                ViewMode::Rdp => self.connected,
                ViewMode::Vnc => self.vnc_status.is_none() && self.vnc.is_some(),
            }
            && unsafe {
                GetForegroundWindow() == self.hwnd && GetFocus() == self.hwnd
                    && IsWindowVisible(self.hwnd).as_bool() && !IsIconic(self.hwnd).as_bool()
            }
    }

    fn on_mouse_button(&mut self, button: MouseButton, down: bool, x: i32, y: i32) {
        if !self.accepts_input() {
            if !down && self.vnc_pointer_mask() != 0 {
                self.release_inputs();
            }
            return;
        }
        let held = match button {
            MouseButton::Left => self.left_down,
            MouseButton::Right => self.right_down,
            MouseButton::Middle => self.middle_down,
        };
        // Ignore the release of a local control (including the takeover button).
        if held == down {
            return;
        }
        let Some((rx, ry)) = self.map_mouse(x, y).or_else(|| if held { self.last_mouse } else { None }) else {
            return;
        };
        let flag = match button {
            MouseButton::Left => PointerFlags::LEFT_BUTTON,
            MouseButton::Right => PointerFlags::RIGHT_BUTTON,
            MouseButton::Middle => PointerFlags::MIDDLE_BUTTON_OR_WHEEL,
        };
        // Button PDUs carry state only; the preceding MOVE has already told
        // the server where the pointer is. Real RDP clients do not set MOVE on
        // button events.
        let mut flags = flag;
        if down {
            flags |= PointerFlags::DOWN;
        }
        match button {
            MouseButton::Left => self.left_down = down,
            MouseButton::Right => self.right_down = down,
            MouseButton::Middle => self.middle_down = down,
        }
        self.last_mouse = Some((rx, ry));
        // Always publish the position as its own MOVE event first. The server
        // does not reliably take coordinates from a button PDU alone.
        self.pending_move = None;
        self.send_mouse(PointerFlags::MOVE, 0, rx, ry);
        self.send_mouse(flags, 0, rx, ry);
        self.last_move_sent = Instant::now();
        unsafe {
            if down {
                let _ = SetCapture(self.hwnd);
            } else if self.vnc_pointer_mask() == 0 && GetCapture() == self.hwnd {
                let _ = ReleaseCapture();
            }
        }
    }

    fn on_wheel(&mut self, delta: i16, x: i32, y: i32) {
        if !self.accepts_input() || delta == 0 {
            return;
        }
        let Some((rx, ry)) = self.map_mouse(x, y) else { return };
        self.pending_move = None;
        self.last_mouse = Some((rx, ry));
        self.send_mouse(PointerFlags::MOVE, 0, rx, ry);
        let mut flags = PointerFlags::VERTICAL_WHEEL;
        if delta < 0 {
            flags |= PointerFlags::WHEEL_NEGATIVE;
        }
        let units = (delta / 120) as i16;
        self.send_mouse(flags, if units == 0 { delta.signum() } else { units }, rx, ry);
    }

    fn on_key(&mut self, vk: u32, down: bool, extended_hint: bool) -> bool {
        if self.app_mode && self.shield {
            return true;
        }
        if vk == u32::from(VK_F4.0) && unsafe { GetKeyState(18) } < 0 {
            return false;
        }
        // A read-only window must never forward keystrokes into the child
        // session. Viewer shortcuts (Ctrl+Shift+…, F11, Esc) are handled in
        // WndProc before this point; everything else is swallowed.
        if !self.accepts_input() {
            return true;
        }
        if self.view_mode == ViewMode::Vnc {
            let Some(keysym) = vk_to_keysym(vk) else {
                return true;
            };
            if down {
                if !self.vnc_pressed.insert(keysym) {
                    return true;
                }
            } else if !self.vnc_pressed.remove(&keysym) {
                return true;
            }
            if let Some(vnc) = &self.vnc {
                vnc.key(keysym, down);
            }
            return true;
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
        if !down && !self.pressed_keys.remove(&pressed_key) {
            return true;
        }
        let mut flags = if down { KeyboardFlags::empty() } else { KeyboardFlags::RELEASE };
        if extended {
            flags |= KeyboardFlags::EXTENDED;
        }
        self.send_input(FastPathInputEvent::KeyboardEvent(flags, code));
        true
    }

    // Release on the original transport before enabling read-only or
    // changing modes. A queued MOVE must never outlive the input grant.
    fn release_inputs(&mut self) {
        self.pending_move = None;
        self.release_all_keys();
        let held = self.vnc_pointer_mask();
        self.left_down = false;
        self.right_down = false;
        self.middle_down = false;
        if let Some((x, y)) = self.last_mouse.take() {
            for (mask, flag) in [(1, PointerFlags::LEFT_BUTTON),
                                 (2, PointerFlags::MIDDLE_BUTTON_OR_WHEEL),
                                 (4, PointerFlags::RIGHT_BUTTON)] {
                if held & mask != 0 {
                    self.send_mouse(flag, 0, x, y);
                }
            }
        }
        if held != 0 && unsafe { GetCapture() } == self.hwnd {
            let _ = unsafe { ReleaseCapture() };
        }
    }

    fn release_all_keys(&mut self) {
        if !self.vnc_pressed.is_empty() {
            let keys: Vec<u32> = self.vnc_pressed.drain().collect();
            if let Some(vnc) = &self.vnc {
                for keysym in keys {
                    vnc.key(keysym, false);
                }
            }
        }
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
            let _ = rdp.input.send(InputCommand::Events {
                events,
                queued_at: Instant::now(),
            });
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
        let fit = self.fitted_rect(content, i32::from(frame.width()), i32::from(frame.height()));
        if x < fit.left || x >= fit.right || y < fit.top || y >= fit.bottom {
            return None;
        }
        let dst_w = (fit.right - fit.left).max(1) as f64;
        let dst_h = (fit.bottom - fit.top).max(1) as f64;
        let nx = src_x as f64 + (x - fit.left) as f64 / dst_w * src_w as f64;
        let ny = src_y as f64 + (y - fit.top) as f64 / dst_h * src_h as f64;
        // Mouse positions in MS-RDPBCGR fast-path input are physical desktop
        // pixels. Sending desktoScaleFactor-scaled coordinates moved the
        // remote pointer to only ~65% of the screen.
        let max_x = (src_x + src_w - 1).max(0).min(i32::from(frame.width().saturating_sub(1)));
        let max_y = (src_y + src_h - 1).max(0).min(i32::from(frame.height().saturating_sub(1)));
        Some((
            (nx as i32).clamp(src_x, max_x) as u16,
            (ny as i32).clamp(src_y, max_y) as u16,
        ))
    }

    fn flush_mouse_move(&mut self, force: bool) {
        if self.pending_move.is_none() {
            return;
        }
        if !self.accepts_input() {
            self.pending_move = None;
            return;
        }
        if self.view_mode == ViewMode::Vnc {
            if let Some((x, y)) = self.pending_move.take() {
                if let Some(vnc) = &self.vnc {
                    let mask = self.vnc_pointer_mask();
                    vnc.pointer(mask, x, y);
                }
                self.last_move_sent = Instant::now();
            }
            return;
        }
        if !force && self.last_move_sent.elapsed() < Duration::from_millis(2) {
            return;
        }
        let Some((x, y)) = self.pending_move.take() else {
            return;
        };
        self.send_mouse(PointerFlags::MOVE, 0, x, y);
        self.last_move_sent = Instant::now();
    }

    fn send_mouse(&self, flags: PointerFlags, wheel: i16, x: u16, y: u16) {
        if self.view_mode == ViewMode::Vnc {
            let Some(vnc) = &self.vnc else { return };
            let mask = self.vnc_pointer_mask();
            if flags.contains(PointerFlags::VERTICAL_WHEEL) {
                let button = if wheel < 0 { 16 } else { 8 };
                vnc.pointer(mask | button, x, y);
                vnc.pointer(mask, x, y);
            } else {
                vnc.pointer(mask, x, y);
            }
            return;
        }
        self.send_input(FastPathInputEvent::MouseEvent(MousePdu {
            flags,
            number_of_wheel_rotation_units: wheel,
            x_position: x,
            y_position: y,
        }));
    }

    fn vnc_pointer_mask(&self) -> u8 {
        u8::from(self.left_down)
            | (u8::from(self.middle_down) << 1)
            | (u8::from(self.right_down) << 2)
    }

    fn send_input(&self, event: FastPathInputEvent) {
        if self.args.read_only {
            return;
        }
        if let Some(rdp) = &self.rdp {
            let _ = rdp.input.send(InputCommand::Events {
                events: vec![event],
                queued_at: Instant::now(),
            });
        }
    }

    #[allow(dead_code)]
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

    #[allow(dead_code)]
    fn draw_pointer(
        &mut self,
        hdc: HDC,
        dst: RECT,
        src_x: i32,
        src_y: i32,
        src_w: u16,
        src_h: u16,
        source_w: u16,
        source_h: u16,
        clip: RECT,
    ) -> bool {
        // Observation uses the local Windows pointer. Drawing the delayed
        // remote pointer on top of it produces two cursors and makes the
        // window feel as if it has grabbed the mouse.
        if !self.mouse_inside || self.mouse_over_titlebar() || self.settings_inline {
            self.cursor_rect = None;
            return false;
        }
        if self.args.read_only {
            self.cursor_rect = None;
            return false;
        }
        if !self.pointer_visible || self.app_mode && self.app_focus.is_none() {
            self.cursor_rect = None;
            return false;
        }
        let pointer_x = i32::from(self.pointer_x);
        let pointer_y = i32::from(self.pointer_y);
        if pointer_x < src_x
            || pointer_y < src_y
            || pointer_x >= src_x + i32::from(src_w)
            || pointer_y >= src_y + i32::from(src_h)
        {
            self.cursor_rect = None;
            return false;
        }

        let scale_x = (dst.right - dst.left) as f32 / f32::from(source_w.max(1));
        let scale_y = (dst.bottom - dst.top) as f32 / f32::from(source_h.max(1));
        let local_x = (pointer_x - src_x) as f32;
        let local_y = (pointer_y - src_y) as f32;
        let scale = scale_x.min(scale_y);
        let pointer = self.pointer_bitmap.clone();
        // A hidden remote cursor can still publish a fully transparent
        // bitmap. Treat it as absent so the local fallback below is used
        // instead of painting nothing over the control surface.
        if pointer
            .as_ref()
            .is_none_or(|pointer| pointer.bitmap_data.chunks_exact(4).all(|px| px[3] == 0))
        {
            self.cursor_rect = None;
            return false;
        }

        let (x, y, width, height) = if let Some(pointer) = pointer.as_ref() {
            if !self.ensure_pointer_cache(hdc, pointer) {
                return false;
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
            return false;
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
        true
    }

    fn draw_agent_cursor(
        &self,
        hdc: HDC,
        dst: RECT,
        frame: &Frame,
        src_x: i32,
        src_y: i32,
        clip: RECT,
    ) {
        if !self.mouse_inside || self.mouse_over_titlebar() {
            return;
        }
        let Some((x, y)) = self.agent_cursor else { return };
        if self
            .agent_cursor_last_at
            .map(|at| at.elapsed() >= Duration::from_millis(8_000))
            .unwrap_or(true)
        {
            return;
        }
        if x < src_x
            || y < src_y
            || x >= src_x + i32::from(frame.width())
            || y >= src_y + i32::from(frame.height())
        {
            return;
        }
        let scale_x = (dst.right - dst.left) as f32 / f32::from(frame.width().max(1));
        let scale_y = (dst.bottom - dst.top) as f32 / f32::from(frame.height().max(1));
        let cx = dst.left + ((x - src_x) as f32 * scale_x).round() as i32;
        let cy = dst.top + ((y - src_y) as f32 * scale_y).round() as i32;
        let radius = self.s(11).max(6);
        let click = self
            .agent_cursor_click_at
            .map(|at| at.elapsed() < Duration::from_millis(480))
            .unwrap_or(false);
        let pulse = if click { self.s(8).max(4) } else { 0 };
        let ring = RECT {
            left: cx - radius - pulse,
            top: cy - radius - pulse,
            right: cx + radius + pulse,
            bottom: cy + radius + pulse,
        };
        if !intersects(ring, clip) {
            return;
        }
        unsafe {
            let saved = SaveDC(hdc);
            let _ = IntersectClipRect(hdc, clip.left, clip.top, clip.right, clip.bottom);
            let brush = CreateSolidBrush(rgb(0, 0, 0));
            let old_brush = SelectObject(hdc, HGDIOBJ(brush.0));
            let pen = CreatePen(PS_SOLID, self.s(2).max(1), accent());
            let old_pen = SelectObject(hdc, HGDIOBJ(pen.0));
            let _ = Ellipse(
                hdc,
                ring.left,
                ring.top,
                ring.right,
                ring.bottom,
            );
            let _ = SelectObject(hdc, old_pen);
            let _ = SelectObject(hdc, old_brush);
            let _ = DeleteObject(HGDIOBJ(pen.0));
            let _ = DeleteObject(HGDIOBJ(brush.0));
            fill(
                hdc,
                RECT {
                    left: cx - self.s(2).max(1),
                    top: cy - self.s(8).max(3),
                    right: cx + self.s(2).max(1),
                    bottom: cy + self.s(8).max(3),
                },
                rgb(255, 255, 255),
            );
            fill(
                hdc,
                RECT {
                    left: cx - self.s(8).max(3),
                    top: cy - self.s(2).max(1),
                    right: cx + self.s(8).max(3),
                    bottom: cy + self.s(2).max(1),
                },
                rgb(255, 255, 255),
            );
            if saved != 0 {
                let _ = RestoreDC(hdc, saved);
            }
        }
    }
}

impl Drop for ViewerApp {
    fn drop(&mut self) {
        self.shutdown();
        self.release_backbuffer();
        self.release_pointer_cache();
        unsafe {
            for font in [self.font_title, self.font_body, self.font_small, self.font_menu, self.font_tiny, self.font_icon] {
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
            for font in [self.font_title, self.font_body, self.font_small, self.font_menu, self.font_tiny, self.font_icon] {
                if !font.0.is_null() {
                    let _ = DeleteObject(HGDIOBJ(font.0));
                }
            }
            let scale = self.ui_scale.max(1.0);
            self.font_title = make_font_named(
                (15.0 * scale).round().max(12.0) as i32,
                FW_SEMIBOLD.0,
                "Segoe UI Variable Display",
            );
            self.font_body = make_font_named(
                (13.5 * scale).round().max(11.0) as i32,
                FW_NORMAL.0,
                "Microsoft YaHei UI",
            );
            self.font_small = make_font_named(
                (12.0 * scale).round().max(10.0) as i32,
                FW_SEMIBOLD.0,
                "Microsoft YaHei UI",
            );
            self.font_menu = make_font_named(
                (13.5 * scale * TRAY_MENU_SCALE).round().max(10.0) as i32,
                FW_NORMAL.0,
                "Microsoft YaHei UI",
            );
            self.font_tiny = make_font_named(
                (10.5 * scale).round().max(9.0) as i32,
                FW_NORMAL.0,
                "Microsoft YaHei UI",
            );
            // Windows 11 caption glyphs. Keeping a dedicated icon font means
            // the caption stays crisp at every DPI instead of reusing a 15px
            // text font for "—", "□", "×".
            self.font_icon = make_font_named(
                (10.0 * scale).round().max(8.0) as i32,
                FW_NORMAL.0,
                "Segoe Fluent Icons",
            );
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
                // Use the monitor DPI when available; WM_CREATE can run before
                // the HWND is associated with a monitor, so fall back to the
                // system DPI rather than defaulting to 96 and painting at 100%.
                let dpi = GetDpiForWindow(hwnd);
                app.dpi = if dpi > 0 { dpi } else { GetDpiForSystem() }.max(96);
                app.ui_scale = (app.dpi as f32 / 96.0).clamp(1.0, 2.5);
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
        0x0318 => {
            // WM_PRINTCLIENT: render the current UI into the caller's DC. This
            // keeps PrintWindow/DWM captures correct when the viewer is occluded.
            if let Some(app) = app {
                let hdc = HDC(wparam.0 as *mut c_void);
                let mut client = RECT::default();
                let _ = GetClientRect(hwnd, &mut client);
                let damage = RECT {
                    left: 0,
                    top: 0,
                    right: client.right.max(1),
                    bottom: client.bottom.max(1),
                };
                app.paint_to(hdc, damage);
            }
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_MOUSEACTIVATE => {
            let mode = if app.is_some_and(|a| a.args.read_only) { MA_NOACTIVATE } else { MA_ACTIVATE };
            LRESULT(mode as isize)
        }
        WM_NCCALCSIZE => {
            if wparam.0 != 0 {
                LRESULT(0)
            } else {
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
        }
        WM_SETCURSOR => {
            // The borderless popup has custom sizing grips on all eight sides.
            let cursor = match (lparam.0 & 0xffff) as u32 {
                HTLEFT | HTRIGHT => IDC_SIZEWE,
                HTTOP | HTBOTTOM => IDC_SIZENS,
                HTTOPLEFT | HTBOTTOMRIGHT => IDC_SIZENWSE,
                HTTOPRIGHT | HTBOTTOMLEFT => IDC_SIZENESW,
                _ => return DefWindowProcW(hwnd, msg, wparam, lparam),
            };
            let _ = SetCursor(LoadCursorW(None, cursor).unwrap_or_default());
            LRESULT(1)
        }
        WM_NCLBUTTONDOWN => {
            if let Some(app) = app {
                let hit = wparam.0 as u32;
                if matches!(
                    hit,
                    HTLEFT | HTRIGHT | HTTOP | HTBOTTOM | HTTOPLEFT | HTTOPRIGHT
                        | HTBOTTOMLEFT | HTBOTTOMRIGHT
                ) {
                    app.begin_resize(hit);
                    return LRESULT(0);
                }
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_NCHITTEST => {
            if let Some(app) = app {
                if app.is_fullscreen || app.settings_inline || IsZoomed(hwnd).as_bool() {
                    return LRESULT(HTCLIENT as isize);
                }
                let x = (lparam.0 & 0xffff) as i16 as i32;
                let y = ((lparam.0 >> 16) & 0xffff) as i16 as i32;
                let mut point = POINT { x, y };
                let _ = ScreenToClient(hwnd, &mut point);
                // The floating PiP caption has its own HWND, leaving the
                // whole picture perimeter available for resizing.
                if app.caption_hit(point.x, point.y).is_some() {
                    return LRESULT(HTCLIENT as isize);
                }
                let mut client = RECT::default();
                let _ = GetClientRect(hwnd, &mut client);
                let edge = app.s(8).max(4);
                let left = point.x < edge;
                let right = point.x >= client.right - edge;
                let top = point.y < edge;
                let bottom = point.y >= client.bottom - edge;
                let hit = match (top, bottom, left, right) {
                    (true, _, true, _) => HTTOPLEFT,
                    (true, _, _, true) => HTTOPRIGHT,
                    (_, true, true, _) => HTBOTTOMLEFT,
                    (_, true, _, true) => HTBOTTOMRIGHT,
                    (true, _, false, false) => HTTOP,
                    (_, true, false, false) => HTBOTTOM,
                    (false, false, true, _) => HTLEFT,
                    (false, false, _, true) => HTRIGHT,
                    _ => HTCLIENT,
                };
                return LRESULT(hit as isize);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_SIZE => {
            if let Some(app) = app {
                let maximized = IsZoomed(hwnd).as_bool();
                if IsIconic(hwnd).as_bool() || (app.was_maximized && !maximized && !app.is_fullscreen) {
                    app.observe();
                }
                if (maximized && !app.settings_window.is_invalid())
                    || (app.was_maximized && !maximized && app.settings_inline)
                {
                    app.set_settings_open(false);
                }
                app.was_maximized = maximized;
                app.update_scale();
                app.apply_topmost();
                app.position_pip_bar();
            }
            let _ = InvalidateRect(hwnd, None, false);
            LRESULT(0)
        }
        WM_MOVE => {
            if let Some(app) = app {
                app.position_pip_bar();
            }
            LRESULT(0)
        }
        WM_SIZING => {
            if let Some(app) = app {
                app.apply_sizing_rule(wparam.0 as u32, lparam);
            }
            LRESULT(1)
        }
        WM_EXITSIZEMOVE => {
            if let Some(app) = app {
                app.save_bounds();
                app.apply_topmost();
            }
            LRESULT(0)
        }
        WM_TIMER => {
            if let Some(app) = app {
                app.track_drag();
                app.check_pip_hover();
                app.on_timer();
            }
            LRESULT(0)
        }
        WM_APP_FRAME => {
            if let Some(app) = app {
                app.on_timer();
            }
            LRESULT(0)
        }
        WM_NCMOUSEMOVE => {
            if let Some(app) = app {
                app.show_pip_bar();
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_MOUSEMOVE => {
            if let Some(app) = app {
                if app.resizing() {
                    app.update_resize();
                    return LRESULT(0);
                }
                let x = lparam.0 as i16 as i32;
                let y = (lparam.0 >> 16) as i16 as i32;
                app.note_mouse_enter();
                app.show_pip_bar();
                app.on_mouse_move(x, y);
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            if let Some(app) = app {
                app.on_mouse_leave();
            }
            LRESULT(0)
        }
        WM_LBUTTONDBLCLK => {
            if let Some(app) = app {
                let x = lparam.0 as i16 as i32;
                let y = (lparam.0 >> 16) as i16 as i32;
                let on_header = !app.is_fullscreen
                    && y >= 0
                    && y < app.header_height()
                    && !app.settings_inline;
                if on_header || app.is_pip() {
                    if app.hit_header(x, y).is_none() {
                        app.perform_header_action(HeaderAction::Maximize);
                    }
                    return LRESULT(0);
                }
                if !app.is_fullscreen
                    && app.args.read_only
                    && !app.settings_inline
                    && !app.app_mode
                    && app
                        .content_rect()
                        .map(|content| {
                            x >= content.left
                                && x < content.right
                                && y >= content.top
                                && y < content.bottom
                        })
                        .unwrap_or(false)
                {
                    app.perform_header_action(HeaderAction::Maximize);
                    return LRESULT(0);
                }
                // The second press of a remote double-click arrives as
                // WM_LBUTTONDBLCLK, not WM_LBUTTONDOWN. Forward it or the
                // child session only ever sees a single click.
                if !app.settings_inline {
                    app.on_mouse_button(MouseButton::Left, true, x, y);
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN | WM_LBUTTONUP | WM_RBUTTONDOWN | WM_RBUTTONUP | WM_MBUTTONDOWN
        | WM_MBUTTONUP => {
            if let Some(app) = app {
                if msg == WM_LBUTTONUP && app.resizing() {
                    app.finish_resize(Some((hwnd, lparam)));
                    return LRESULT(0);
                }
                if msg == WM_LBUTTONUP && app.end_settings_drag() {
                    return LRESULT(0);
                }
                let x = lparam.0 as i16 as i32;
                let y = (lparam.0 >> 16) as i16 as i32;
                let button = match msg {
                    WM_LBUTTONDOWN | WM_LBUTTONUP => MouseButton::Left,
                    WM_RBUTTONDOWN | WM_RBUTTONUP => MouseButton::Right,
                    _ => MouseButton::Middle,
                };
                let down = matches!(msg, WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN);
                if down && matches!(button, MouseButton::Left) {
                    if app.is_pip() {
                        // The entire passive picture, including black bars and
                        // the app-only shield, is a local drag target.
                        app.begin_resize(HTCAPTION);
                        return LRESULT(0);
                    }
                    if let Some(action) = app.hit_header(x, y) {
                        app.perform_header_action(action);
                        return LRESULT(0);
                    }
                    if app.settings_inline {
                        if let Some(action) = app.settings_hit(x, y) {
                            app.apply_settings_action(action);
                        } else if let Some(content) = app.content_rect() {
                            let panel = app.current_settings_panel(content);
                            let inside = x >= panel.left
                                && x < panel.right
                                && y >= panel.top
                                && y < panel.bottom;
                            if !inside {
                                app.apply_settings_action(SettingsAction::Dismiss);
                            } else {
                                app.begin_settings_drag(x, y, panel);
                            }
                        }
                        return LRESULT(0);
                    }
                    if app.app_mode && app.shield {
                        let pill_hit = app
                            .shield_pill_rect()
                            .map(|pill| x >= pill.left && x < pill.right && y >= pill.top && y < pill.bottom)
                            .unwrap_or(false);
                        if pill_hit {
                            app.disarm_shield();
                            return LRESULT(0);
                        }
                        if let Some(content) = app.content_rect() {
                            if x >= content.left && x < content.right && y >= content.top && y < content.bottom {
                                return LRESULT(0);
                            }
                        }
                    }
                    if !app.is_fullscreen && y < app.header_height() {
                        app.begin_resize(HTCAPTION);
                        return LRESULT(0);
                    }
                }
                app.on_mouse_button(button, down, x, y);
            }
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            if let Some(app) = app {
                let delta = ((wparam.0 >> 16) & 0xffff) as i16;
                let mut pt = POINT { x: lparam.0 as i16 as i32, y: (lparam.0 >> 16) as i16 as i32 };
                if ScreenToClient(hwnd, &mut pt).as_bool() {
                    app.on_wheel(delta, pt.x, pt.y);
                }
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
                        if app.settings_visible() {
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
        WM_KILLFOCUS => {
            if let Some(app) = app {
                app.observe();
            }
            LRESULT(0)
        }
        WM_DPICHANGED => {
            if let Some(app) = app {
                app.dpi = (wparam.0 & 0xffff) as u32;
                app.update_scale();
                let rect = lparam.0 as *const RECT;
                if !rect.is_null() {
                    let r = *rect;
                    let _ = SetWindowPos(
                        hwnd,
                        None,
                        r.left,
                        r.top,
                        r.right - r.left,
                        r.bottom - r.top,
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
                let _ = InvalidateRect(hwnd, None, false);
            }
            LRESULT(0)
        }
        WM_GETMINMAXINFO => {
            let info = lparam.0 as *mut MINMAXINFO;
            if !info.is_null() {
                let scale = app.map(|a| a.ui_scale).unwrap_or(1.0);
                let s = |v: i32| ((v as f32) * scale).round() as i32;
                (*info).ptMinTrackSize.x = s(MIN_CLIENT_W).max(320);
                (*info).ptMinTrackSize.y = s(MIN_CLIENT_H).max(220);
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
                (*info).ptMaxPosition = POINT {
                    x: work.left - monitor_info.rcMonitor.left,
                    y: work.top - monitor_info.rcMonitor.top,
                };
                (*info).ptMaxSize = POINT {
                    x: work.right - work.left,
                    y: work.bottom - work.top,
                };
            }
            LRESULT(0)
        }
        WM_SYSCOMMAND => {
            // Keep the normal shell minimize behavior now that the viewer has
            // a taskbar button. Closing (WM_CLOSE) still parks in the tray.
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_CAPTURECHANGED => {
            if let Some(app) = app {
                if app.vnc_pointer_mask() != 0 {
                    app.release_inputs();
                }
                if app.resizing() {
                    app.cancel_resize();
                }
                app.settings_drag = None;
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            if let Some(app) = app {
                // The tray icon is the session's presence indicator; closing
                // the window only hides it, exactly like the legacy host.
                if app.tray_added {
                    app.hide_to_tray();
                    return LRESULT(0);
                }
                app.shutdown();
            }
            let _ = unsafe { DestroyWindow(hwnd) };
            LRESULT(0)
        }
        WM_MEASUREITEM => {
            let measure = lparam.0 as *mut MenuMeasureItem;
            if !measure.is_null() {
                unsafe {
                    let scale = app.map(|app| app.ui_scale).unwrap_or(1.0);
                    // Owner-drawn rows use the same scaled fonts as the rest
                    // of the UI. A fixed 320px row clipped the long headless
                    // label at 150% DPI and made the tray menu look broken.
                    (*measure).item_width =
                        (460.0 * scale * TRAY_MENU_SCALE).round() as u32;
                    (*measure).item_height = if (*measure).item_id == 0 {
                        (11.0 * scale * TRAY_MENU_SCALE).round() as u32
                    } else {
                        (30.0 * scale * TRAY_MENU_SCALE).round() as u32
                    };
                }
            }
            LRESULT(1)
        }
        WM_DRAWITEM => {
            if let Some(app) = app {
                app.draw_tray_menu_item(lparam);
            }
            LRESULT(1)
        }
        WM_TRAY_REFRESH => {
            if let Some(app) = app {
                app.refresh_tray_icon();
            }
            LRESULT(0)
        }
        WM_TRAY => {
            if let Some(app) = app {
                let event = (lparam.0 as u32) & 0xffff;
                match event {
                    0x0203 => app.show_viewer_shielded(), // WM_LBUTTONDBLCLK
                    0x0205 | 0x007b => app.show_tray_menu(), // WM_RBUTTONUP / WM_CONTEXTMENU
                    _ => {}
                }
            }
            LRESULT(0)
        }
        WM_EXIT_VIEWER => {
            let _ = DestroyWindow(hwnd);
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

fn viewer_codec_path() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("cua")
        .join("viewer-codec.json")
}

fn load_viewer_codec() -> Option<RdpCodec> {
    let raw = std::fs::read_to_string(viewer_codec_path()).ok()?;
    let value: Value = serde_json::from_str(&raw).ok()?;
    if value.get("schema").and_then(Value::as_str) != Some("cua-viewer-codec") {
        return None;
    }
    value
        .get("codec")
        .and_then(Value::as_str)
        .and_then(RdpCodec::parse)
}

fn save_viewer_codec(codec: RdpCodec) {
    let path = viewer_codec_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let value = serde_json::json!({
        "schema": "cua-viewer-codec",
        "codec": codec.as_str(),
    });
    if let Ok(text) = serde_json::to_string_pretty(&value) {
        let _ = std::fs::write(path, text);
    }
}

fn viewer_geometry_path() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("cua")
        .join("viewer-v2.json")
}

fn load_viewer_geometry() -> Option<(i32, i32, i32, i32)> {
    let raw = std::fs::read_to_string(viewer_geometry_path()).ok()?;
    let value: Value = serde_json::from_str(&raw).ok()?;
    if value.get("schema").and_then(Value::as_str) != Some("cua-viewer-v2") {
        return None;
    }
    let x = value.get("x")?.as_i64()? as i32;
    let y = value.get("y")?.as_i64()? as i32;
    let width = value.get("width")?.as_i64()? as i32;
    let height = value.get("height")?.as_i64()? as i32;
    if width < MIN_CLIENT_W || height < MIN_CLIENT_H {
        return None;
    }
    Some((x, y, width, height))
}

fn save_viewer_geometry(hwnd: HWND) {
    let mut outer = RECT::default();
    let mut client = RECT::default();
    unsafe {
        if GetWindowRect(hwnd, &mut outer).is_err() || GetClientRect(hwnd, &mut client).is_err() {
            return;
        }
    }
    let width = client.right.max(1);
    let height = client.bottom.max(1);
    let path = viewer_geometry_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let value = serde_json::json!({
        "schema": "cua-viewer-v2",
        "x": outer.left,
        "y": outer.top,
        "width": width,
        "height": height,
    });
    if let Ok(text) = serde_json::to_string_pretty(&value) {
        let _ = std::fs::write(path, text);
    }
}

fn session_host_exe() -> Option<PathBuf> {
    let sibling = std::env::current_exe()
        .ok()
        .and_then(|path| path.parent().map(PathBuf::from))?;
    let host = sibling.join("cua-session-host.exe");
    host.is_file().then_some(host)
}

fn session_state_owned(session_id: u32) -> bool {
    let path = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("cua")
        .join("session.json");
    let Ok(raw) = std::fs::read_to_string(path) else {
        return false;
    };
    let Ok(value) = serde_json::from_str::<Value>(&raw) else {
        return false;
    };
    value.get("child_owned").and_then(Value::as_bool).unwrap_or(false)
        && value
            .get("child_session_id")
            .and_then(Value::as_u64)
            .map(|id| id == u64::from(session_id))
            .unwrap_or(false)
}

fn read_headless_setting() -> bool {
    let output = Command::new("reg")
        .args([
            "query",
            r"HKCU\Software\cua\Vnc",
            "/v",
            "HeadlessAutoDisable",
        ])
        .creation_flags(0x0800_0000)
        .output();
    output
        .map(|output| String::from_utf8_lossy(&output.stdout).contains("0x1"))
        .unwrap_or(false)
}

fn write_headless_setting(enabled: bool) {
    let _ = Command::new("reg")
        .args([
            "add",
            r"HKCU\Software\cua\Vnc",
            "/v",
            "HeadlessAutoDisable",
            "/t",
            "REG_DWORD",
            "/d",
            if enabled { "1" } else { "0" },
            "/f",
        ])
        .creation_flags(0x0800_0000)
        .status();
}

#[repr(C)]
struct LocalTime {
    year: u16,
    month: u16,
    day_of_week: u16,
    day: u16,
    hour: u16,
    minute: u16,
    second: u16,
    milliseconds: u16,
}

#[link(name = "kernel32")]
extern "system" {
    fn GetLocalTime(system_time: *mut LocalTime);
}

fn timestamp_suffix() -> String {
    let mut now = LocalTime {
        year: 0,
        month: 0,
        day_of_week: 0,
        day: 0,
        hour: 0,
        minute: 0,
        second: 0,
        milliseconds: 0,
    };
    unsafe { GetLocalTime(&mut now) };
    format!(
        "{:04}{:02}{:02}-{:02}{:02}{:02}",
        now.year, now.month, now.day, now.hour, now.minute, now.second
    )
}

fn copy_directory(source: &Path, destination: &Path) -> Result<()> {
    std::fs::create_dir_all(destination)
        .with_context(|| format!("create {}", destination.display()))?;
    for entry in std::fs::read_dir(source)
        .with_context(|| format!("read {}", source.display()))?
    {
        let entry = entry?;
        let file_type = entry.file_type()?;
        let name = entry.file_name();
        let from = entry.path();
        let to = destination.join(&name);
        if file_type.is_dir() {
            copy_directory(&from, &to)?;
        } else if file_type.is_file() {
            std::fs::copy(&from, &to)
                .with_context(|| format!("copy {}", from.display()))?;
        }
    }
    Ok(())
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
        let caption = rgb(0, 0, 0);
        let text = rgb(255, 255, 255);
        // The custom chrome is already square-edged, so let DWM round only
        // the outer Win11 frame and keep the client surface pure black.
        let border: u32 = 0xFFFF_FFFE;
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

fn caption_buttons(width: i32, header: i32, scale: f32, maximized: bool) -> Vec<(HeaderAction, RECT, &'static str)> {
    let s = |v: i32| ((v as f32) * scale).round() as i32;
    // Native Windows 11 metrics: 46 DIP per caption button, 32 DIP tall.
    // The hit rectangle is flush with the top-right corner: at 150% DPI the
    // close target is 69×48 px, so the user can slam the pointer into the
    // corner without pixel-hunting (Fitts' law).
    let button = s(46).max(30);
    let start = width - button * 3;
    let top = 0;
    let bottom = header;
    [
        (HeaderAction::Minimize, "\u{E921}"),
        (
            HeaderAction::Maximize,
            if maximized { "\u{E923}" } else { "\u{E922}" },
        ),
        (HeaderAction::Close, "\u{E8BB}"),
    ]
    .into_iter()
    .enumerate()
    .map(|(index, (action, glyph))| {
        let left = start + index as i32 * button;
        (
            action,
            RECT { left, top, right: left + button, bottom },
            glyph,
        )
    })
    .collect()
}

fn header_buttons(
    width: i32,
    header: i32,
    read_only: bool,
    _app_mode: bool,
    scale: f32,
    _hover: Option<HeaderAction>,
    compact: bool,
) -> Vec<(HeaderAction, RECT, &'static str)> {
    let s = |v: i32| ((v as f32) * scale).round() as i32;
    let gap = s(6).max(3);
    let height = s(30).max(20).min(header - s(4).max(2));
    let top = (header - height) / 2;
    let takeover = (
        if read_only {
            HeaderAction::TakeControl
        } else {
            HeaderAction::ReleaseControl
        },
        if width < s(480) {
            if read_only { "接管" } else { "释放" }
        } else if read_only { "接管控制" } else { "释放控制" },
        if width < s(480) { s(56) } else { s(104) },
    );
    let items: Vec<(HeaderAction, &'static str, i32)> = if compact {
        vec![takeover, (HeaderAction::Settings, "设置", s(46))]
    } else {
        vec![
            takeover,
            (HeaderAction::Settings, "设置", s(64)),
            (HeaderAction::Edge, "浏览器", s(74)),
            (HeaderAction::Mode, "观察模式", s(92)),
        ]
    };
    let total: i32 = items.iter().map(|item| item.2).sum::<i32>()
        + gap * (items.len() as i32 - 1).max(0);
    // Eight DIP breathing room between the command cluster and the native
    // caption target, so the close target owns the entire corner.
    let caption = s(CAPTION_W);
    let mut left = width - s(8) - caption - total;
    let mut result = Vec::with_capacity(items.len());
    for (action, label, item_width) in items {
        result.push((
            action,
            RECT {
                left,
                top,
                right: left + item_width,
                bottom: top + height,
            },
            label,
        ));
        left += item_width + gap;
    }
    result
}

/// `FileVersionInfo.FileVersion` equivalent for the browser summary.
fn file_version(path: &Path) -> Option<String> {
    use windows::Win32::Storage::FileSystem::{
        GetFileVersionInfoW, GetFileVersionInfoSizeW, VerQueryValueW,
    };
    let Some(text) = path.to_str() else { return None };
    let name = wide(text);
    unsafe {
        let size = GetFileVersionInfoSizeW(PCWSTR::from_raw(name.as_ptr()), None);
        if size == 0 {
            return None;
        }
        let mut data = vec![0u8; size as usize];
        GetFileVersionInfoW(
            PCWSTR::from_raw(name.as_ptr()),
            0,
            size,
            data.as_mut_ptr() as *mut c_void,
        )
        .ok()?;
        let mut block: *mut c_void = ptr::null_mut();
        let mut length = 0u32;
        if !VerQueryValueW(
            data.as_ptr() as *const c_void,
            w!("\\"),
            &mut block,
            &mut length,
        )
        .as_bool()
            || block.is_null()
            || length < 16
        {
            return None;
        }
        let ms = ptr::read_unaligned((block as *const u8).add(8) as *const u32);
        let ls = ptr::read_unaligned((block as *const u8).add(12) as *const u32);
        Some(format!(
            "{}.{}.{}.{}",
            ms >> 16,
            ms & 0xffff,
            ls >> 16,
            ls & 0xffff
        ))
    }
}

fn text_width(font: HFONT, text: &str) -> i32 {
    if font.0.is_null() {
        return 0;
    }
    unsafe {
        let dc = CreateCompatibleDC(None);
        if dc.0.is_null() {
            return 0;
        }
        let old = SelectObject(dc, HGDIOBJ(font.0));
        let mut wide: Vec<u16> = text.encode_utf16().collect();
        let mut size = SIZE::default();
        let _ = GetTextExtentPoint32W(dc, &mut wide, &mut size);
        let _ = SelectObject(dc, old);
        let _ = DeleteDC(dc);
        size.cx
    }
}

fn fill_round_rect(hdc: HDC, rect: RECT, radius: i32, fill_color: COLORREF, border_color: Option<COLORREF>) {
    unsafe {
        let region = CreateRoundRectRgn(
            rect.left,
            rect.top,
            rect.right + 1,
            rect.bottom + 1,
            radius.max(1),
            radius.max(1),
        );
        if region.0.is_null() {
            return;
        }
        let brush = CreateSolidBrush(fill_color);
        let _ = FillRgn(hdc, region, brush);
        if let Some(color) = border_color {
            let border = CreateSolidBrush(color);
            let _ = FrameRgn(hdc, region, border, 1, 1);
            let _ = DeleteObject(HGDIOBJ(border.0));
        }
        let _ = DeleteObject(HGDIOBJ(brush.0));
        let _ = DeleteObject(HGDIOBJ(region.0));
    }
}

fn draw_status_pill(hdc: HDC, rect: RECT, text: &str, dot_color: COLORREF, font: HFONT, radius: i32) {
    fill_round_rect(
        hdc,
        rect,
        radius,
        rgb(10, 10, 10),
        Some(rgb(48, 48, 48)),
    );
    let dot = radius * 2 + 2;
    let dot_rect = RECT {
        left: rect.left + radius + 3,
        top: (rect.top + rect.bottom - dot) / 2,
        right: rect.left + radius + 3 + dot,
        bottom: (rect.top + rect.bottom + dot) / 2,
    };
    fill_round_rect(hdc, dot_rect, dot / 2, dot_color, None);
    draw_text(
        hdc,
        text,
        RECT {
            left: dot_rect.right + radius + 2,
            top: rect.top,
            right: rect.right - radius,
            bottom: rect.bottom,
        },
        font,
        rgb(255, 255, 255),
    );
}

fn draw_fluent_button(
    hdc: HDC,
    rect: RECT,
    label: &str,
    font: HFONT,
    accent: bool,
    hovered: bool,
    danger: bool,
    radius: i32,
) {
    let (fill_color, border, text_color) = if accent {
        if hovered {
            (rgb(230, 230, 230), rgb(230, 230, 230), rgb(0, 0, 0))
        } else {
            (rgb(255, 255, 255), rgb(255, 255, 255), rgb(0, 0, 0))
        }
    } else if hovered {
        (rgb(30, 30, 30), rgb(90, 90, 90), rgb(255, 255, 255))
    } else if danger {
        (rgb(12, 12, 12), rgb(90, 90, 90), rgb(255, 255, 255))
    } else {
        (rgb(12, 12, 12), rgb(48, 48, 48), rgb(240, 240, 240))
    };
    fill_round_rect(hdc, rect, radius, fill_color, Some(border));
    draw_text_single_centered(hdc, label, rect, font, text_color);
}

fn draw_caption_button(
    hdc: HDC,
    rect: RECT,
    glyph: &str,
    font: HFONT,
    hovered: bool,
    close: bool,
) {
    // Square, edge-to-edge caption targets with a neutral hover. Close is
    // inverted (white surface, black glyph) instead of the usual red so the
    // whole chrome stays strictly black/white.
    if hovered {
        fill(
            hdc,
            rect,
            if close { rgb(255, 255, 255) } else { rgb(28, 28, 28) },
        );
    }
    draw_text_single_centered(
        hdc,
        glyph,
        rect,
        font,
        if hovered && close {
            rgb(0, 0, 0)
        } else {
            rgb(235, 235, 235)
        },
    );
}

const SETTINGS_W: i32 = 680;
const SETTINGS_H: i32 = 515;

fn settings_panel(content: RECT, scale: f32) -> RECT {
    let s = |v: i32| ((v as f32) * scale).round().max(1.0) as i32;
    let width = s(SETTINGS_W).min((content.right - content.left - s(24)).max(s(300)));
    let height = s(SETTINGS_H).min((content.bottom - content.top - s(24)).max(s(260)));
    let left = content.left + ((content.right - content.left) - width) / 2;
    let top = content.top + ((content.bottom - content.top) - height) / 2;
    RECT {
        left,
        top,
        right: left + width,
        bottom: top + height,
    }
}

fn settings_close_rect(panel: RECT, scale: f32) -> RECT {
    let s = |v: i32| ((v as f32) * scale).round().max(1.0) as i32;
    // Match the settings caption: a full-height, flush top-right target
    // (46×42 DIP) instead of a floating 36px square.
    let width = s(46);
    let height = s(42);
    RECT {
        left: panel.right - width,
        top: panel.top,
        right: panel.right,
        bottom: panel.top + height,
    }
}

fn settings_checkbox_rect(panel: RECT, scale: f32) -> RECT {
    let s = |v: i32| ((v as f32) * scale).round().max(1.0) as i32;
    let size = s(16).max(10);
    RECT {
        left: panel.left + s(24),
        top: panel.top + s(478),
        right: panel.left + s(24) + size,
        bottom: panel.top + s(478) + size,
    }
}

fn settings_codec_buttons(
    panel: RECT,
    scale: f32,
    codec: RdpCodec,
) -> Vec<(SettingsAction, RECT, &'static str, bool)> {
    let s = |v: i32| ((v as f32) * scale).round().max(1.0) as i32;
    let height = s(28).max(20);
    let mut result = Vec::with_capacity(2);
    let mut add = |x: i32, width: i32, action, label, active| {
        let left = panel.left + s(x);
        result.push((
            action,
            RECT {
                left,
                top: panel.top + s(58),
                right: left + s(width),
                bottom: panel.top + s(58) + height,
            },
            label,
            active,
        ));
    };
    add(322, 146, SettingsAction::CodecClear, "H.264 4:4:4", codec == RdpCodec::Clear);
    add(478, 128, SettingsAction::CodecSmooth, "RemoteFX", codec == RdpCodec::Smooth);
    result
}

fn settings_buttons(
    panel: RECT,
    scale: f32,
    read_only: bool,
    connected: bool,
) -> Vec<(SettingsAction, RECT, &'static str, bool, bool)> {
    let s = |v: i32| ((v as f32) * scale).round().max(1.0) as i32;
    // 40 DIP rows: large enough to hit comfortably at 150% while the four
    // rows still fit above the auto-close checkbox.
    let h = s(40).max(22);
    let mut result = Vec::with_capacity(12);
    let mut add = |x: i32, top: i32, width: i32, action, label, accent, danger| {
        let left = panel.left + s(x);
        result.push((
            action,
            RECT {
                left,
                top: panel.top + s(top),
                right: left + s(width),
                bottom: panel.top + s(top) + h,
            },
            label,
            accent,
            danger,
        ));
    };
    add(24, 292, 220, SettingsAction::OpenEdge, "在子会话打开浏览器", true, false);
    add(256, 292, 170, SettingsAction::RefreshEdge, "刷新浏览器状态", false, false);
    add(438, 292, 210, SettingsAction::BackupEdge, "备份 profile…", false, false);
    if read_only {
        add(24, 338, 220, SettingsAction::TakeControl, "接管控制", true, false);
    } else {
        add(24, 338, 220, SettingsAction::ReleaseControl, "释放控制", true, false);
    }
    add(256, 338, 170, SettingsAction::HideToTray, "隐藏到托盘", false, false);
    add(438, 338, 210, SettingsAction::Credentials, "自动登录凭据…", false, false);
    if connected {
        add(24, 384, 220, SettingsAction::RestartSession, "重新启动子会话…", false, false);
    } else {
        add(24, 384, 220, SettingsAction::StartSession, "启动子会话", true, false);
    }
    add(256, 384, 170, SettingsAction::LogoffSession, "注销子会话…", false, false);
    add(438, 384, 190, SettingsAction::CloseWindow, "关闭窗口", false, false);
    add(24, 430, 260, SettingsAction::DeleteEdge, "删除浏览器 profile…", false, true);
    add(300, 430, 260, SettingsAction::ExitViewer, "注销并退出观察器…", false, true);
    result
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
        (rgb(255, 255, 255), rgb(255, 255, 255), rgb(0, 0, 0))
    } else if hovered {
        (rgb(32, 32, 32), rgb(82, 82, 82), rgb(255, 255, 255))
    } else {
        (rgb(10, 10, 10), rgb(44, 44, 44), rgb(200, 200, 200))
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

fn monitor_work_area(rect: RECT) -> RECT {
    unsafe {
        let monitor = MonitorFromRect(&rect, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        if GetMonitorInfoW(monitor, &mut info).as_bool() { info.rcWork } else { work_area() }
    }
}

fn viewer_ex_style(read_only: bool) -> WINDOW_EX_STYLE {
    if read_only { WS_EX_APPWINDOW | WS_EX_NOACTIVATE } else { WS_EX_APPWINDOW }
}

fn initial_pip_bounds(
    work: RECT, saved: Option<(i32, i32, i32, i32)>, scale: f32,
) -> (i32, i32, i32, i32) {
    let dip = |v: i32| (v as f32 * scale).round() as i32;
    let (w, h) = (dip(MIN_CLIENT_W), dip(MIN_CLIENT_H));
    // Remember the position without restoring an enlarged preview on startup.
    let (x, y) = saved.map(|(x, y, _, _)| (x, y))
        .unwrap_or((work.right - w - dip(24), work.bottom - h - dip(24)));
    constrain_bounds(work, (x, y, w, h), scale)
}

fn constrain_bounds(work: RECT, (x, y, w, h): (i32, i32, i32, i32), scale: f32) -> (i32, i32, i32, i32) {
    let fit = |n: i32, min: i32, available: i32| {
        n.max((min as f32 * scale).round() as i32).min(available.max(1))
    };
    let w = fit(w, MIN_CLIENT_W, work.right - work.left);
    let h = fit(h, MIN_CLIENT_H, work.bottom - work.top);
    (x.clamp(work.left, work.right - w), y.clamp(work.top, work.bottom - h), w, h)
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
        let multiline = text.contains('\n');
        DrawTextW(
            hdc,
            &mut wide,
            &mut rect,
            if multiline {
                windows::Win32::Graphics::Gdi::DT_LEFT
                    | windows::Win32::Graphics::Gdi::DT_WORDBREAK
                    | windows::Win32::Graphics::Gdi::DT_TOP
                    | windows::Win32::Graphics::Gdi::DT_NOPREFIX
            } else {
                windows::Win32::Graphics::Gdi::DT_LEFT
                    | windows::Win32::Graphics::Gdi::DT_SINGLELINE
                    | windows::Win32::Graphics::Gdi::DT_VCENTER
                    | windows::Win32::Graphics::Gdi::DT_NOPREFIX
            },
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

unsafe fn make_font_named(size: i32, weight: u32, face: &str) -> HFONT {
    let face_wide = wide(face);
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
        PCWSTR::from_raw(face_wide.as_ptr()),
    )
}

fn vk_to_keysym(vk: u32) -> Option<u32> {
    let shift = unsafe { GetKeyState(i32::from(VK_SHIFT.0)) } < 0;
    let caps = unsafe { GetKeyState(i32::from(VK_CAPITAL.0)) } & 1 != 0;
    let keysym = match vk {
        0x08 => 0xff08,
        0x09 => 0xff09,
        0x0d => 0xff0d,
        0x1b => 0xff1b,
        0x20 => 0x20,
        0x2e => 0xffff,
        0x13 => 0xff13,
        0x14 => 0xff14,
        0x21 => 0xff55,
        0x22 => 0xff56,
        0x23 => 0xff57,
        0x24 => 0xff50,
        0x25 => 0xff51,
        0x26 => 0xff52,
        0x27 => 0xff53,
        0x28 => 0xff54,
        0x2d => 0xff63,
        0x5b => 0xffeb,
        0x5c => 0xffec,
        0x5d => 0xff67,
        0x90 => 0xff7f,
        0xa0 => 0xffe1,
        0xa1 => 0xffe2,
        0xa2 => 0xffe3,
        0xa3 => 0xffe4,
        0xa4 => 0xffe9,
        0xa5 => 0xffea,
        0x70..=0x87 => 0xffbe + (vk - 0x70),
        0x41..=0x5a => {
            let mut ch = b'a' + (vk - 0x41) as u8;
            if shift ^ caps {
                ch = ch.to_ascii_uppercase();
            }
            u32::from(ch)
        }
        0x30..=0x39 => {
            let ch = if shift {
                b")!@#$%^&*(".as_slice()[(vk - 0x30) as usize]
            } else {
                b'0' + (vk - 0x30) as u8
            };
            u32::from(ch)
        }
        0xba => u32::from(if shift { b':' } else { b';' }),
        0xbb => u32::from(if shift { b'+' } else { b'=' }),
        0xbc => u32::from(if shift { b'<' } else { b',' }),
        0xbd => u32::from(if shift { b'_' } else { b'-' }),
        0xbe => u32::from(if shift { b'>' } else { b'.' }),
        0xbf => u32::from(if shift { b'?' } else { b'/' }),
        0xc0 => u32::from(if shift { b'~' } else { b'`' }),
        0xdb => u32::from(if shift { b'{' } else { b'[' }),
        0xdc => u32::from(if shift { b'|' } else { b'\\' }),
        0xdd => u32::from(if shift { b'}' } else { b']' }),
        0xde => u32::from(if shift { b'"' } else { b'\'' }),
        0x60..=0x69 => 0xffb0 + (vk - 0x60),
        0x6a => 0xffaa,
        0x6b => 0xffab,
        0x6d => 0xffad,
        0x6e => 0xffae,
        0x6f => 0xffaf,
        _ => return None,
    };
    Some(keysym)
}

fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    // Hard monochrome guard: every UI color goes through this helper, so even
    // an overlooked legacy accent cannot reintroduce hue. We keep the
    // brightest channel as the neutral value to preserve contrast.
    let v = r.max(g).max(b);
    rgb_const(v, v, v)
}

const fn rgb_const(r: u8, g: u8, b: u8) -> COLORREF {
    COLORREF(r as u32 | ((g as u32) << 8) | ((b as u32) << 16))
}

fn mix(a: COLORREF, b: COLORREF, t: f32) -> COLORREF {
    let t = t.clamp(0.0, 1.0);
    let channel = |shift: u32| {
        let x = ((a.0 >> shift) & 0xFF) as f32;
        let y = ((b.0 >> shift) & 0xFF) as f32;
        (x + (y - x) * t).round().clamp(0.0, 255.0) as u32
    };
    COLORREF(channel(0) | (channel(8) << 8) | (channel(16) << 16))
}

fn accent() -> COLORREF {
    rgb(255, 255, 255)
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

fn force_dark_menu_theme() {
    // uxtheme has no public header for these, but Windows 10/11 exports them
    // at fixed ordinals. ForceDark makes owner-less Win32 popup menus follow
    // the viewer's dark palette like the old owner-drawn tray menu.
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
    use windows::core::PCSTR;
    unsafe {
        let Ok(lib) = LoadLibraryW(windows::core::w!("uxtheme.dll")) else {
            return;
        };
        if let Some(addr) = GetProcAddress(lib, PCSTR(135 as *const u8)) {
            let set_preferred_app_mode: extern "system" fn(i32) -> i32 =
                std::mem::transmute(addr);
            set_preferred_app_mode(2);
        }
        if let Some(addr) = GetProcAddress(lib, PCSTR(136 as *const u8)) {
            let flush_menu_themes: extern "system" fn() = std::mem::transmute(addr);
            flush_menu_themes();
        }
    }
}

fn promote_tray_icon() {
    // Match the old .NET viewer: Windows 11 remembers whether a notification
    // icon is promoted out of the overflow area per executable.
    use windows::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_DWORD, RegCloseKey, RegEnumKeyExW,
        RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
    };
    use windows::core::{PCWSTR, PWSTR};

    unsafe {
        let mut root = HKEY::default();
        let path = windows::core::w!("Control Panel\\NotifyIconSettings");
        if RegOpenKeyExW(HKEY_CURRENT_USER, path, 0, KEY_READ | KEY_WRITE, &mut root).0 != 0 {
            return;
        }
        let exe = std::env::current_exe()
            .map(|p| p.to_string_lossy().to_lowercase())
            .unwrap_or_default();
        let mut index = 0u32;
        loop {
            let mut name = [0u16; 256];
            let mut name_len = name.len() as u32;
            let rc = RegEnumKeyExW(
                root,
                index,
                PWSTR(name.as_mut_ptr()),
                &mut name_len,
                None,
                PWSTR::null(),
                None,
                None,
            );
            if rc.0 != 0 {
                break;
            }
            index += 1;
            let mut sub = HKEY::default();
            if RegOpenKeyExW(root, PCWSTR(name.as_ptr()), 0, KEY_READ | KEY_WRITE, &mut sub).0 != 0
            {
                continue;
            }
            let mut buf = [0u16; 1024];
            let mut size = (buf.len() * 2) as u32;
            let mut value_type =
                windows::Win32::System::Registry::REG_VALUE_TYPE::default();
            let ok = RegQueryValueExW(
                sub,
                windows::core::w!("ExecutablePath"),
                None,
                Some(&mut value_type),
                Some(buf.as_mut_ptr() as *mut u8),
                Some(&mut size),
            )
            .0
                == 0;
            if ok {
                let chars = (size as usize / 2).min(buf.len());
                let end = if chars > 0 && buf[chars - 1] == 0 {
                    chars - 1
                } else {
                    chars
                };
                let stored = String::from_utf16_lossy(&buf[..end]).to_lowercase();
                if stored == exe {
                    let one = 1u32;
                    let _ = RegSetValueExW(
                        sub,
                        windows::core::w!("IsPromoted"),
                        0,
                        REG_DWORD,
                        Some(&one.to_le_bytes()),
                    );
                }
            }
            let _ = RegCloseKey(sub);
        }
        let _ = RegCloseKey(root);
    }
}

fn write_wide_tip(buffer: &mut [u16], text: &str) {
    buffer.fill(0);
    let max = buffer.len().saturating_sub(1);
    for (slot, unit) in buffer.iter_mut().take(max).zip(text.encode_utf16()) {
        *slot = unit;
    }
}




#[cfg(test)]
mod tests {
    use super::*;

    fn args(extra: &[&str]) -> Args {
        Args::parse_from(["--codec", "clear"].into_iter()
            .chain(extra.iter().copied()).map(String::from)).unwrap()
    }

    #[test]
    fn remote_size_is_independent_of_window_and_missing_dimensions() {
        let a = args(&["--width", "1280", "--window-width", "360", "--window-height", "220"]);
        assert_eq!((a.width, a.window_width, a.window_height), (1280, 360, 220));
        assert!(a.read_only && !a.start_maximized && !a.fit_desktop_to_window);
        let interactive = args(&["--interactive", "--no-cursor"]);
        assert!(!interactive.read_only && interactive.no_cursor);
        let b = args(&["--height", "720", "--maximize", "--fit-desktop"]);
        assert_eq!(b.height, 720);
        assert!(b.start_maximized && b.fit_desktop_to_window);
    }

    #[test]
    fn preview_starts_at_minimum_even_after_manual_resize() {
        let work = RECT { left: 0, top: 0, right: 2560, bottom: 1368 };
        let saved = Some((1024, 439, 1365, 784));
        assert_eq!(initial_pip_bounds(work, saved, 1.5), (1024, 439, 540, 330));
        assert_eq!(initial_pip_bounds(work, None, 1.0), (2176, 1124, 360, 220));
        assert_eq!(initial_pip_bounds(work, Some((2500, 1300, 650, 400)), 2.0),
                   (1840, 928, 720, 440));
    }

    #[test]
    fn small_window_fits_negative_coordinates_and_removed_monitors() {
        let work = RECT { left: -1920, top: -100, right: 0, bottom: 940 };
        assert_eq!(constrain_bounds(work, (-870, 100, 640, 400), 1.5), (-870, 100, 640, 400));
        assert_eq!(constrain_bounds(work, (9999, 9999, 0, 0), 1.5), (-540, 610, 540, 330));
        assert_eq!(constrain_bounds(work, (-5000, -5000, 5000, 5000), 1.0), (-1920, -100, 1920, 1040));
    }

    #[test]
    fn compact_header_leaves_drag_space_at_all_scales() {
        for scale in [1.0, 1.25, 1.5, 2.0, 2.5] {
            let width = (MIN_CLIENT_W as f32 * scale) as i32;
            let height = (HEADER_H as f32 * scale) as i32;
            let buttons = header_buttons(width, height, true, false, scale, None, true);
            let caption = caption_buttons(width, height, scale, false);
            let leftmost = caption.iter().map(|b| b.1.left).min().unwrap();
            assert!(buttons[0].1.left >= (100.0 * scale) as i32);
            assert!(buttons.last().unwrap().1.right < leftmost);
        }
    }

    #[test]
    #[ignore = "Shows a maximized HWND. Run on an isolated desktop with temporary LOCALAPPDATA."]
    fn viewer_maximize_and_drag_restore() {
        unsafe {
            let instance = HINSTANCE(GetModuleHandleW(None).unwrap().0);
            let class = w!("CuaViewerZoomTest");
            let wc = WNDCLASSW {
                hInstance: instance, lpszClassName: class, lpfnWndProc: Some(wndproc),
                style: CS_DBLCLKS, ..Default::default()
            };
            assert_ne!(RegisterClassW(&wc), 0);
            let app = Box::new(ViewerApp::with_session(args(&[]), false, None, None, None, false, false));
            let hwnd = CreateWindowExW(viewer_ex_style(true), class, class, windowed_style(),
                180, 180, 960, 560, None, None, instance,
                Some(Box::into_raw(app) as *const c_void)).unwrap();
            let app = app_from_window(hwnd).unwrap();
            app.show_viewer_shielded();
            let bounds = || {
                let mut r = RECT::default();
                GetWindowRect(hwnd, &mut r).unwrap();
                r
            };
            let initial = bounds();
            for (x, y, hit) in [
                (0, 0, HTTOPLEFT), (480, 0, HTTOP), (959, 0, HTTOPRIGHT),
                (0, 280, HTLEFT), (959, 280, HTRIGHT),
                (0, 559, HTBOTTOMLEFT), (480, 559, HTBOTTOM), (959, 559, HTBOTTOMRIGHT),
            ] {
                let pos = LPARAM(((initial.left + x) | ((initial.top + y) << 16)) as isize);
                assert_eq!(SendMessageW(hwnd, WM_NCHITTEST, WPARAM(0), pos).0, hit as isize);
            }
            app.show_pip_bar();
            let bar = app.pip_bar.hwnd;
            let mut caption = RECT::default();
            GetWindowRect(bar, &mut caption).unwrap();
            assert_eq!(caption.bottom, initial.top);
            let pin_x = caption.right - caption.left - app.s(234);
            let pin_y = (caption.bottom - caption.top) / 2;
            let pin = LPARAM((pin_x | (pin_y << 16)) as isize);
            let release = LPARAM((pin_x | ((-pin_y & 0xffff) << 16)) as isize);
            // A captured mouse-up is expressed in owner client coordinates,
            // above the picture, so its y coordinate is negative.
            SendMessageW(bar, WM_LBUTTONDOWN, WPARAM(0), pin);
            assert_eq!(app.pip_bar.pressed, Some(HeaderAction::Pin));
            SendMessageW(hwnd, WM_LBUTTONUP, WPARAM(0), release);
            assert!(app.always_on_top);
            SendMessageW(bar, WM_LBUTTONDOWN, WPARAM(0), pin);
            SendMessageW(bar, WM_LBUTTONUP, WPARAM(0), pin);
            assert!(!app.always_on_top);

            // Avoid starting a browser status query during the offline test.
            let (_browser_tx, browser_rx) = mpsc::channel();
            app.edge_pending = Some(browser_rx);
            let settings = LPARAM(((pin_x + app.s(100)) | (pin_y << 16)) as isize);
            SendMessageW(bar, WM_LBUTTONDOWN, WPARAM(0), settings);
            SendMessageW(bar, WM_LBUTTONUP, WPARAM(0), settings);
            let dialog = app.settings_window;
            assert!(!dialog.is_invalid() && IsWindowVisible(dialog).as_bool());
            assert!(app.is_pip() && !app.settings_inline && app.settings_visible());
            assert_eq!(bounds(), initial);
            let _ = UpdateWindow(dialog);
            app.perform_header_action(HeaderAction::Settings);
            assert_eq!(app.settings_window, dialog);
            let mut rect = RECT::default();
            GetWindowRect(dialog, &mut rect).unwrap();
            let client_pos = |dx: i32, dy: i32| {
                let x = dx * (rect.right - rect.left) / SETTINGS_W;
                let y = dy * (rect.bottom - rect.top) / SETTINGS_H;
                LPARAM(((x & 0xffff) | (y << 16)) as isize)
            };
            let title_pt = LPARAM((((rect.left + 40) & 0xffff) | ((rect.top + 15) << 16)) as isize);
            assert_eq!(SendMessageW(dialog, WM_NCHITTEST, WPARAM(0), title_pt).0, HTCAPTION as isize);
            SendMessageW(dialog, WM_MOUSEMOVE, WPARAM(0), client_pos(500, 400));
            assert_eq!(app.settings_hover, Some(SettingsAction::CloseWindow));
            SendMessageW(dialog, WM_LBUTTONDOWN, WPARAM(0), client_pos(500, 400));
            assert!(!app.settings_visible() && !IsWindowVisible(dialog).as_bool());
            assert_eq!(bounds(), initial);
            app.perform_header_action(HeaderAction::Settings);
            SendMessageW(app.settings_window, WM_KEYDOWN, WPARAM(VK_ESCAPE.0 as usize), LPARAM(0));
            assert!(app.is_pip() && !app.settings_visible());
            assert_eq!(bounds(), initial);
            app.show_pip_bar();
            let title = LPARAM(40 | (15 << 16));
            SendMessageW(bar, WM_LBUTTONDBLCLK, WPARAM(0), title);
            assert!(IsZoomed(hwnd).as_bool() && !app.pip_bar.visible());
            app.perform_header_action(HeaderAction::Settings);
            assert!(app.settings_inline && app.settings_window.is_invalid());
            app.set_settings_open(false);
            SendMessageW(hwnd, WM_LBUTTONDBLCLK, WPARAM(0), title);
            assert!(app.is_pip());
            assert_eq!(bounds(), initial);
            SendMessageW(hwnd, WM_LBUTTONDBLCLK, WPARAM(0), LPARAM(300 | (200 << 16)));
            assert!(IsZoomed(hwnd).as_bool());
            let full = bounds();
            SendMessageW(hwnd, WM_LBUTTONDOWN, WPARAM(0), title);
            app.resize_origin = Some((full.left + 40, full.top + 15, full));
            app.resize_to(POINT { x: full.left + 41, y: full.top + 15 });
            assert!(IsZoomed(hwnd).as_bool());
            app.resize_to(POINT { x: 340, y: 200 });
            assert!(app.is_pip() && app.resizing() && app.pip_bar.visible());
            let moved = bounds();
            assert_eq!((moved.right - moved.left, moved.bottom - moved.top), (960, 560));
            app.resize_to(POINT { x: 360, y: 190 });
            assert_eq!((bounds().left, bounds().top), (moved.left + 20, moved.top - 10));
            app.finish_resize(None);
            let take = LPARAM(((pin_x + app.s(50)) | (pin_y << 16)) as isize);
            SendMessageW(bar, WM_LBUTTONDOWN, WPARAM(0), take);
            SendMessageW(bar, WM_LBUTTONUP, WPARAM(0), take);
            assert!(IsZoomed(hwnd).as_bool() && !app.args.read_only);
            app.perform_header_action(HeaderAction::Maximize);
            assert!(app.is_pip() && app.args.read_only && !app.accepts_input());
            DestroyWindow(hwnd).unwrap();
        }
    }

    #[test]
    fn glow_is_continuous_across_letterbox_after_partial_repaints() {
        use windows::Win32::Graphics::Gdi::{GetDC, GetPixel, ReleaseDC};
        unsafe {
            let instance = HINSTANCE(GetModuleHandleW(None).unwrap().0);
            let class = w!("CuaViewerGlowTest");
            let wc = WNDCLASSW {
                hInstance: instance, lpszClassName: class, lpfnWndProc: Some(wndproc),
                ..Default::default()
            };
            assert_ne!(RegisterClassW(&wc), 0);
            let mut app = Box::new(ViewerApp::with_session(args(&[]), false, None, None, None, false, false));
            app.connected = true;
            app.is_fullscreen = true;
            let hwnd = CreateWindowExW(viewer_ex_style(true), class, class, windowed_style(),
                -26000, -26000, 960, 560, None, None, instance,
                Some(Box::into_raw(app) as *const c_void)).unwrap();
            let app = app_from_window(hwnd).unwrap();
            let dc = GetDC(hwnd);
            let r = app.content_rect().unwrap();
            let (w, h) = (r.right, r.bottom);
            for (sw, sh, horizontal) in [(640, 480, true), (1600, 640, false)] {
                // Equal black pixels on both sides of the video boundary should
                // yield identical colors no matter how often the glow animates.
                app.frame = Some(Frame {
                    surface: Arc::new(crate::rdp::FrameSurface::new(sw, sh)),
                    dirty: None, seq: 1, created_at: Instant::now(),
                });
                let fit = app.fitted_rect(r, sw.into(), sh.into());
                let strips = app.glow_strips(r);
                app.paint_to(dc, r);
                for _ in 0..4 {
                    for strip in &strips { app.paint_to(dc, *strip); }
                }
                let pixel = |x, y| GetPixel(app.back_dc, x, y);
                if horizontal {
                    assert!(fit.left > 40);
                    for y in [6, h - 7] {
                        assert_ne!(pixel(w / 2, y), rgb(0, 0, 0));
                        for x in [fit.left - 1, fit.left, fit.right - 1, fit.right] {
                            assert_eq!(pixel(x, y), pixel(w / 2, y));
                        }
                    }
                } else {
                    assert!(fit.top > 40);
                    for x in [6, w - 7] {
                        assert_ne!(pixel(x, h / 2), rgb(0, 0, 0));
                        for y in [fit.top - 1, fit.top, fit.bottom - 1, fit.bottom] {
                            assert_eq!(pixel(x, y), pixel(x, h / 2));
                        }
                    }
                }
            }
            ReleaseDC(hwnd, dc);
            DestroyWindow(hwnd).unwrap();
        }
    }

    // A real HWND with a synthetic frame and a channel instead of a connection.
    // No login, startup changes, tray, global hooks, or real input generation.
    #[test]
    fn passive_window_and_input_release() {
        unsafe {
            let instance = HINSTANCE(GetModuleHandleW(None).unwrap().0);
            let class = w!("CuaViewerOfflineTest");
            let wc = WNDCLASSW {
                hInstance: instance, lpszClassName: class, lpfnWndProc: Some(wndproc),
                ..Default::default()
            };
            assert_ne!(RegisterClassW(&wc), 0);
            let mut app = Box::new(ViewerApp::with_session(args(&[]), false, None, None, None, false, false));
            app.connected = true;
            app.frame = Some(Frame {
                surface: Arc::new(crate::rdp::FrameSurface::new(800, 400)),
                dirty: None, seq: 1, created_at: Instant::now(),
            });
            let (tx, rx) = mpsc::channel();
            app.rdp = Some(RdpHandle {
                stop: Default::default(), input: tx, join: std::thread::spawn(|| {}),
            });
            let foreground = GetForegroundWindow();
            let hwnd = CreateWindowExW(viewer_ex_style(true), class, class, windowed_style(),
                -26000, -26000, 700, 700, None, None, instance,
                Some(Box::into_raw(app) as *const c_void)).unwrap();
            let app = app_from_window(hwnd).unwrap();
            app.show_viewer_shielded();
            assert!(IsWindowVisible(hwnd).as_bool());
            assert_ne!(GetForegroundWindow(), hwnd);
            if !foreground.is_invalid() {
                assert_ne!(GetFocus(), hwnd);
            }
            let activate = SendMessageW(hwnd, WM_MOUSEACTIVATE, WPARAM(0), LPARAM(0));
            assert_eq!(activate.0, MA_NOACTIVATE as isize);
            let r = app.content_rect().unwrap();
            assert_eq!((r.left, r.top, r.right, r.bottom), (0, 0, 700, 700));
            assert!(!app.glow_active() && !app.pip_bar.visible());
            let fit = app.fitted_rect(r, 800, 400);
            assert_eq!((fit.left, fit.top, fit.right, fit.bottom), (0, 175, 700, 525));
            app.frame.as_ref().unwrap().surface.pixels().fill(180);
            let _ = UpdateWindow(hwnd);
            let pixel = windows::Win32::Graphics::Gdi::GetPixel;
            assert_eq!(pixel(app.back_dc, 350, 174), rgb(0, 0, 0));
            assert_eq!(pixel(app.back_dc, 350, 175), rgb(180, 180, 180));
            assert_eq!(pixel(app.back_dc, 350, 525), rgb(0, 0, 0));
            SendMessageW(hwnd, WM_MOUSEMOVE, WPARAM(0), LPARAM(150 | (300 << 16)));
            assert!(app.pip_bar.visible());
            assert_eq!(app.content_rect().unwrap(), r);
            assert_ne!(GetForegroundWindow(), hwnd);
            let bar = app.pip_bar.hwnd;
            let mut bar_rect = RECT::default();
            GetClientRect(bar, &mut bar_rect).unwrap();
            let close = LPARAM(((bar_rect.right - 10) | (10 << 16)) as isize);
            SendMessageW(bar, WM_LBUTTONDOWN, WPARAM(0), close);
            assert_eq!(app.pip_bar.pressed, Some(HeaderAction::Close));
            let (_, _, initial) = app.resize_origin.unwrap();
            app.resize_origin = Some((10, 10, initial));
            app.resize_to(POINT { x: 11, y: 11 });
            assert!(!app.drag_started);
            app.resize_to(POINT { x: 90, y: 110 });
            assert!(app.drag_started && app.pip_bar.pressed.is_none());
            app.cancel_resize();
            let _ = ReleaseCapture();
            app.check_pip_hover();
            assert!(!app.pip_bar.visible());
            // Both the letterbox and the image start a local move gesture.
            for y in [100, 300] {
                let pos = LPARAM(150 | (y << 16));
                SendMessageW(hwnd, WM_LBUTTONDOWN, WPARAM(0), pos);
                assert_eq!(app.resize_hit, Some(HTCAPTION));
                SendMessageW(hwnd, WM_LBUTTONUP, WPARAM(0), pos);
                assert!(!app.resizing());
            }
            assert!(app.map_mouse(150, r.top + 1).is_none());
            assert!(app.map_mouse(150, (r.top + r.bottom) / 2).is_some());
            app.on_mouse_move(150, 300);
            app.on_mouse_button(MouseButton::Left, true, 150, 300);
            app.on_wheel(120, 150, 300);
            app.on_key(0x41, true, false);
            assert!(rx.try_recv().is_err());

            let mut start = RECT::default();
            GetWindowRect(hwnd, &mut start).unwrap();
            app.resize_hit = Some(HTCAPTION);
            app.resize_origin = Some((10, 20, start));
            app.resize_to(POINT { x: -15, y: 60 });
            let mut moved = RECT::default();
            GetWindowRect(hwnd, &mut moved).unwrap();
            assert_eq!((moved.left, moved.top), (start.left - 25, start.top + 40));
            app.resize_hit = Some(HTBOTTOMRIGHT);
            app.resize_to(POINT { x: -4000, y: -4000 });
            let mut small = RECT::default();
            GetWindowRect(hwnd, &mut small).unwrap();
            assert_eq!(small.right - small.left, app.s(MIN_CLIENT_W));
            assert_eq!(small.bottom - small.top, app.s(MIN_CLIENT_H));
            app.cancel_resize();
            assert_ne!(GetForegroundWindow(), hwnd);

            app.set_read_only(false);
            assert!(!app.accepts_input()); // background, even after an explicit grant
            app.left_down = true;
            app.right_down = true;
            app.last_mouse = Some((80, 70));
            app.pending_move = Some((90, 90));
            app.pressed_keys.insert(0x11d);
            SendMessageW(hwnd, WM_KILLFOCUS, WPARAM(0), LPARAM(0));
            assert!(app.args.read_only && app.pending_move.is_none() && app.last_mouse.is_none());
            assert_eq!(app.vnc_pointer_mask(), 0);
            assert!(app.pressed_keys.is_empty());
            let events: Vec<_> = rx.try_iter().flat_map(|cmd| match cmd {
                InputCommand::Events { events, .. } => events,
                _ => vec![],
            }).collect();
            assert_eq!(events.len(), 3);
            assert!(matches!(events[0], FastPathInputEvent::KeyboardEvent(flags, 0x1d)
                if flags.contains(KeyboardFlags::RELEASE | KeyboardFlags::EXTENDED)));
            for event in &events[1..] {
                assert!(matches!(event, FastPathInputEvent::MouseEvent(m)
                    if !m.flags.intersects(PointerFlags::DOWN | PointerFlags::MOVE)));
            }
            app.hide_to_tray();
            assert!(!IsWindowVisible(hwnd).as_bool());
            app.show_viewer_shielded();
            assert_ne!(GetForegroundWindow(), hwnd);
            app.perform_header_action(HeaderAction::Minimize);
            assert!(IsIconic(hwnd).as_bool());
            app.show_viewer_shielded();
            assert!(!IsIconic(hwnd).as_bool());
            assert_ne!(GetForegroundWindow(), hwnd);
            DestroyWindow(hwnd).unwrap();
        }
    }
}
