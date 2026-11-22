//! Native Win32 port of the old `CredentialDialog` (600x400, dark).
//!
//! The account and password fields are real EDIT controls so IME, selection,
//! password masking and keyboard navigation behave like the .NET dialog. The
//! window frame and buttons are painted here; no XAML, WinForms or ActiveX.

use std::ffi::c_void;
use std::ptr;

use anyhow::{Context, Result, anyhow};
use windows::Win32::Foundation::{
    BOOL, COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM,
};
use windows::Win32::Graphics::Dwm::{
    DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CLEARTYPE_QUALITY, CreateCompatibleBitmap, CreateCompatibleDC,
    CreateFontW, CreatePen, CreateSolidBrush, DEFAULT_CHARSET, DT_CENTER, DT_LEFT, DT_NOPREFIX,
    DT_SINGLELINE, DT_TOP, DT_VCENTER, DT_WORDBREAK, DeleteDC, DeleteObject, DrawTextW,
    EndPaint, FillRect, HBRUSH, HDC, HFONT, HGDIOBJ, InvalidateRect, PAINTSTRUCT, PS_SOLID,
    RoundRect, SRCCOPY, SelectObject, SetBkColor, SetBkMode, SetTextColor, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::SetWindowTheme;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, SetFocus};
use windows::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    AdjustWindowRectEx, CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW, DestroyWindow,
    DispatchMessageW, GetClientRect, GetMessageW, GetParent, GetWindowLongPtrW, GetWindowRect,
    GetWindowTextLengthW, GetWindowTextW, GWLP_USERDATA, IDC_ARROW, IsDialogMessageW, IsWindow,
    LoadCursorW, MSG, PM_REMOVE, PeekMessageW, PostMessageW, RegisterClassW, SW_SHOW,
    SWP_NOMOVE, SWP_NOZORDER, SWP_NOSIZE, SendMessageW, SetForegroundWindow, SetWindowLongPtrW,
    SetWindowPos, SetWindowTextW, ShowWindow, TranslateMessage, WaitMessage, WINDOW_EX_STYLE,
    WINDOW_STYLE, WNDCLASSW, WM_CLOSE, WM_COMMAND, WM_CREATE, WM_CTLCOLOREDIT, WM_DESTROY,
    WM_ERASEBKGND, WM_KEYDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_NCCREATE, WM_PAINT, WM_QUIT,
    WM_SETFONT, WS_CAPTION, WS_CHILD, WS_CLIPCHILDREN, WS_EX_CLIENTEDGE, WS_EX_CONTROLPARENT,
    WS_EX_DLGMODALFRAME, WS_POPUP, WS_SYSMENU, WS_TABSTOP, WS_VISIBLE,
};
use windows::core::{PCWSTR, w};

use crate::childsession::{
    ChildCredential, delete_child_credential, load_saved_child_credential, save_child_credential,
};

const ID_OK: i32 = 1;
const ID_CANCEL: i32 = 2;
const ID_CLEAR: i32 = 3;
const EM_SETSEL: u32 = 0x00B1;
const EM_SETCUEBANNER: u32 = 0x1501;
const ES_PASSWORD: u32 = 0x0020;
const ES_AUTOHSCROLL: u32 = 0x0080;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CredentialOutcome {
    Saved,
    Cleared,
    Cancelled,
}

struct CredentialDialog {
    parent: HWND,
    hwnd: HWND,
    instance: HINSTANCE,
    account_edit: HWND,
    password_edit: HWND,
    saved_credential: Option<ChildCredential>,
    has_saved: bool,
    completed: bool,
    outcome: CredentialOutcome,
    status: String,
    status_warn: bool,
    scale: f32,
    save_rect: RECT,
    cancel_rect: RECT,
    clear_rect: RECT,
    hover: u8,
    body_font: HFONT,
    heading_font: HFONT,
    button_font: HFONT,
    edit_font: HFONT,
    edit_brush: HBRUSH,
}

impl CredentialDialog {
    fn s(&self, value: i32) -> i32 {
        (value as f32 * self.scale).round() as i32
    }

    fn button_rects(&mut self) {
        let clear = self.s(24);
        let bottom = self.s(340);
        let height = self.s(38);
        self.clear_rect = RECT {
            left: clear,
            top: bottom,
            right: clear + self.s(160),
            bottom: bottom + height,
        };
        let cancel_w = self.s(80);
        let cancel_x = self.s(600 - 24) - cancel_w;
        self.cancel_rect = RECT {
            left: cancel_x,
            top: bottom,
            right: cancel_x + cancel_w,
            bottom: bottom + height,
        };
        let save_w = self.s(220);
        let save_x = cancel_x - self.s(12) - save_w;
        self.save_rect = RECT {
            left: save_x,
            top: bottom,
            right: save_x + save_w,
            bottom: bottom + height,
        };
    }

    unsafe fn create_controls(&mut self) {
        self.button_rects();
        let account = self.s(24);
        let width = self.s(552);
        let edit_h = self.s(34);
        self.account_edit = unsafe {
            CreateWindowExW(
                WS_EX_CLIENTEDGE,
                w!("EDIT"),
                PCWSTR::null(),
                WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(ES_AUTOHSCROLL),
                account,
                self.s(182),
                width,
                edit_h,
                self.hwnd,
                None,
                self.instance,
                None,
            )
            .unwrap_or_default()
        };
        self.password_edit = unsafe {
            CreateWindowExW(
                WS_EX_CLIENTEDGE,
                w!("EDIT"),
                PCWSTR::null(),
                WS_CHILD | WS_VISIBLE | WS_TABSTOP | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(ES_AUTOHSCROLL | ES_PASSWORD),
                account,
                self.s(252),
                width,
                edit_h,
                self.hwnd,
                None,
                self.instance,
                None,
            )
            .unwrap_or_default()
        };
        for edit in [self.account_edit, self.password_edit] {
            unsafe {
                let _ = SendMessageW(
                    edit,
                    WM_SETFONT,
                    WPARAM(self.edit_font.0 as usize),
                    LPARAM(1),
                );
                let _ = SetWindowTheme(edit, w!("DarkMode_Explorer"), PCWSTR::null());
                let _ = SetWindowLongPtrW(edit, GWLP_USERDATA, self as *mut _ as isize);
                let _ = SetWindowSubclass(edit, Some(edit_subclass), 1, 0);
            }
        }
        let account_text = self
            .saved_credential
            .as_ref()
            .map(|credential| match &credential.domain {
                Some(domain) if !domain.is_empty() => {
                    format!("{domain}\\{}", credential.username)
                }
                _ => credential.username.clone(),
            })
            .unwrap_or_else(|| {
                let user = std::env::var("USERNAME").unwrap_or_default();
                let domain = std::env::var("USERDOMAIN").unwrap_or_default();
                if domain.is_empty() {
                    user
                } else {
                    format!("{domain}\\{user}")
                }
            });
        let account_wide: Vec<u16> = account_text
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        unsafe {
            let _ = SetWindowTextW(self.account_edit, PCWSTR::from_raw(account_wide.as_ptr()));
            let hint: Vec<u16> = "DOMAIN\\user".encode_utf16().chain(std::iter::once(0)).collect();
            let _ = SendMessageW(
                self.account_edit,
                EM_SETCUEBANNER,
                WPARAM(1),
                LPARAM(hint.as_ptr() as isize),
            );
            let hint: Vec<u16> = "账户密码".encode_utf16().chain(std::iter::once(0)).collect();
            let _ = SendMessageW(
                self.password_edit,
                EM_SETCUEBANNER,
                WPARAM(1),
                LPARAM(hint.as_ptr() as isize),
            );
        }
    }

    unsafe fn paint(&self) {
        let mut ps = PAINTSTRUCT::default();
        let hdc = unsafe { BeginPaint(self.hwnd, &mut ps) };
        if hdc.0.is_null() {
            return;
        }
        let mut client = RECT::default();
        let _ = unsafe { GetClientRect(self.hwnd, &mut client) };
        let width = client.right.max(1);
        let height = client.bottom.max(1);

        let mem = unsafe { CreateCompatibleDC(hdc) };
        let bitmap = unsafe { CreateCompatibleBitmap(hdc, width, height) };
        let old_bitmap = unsafe { SelectObject(mem, bitmap) };

        let background = unsafe { CreateSolidBrush(rgb(28, 28, 30)) };
        unsafe {
            FillRect(mem, &client, background);
            DeleteObject(background);
        }

        // Hint and labels.
        let mut heading: Vec<u16> = "子会话自动登录".encode_utf16().collect();
        let mut rect = RECT {
            left: self.s(24),
            top: self.s(20),
            right: width - self.s(24),
            bottom: self.s(52),
        };
        unsafe {
            SetBkMode(mem, TRANSPARENT);
            SelectObject(mem, HGDIOBJ(self.heading_font.0));
            SetTextColor(mem, rgb(238, 243, 249));
            DrawTextW(mem, &mut heading, &mut rect, DT_LEFT | DT_TOP | DT_SINGLELINE | DT_NOPREFIX);
        }
        let mut hint: Vec<u16> = "用 PIN / Windows Hello 登录父会话时，Windows 不能把该登录复用到子会话。在这里保存账户密码后，cua 会从 Windows 凭据管理器读取，启动子会话时不再弹密码框。"
            .encode_utf16()
            .collect();
        let mut hint_rect = RECT {
            left: self.s(24),
            top: self.s(58),
            right: width - self.s(24),
            bottom: self.s(148),
        };
        unsafe {
            SelectObject(mem, HGDIOBJ(self.body_font.0));
            SetTextColor(mem, rgb(148, 155, 164));
            DrawTextW(mem, &mut hint, &mut hint_rect, DT_LEFT | DT_TOP | DT_WORDBREAK | DT_NOPREFIX);
        }
        unsafe {
            let label = |text: &str, y: i32| {
                let mut wide: Vec<u16> = text.encode_utf16().collect();
                let mut r = RECT {
                    left: self.s(24),
                    top: self.s(y),
                    right: width - self.s(24),
                    bottom: self.s(y + 24),
                };
                SetTextColor(mem, rgb(148, 155, 164));
                DrawTextW(mem, &mut wide, &mut r, DT_LEFT | DT_TOP | DT_SINGLELINE | DT_NOPREFIX);
            };
            label("Windows 账户", 158);
            label("账户密码", 228);
        }

        let mut status_rect = RECT {
            left: self.s(24),
            top: self.s(296),
            right: width - self.s(24),
            bottom: self.s(324),
        };
        let mut status: Vec<u16> = self.status.encode_utf16().collect();
        unsafe {
            SelectObject(mem, HGDIOBJ(self.body_font.0));
            SetTextColor(mem, if self.status_warn { rgb(255, 148, 148) } else { rgb(148, 155, 164) });
            DrawTextW(mem, &mut status, &mut status_rect, DT_LEFT | DT_TOP | DT_SINGLELINE | DT_NOPREFIX);
        }

        // Buttons.
        unsafe {
            let draw_button = |rect: RECT,
                               text: &str,
                               accent: bool,
                               danger: bool,
                               hovered: bool,
                               font: HFONT| {
                let fill_color = if accent {
                    if hovered { rgb(34, 211, 238) } else { rgb(14, 165, 233) }
                } else if danger {
                    if hovered { rgb(80, 42, 46) } else { rgb(52, 36, 40) }
                } else if hovered {
                    rgb(52, 52, 58)
                } else {
                    rgb(42, 42, 46)
                };
                let brush = CreateSolidBrush(fill_color);
                let pen = CreatePen(PS_SOLID, 1, rgb(64, 64, 70));
                let old_brush = SelectObject(mem, brush);
                let old_pen = SelectObject(mem, pen);
                let _ = RoundRect(mem, rect.left, rect.top, rect.right, rect.bottom, self.s(8), self.s(8));
                SelectObject(mem, old_brush);
                SelectObject(mem, old_pen);
                DeleteObject(brush);
                DeleteObject(pen);
                let mut wide: Vec<u16> = text.encode_utf16().collect();
                let mut r = rect;
                SetBkMode(mem, TRANSPARENT);
                SetTextColor(mem, if danger { rgb(255, 160, 160) } else if accent { rgb(4, 20, 30) } else { rgb(238, 243, 249) });
                SelectObject(mem, HGDIOBJ(font.0));
                DrawTextW(
                    mem,
                    &mut wide,
                    &mut r,
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                );
            };
            draw_button(self.clear_rect, "清除已保存凭据", false, true, self.hover == 3, self.button_font);
            draw_button(self.cancel_rect, "取消", false, false, self.hover == 2, self.button_font);
            draw_button(self.save_rect, "保存并启用自动登录", true, false, self.hover == 1, self.button_font);
        }

        let _ = unsafe { BitBlt(hdc, 0, 0, width, height, mem, 0, 0, SRCCOPY) };
        unsafe {
            SelectObject(mem, old_bitmap);
            DeleteObject(bitmap);
            DeleteDC(mem);
            EndPaint(self.hwnd, &ps);
        }
    }

    unsafe fn save(&mut self) {
        let account = unsafe { edit_text(self.account_edit) };
        let password = unsafe { edit_text(self.password_edit) };
        if account.trim().is_empty() {
            self.status = "请填写 Windows 账户。".to_owned();
            self.status_warn = true;
            unsafe { SetFocus(self.account_edit) };
            return;
        }
        if password.is_empty() {
            self.status = "请输入账户密码，或取消。".to_owned();
            self.status_warn = true;
            unsafe { SetFocus(self.password_edit) };
            return;
        }
        match save_child_credential(account.trim(), &password) {
            Ok(()) => {
                self.outcome = CredentialOutcome::Saved;
                self.completed = true;
                let _ = unsafe { DestroyWindow(self.hwnd) };
            }
            Err(error) => {
                self.status = format!("保存失败：{error}");
                self.status_warn = true;
            }
        }
    }

    unsafe fn clear(&mut self) {
        match delete_child_credential() {
            Ok(()) => {
                self.has_saved = false;
                self.saved_credential = None;
                self.status = "已清除保存的子会话凭据。".to_owned();
                self.status_warn = false;
                let _ = unsafe { InvalidateRect(self.hwnd, None, false) };
            }
            Err(error) => {
                self.status = format!("清除失败：{error}");
                self.status_warn = true;
            }
        }
    }

    unsafe fn hit(&self, x: i32, y: i32) -> u8 {
        let inside = |rect: &RECT| x >= rect.left && x < rect.right && y >= rect.top && y < rect.bottom;
        if self.has_saved && inside(&self.clear_rect) {
            3
        } else if inside(&self.cancel_rect) {
            2
        } else if inside(&self.save_rect) {
            1
        } else {
            0
        }
    }
}

fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    COLORREF((r as u32) | ((g as u32) << 8) | ((b as u32) << 16))
}

unsafe fn edit_text(hwnd: HWND) -> String {
    let length = unsafe { GetWindowTextLengthW(hwnd) };
    if length <= 0 {
        return String::new();
    }
    let mut buffer = vec![0u16; length as usize + 1];
    let copied = unsafe { GetWindowTextW(hwnd, &mut buffer) };
    String::from_utf16_lossy(&buffer[..copied.max(0) as usize])
}

unsafe extern "system" fn edit_subclass(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _id: usize,
    _data: usize,
) -> LRESULT {
    if message == WM_KEYDOWN {
        let parent = unsafe { GetParent(hwnd) }.unwrap_or_default();
        match wparam.0 as u16 {
            0x0D => {
                let _ = unsafe { PostMessageW(parent, WM_COMMAND, WPARAM(ID_OK as usize), LPARAM(0)) };
                return LRESULT(0);
            }
            0x1B => {
                let _ = unsafe { PostMessageW(parent, WM_COMMAND, WPARAM(ID_CANCEL as usize), LPARAM(0)) };
                return LRESULT(0);
            }
            _ => {}
        }
    }
    unsafe { DefSubclassProc(hwnd, message, wparam, lparam) }
}

unsafe extern "system" fn dialog_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let pointer = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut CredentialDialog;
    match message {
        WM_NCCREATE => {
            let create = lparam.0 as *const windows::Win32::UI::WindowsAndMessaging::CREATESTRUCTW;
            if !create.is_null() {
                let app = unsafe { (*create).lpCreateParams as *mut CredentialDialog };
                unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, app as isize) };
            }
            return LRESULT(1);
        }
        WM_CREATE => {
            if !pointer.is_null() {
                let app = unsafe { &mut *pointer };
                app.hwnd = hwnd;
                unsafe { app.create_controls() };
                let _ = unsafe { SetWindowTextW(hwnd, w!("cua · 子会话自动登录")) };
                unsafe {
                    let mut dark = BOOL(1);
                    let _ = DwmSetWindowAttribute(
                        hwnd,
                        DWMWA_USE_IMMERSIVE_DARK_MODE,
                        &mut dark as *mut _ as *const c_void,
                        std::mem::size_of::<BOOL>() as u32,
                    );
                }
            }
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            if !pointer.is_null() {
                unsafe { (*pointer).paint() };
            }
            LRESULT(0)
        }
        WM_CTLCOLOREDIT => {
            if !pointer.is_null() {
                let hdc = HDC(wparam.0 as *mut c_void);
                unsafe {
                    SetTextColor(hdc, rgb(238, 243, 249));
                    SetBkColor(hdc, rgb(42, 42, 46));
                    return LRESULT((*pointer).edit_brush.0 as isize);
                }
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            if !pointer.is_null() {
                let x = (lparam.0 & 0xffff) as i16 as i32;
                let y = ((lparam.0 >> 16) & 0xffff) as i16 as i32;
                let hover = unsafe { (*pointer).hit(x, y) };
                if hover != (*pointer).hover {
                    (*pointer).hover = hover;
                    let _ = unsafe { InvalidateRect(hwnd, None, false) };
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            if !pointer.is_null() {
                let x = (lparam.0 & 0xffff) as i16 as i32;
                let y = ((lparam.0 >> 16) & 0xffff) as i16 as i32;
                match unsafe { (*pointer).hit(x, y) } {
                    1 => {
                        let _ = unsafe { PostMessageW(hwnd, WM_COMMAND, WPARAM(ID_OK as usize), LPARAM(0)) };
                    }
                    2 => {
                        let _ = unsafe { PostMessageW(hwnd, WM_COMMAND, WPARAM(ID_CANCEL as usize), LPARAM(0)) };
                    }
                    3 => {
                        if (*pointer).has_saved {
                            let _ = unsafe { PostMessageW(hwnd, WM_COMMAND, WPARAM(ID_CLEAR as usize), LPARAM(0)) };
                        }
                    }
                    _ => {}
                }
            }
            LRESULT(0)
        }
        WM_COMMAND => {
            if !pointer.is_null() {
                match wparam.0 as i32 {
                    ID_OK => unsafe {
                        (*pointer).save();
                        let _ = InvalidateRect(hwnd, None, false);
                    },
                    ID_CANCEL => {
                        (*pointer).outcome = CredentialOutcome::Cancelled;
                        (*pointer).completed = true;
                        let _ = unsafe { DestroyWindow(hwnd) };
                    }
                    ID_CLEAR => unsafe {
                        (*pointer).clear();
                    },
                    _ => {}
                }
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            if !pointer.is_null() {
                (*pointer).outcome = CredentialOutcome::Cancelled;
                (*pointer).completed = true;
            }
            let _ = unsafe { DestroyWindow(hwnd) };
            LRESULT(0)
        }
        WM_DESTROY => {
            if !pointer.is_null() {
                let app = unsafe { &mut *pointer };
                app.completed = true;
                unsafe {
                    DeleteObject(app.body_font);
                    DeleteObject(app.heading_font);
                    DeleteObject(app.button_font);
                    DeleteObject(app.edit_font);
                    DeleteObject(app.edit_brush);
                }
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, message, wparam, lparam) },
    }
}

/// Shows the modal dialog and blocks until it closes.
pub fn show(parent: HWND) -> Result<CredentialOutcome> {
    unsafe {
        let parent_rect = {
            let mut rect = RECT::default();
            GetWindowRect(parent, &mut rect).context("GetWindowRect(parent)")?;
            rect
        };
        let instance = HINSTANCE(GetModuleHandleW(None).context("GetModuleHandleW")?.0);
        let class_name = w!("CuaCredentialDialog");
        let wc = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(dialog_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: instance,
            hIcon: Default::default(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hbrBackground: HBRUSH(ptr::null_mut()),
            lpszMenuName: PCWSTR::null(),
            lpszClassName: class_name,
        };
        let atom = RegisterClassW(&wc);
        if atom == 0 {
            // Another viewer already registered the same class in this process.
            let last = windows::Win32::Foundation::GetLastError();
            if last.0 != 1410 {
                return Err(anyhow!("RegisterClassW(CuaCredentialDialog) failed: {last:?}"));
            }
        }

        let dpi = GetDpiForWindow(parent).max(96);
        let scale = dpi as f32 / 96.0;
        let style = WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_CLIPCHILDREN;
        let ex_style = WS_EX_DLGMODALFRAME | WS_EX_CONTROLPARENT;
        let mut outer = RECT {
            left: 0,
            top: 0,
            right: (600.0 * scale).round() as i32,
            bottom: (400.0 * scale).round() as i32,
        };
        let _ = AdjustWindowRectEx(&mut outer, style, false, ex_style);
        let width = outer.right - outer.left;
        let height = outer.bottom - outer.top;
        let x = parent_rect.left + (parent_rect.right - parent_rect.left - width) / 2;
        let y = parent_rect.top + (parent_rect.bottom - parent_rect.top - height) / 2;

        let saved_credential = load_saved_child_credential();
        let has_saved = saved_credential.is_some();
        let status = if has_saved {
            "已保存凭据；留空密码可取消。".to_owned()
        } else {
            String::new()
        };

        let app = Box::new(CredentialDialog {
            parent,
            hwnd: HWND::default(),
            instance,
            account_edit: HWND::default(),
            password_edit: HWND::default(),
            saved_credential,
            has_saved,
            completed: false,
            outcome: CredentialOutcome::Cancelled,
            status,
            status_warn: false,
            scale,
            save_rect: RECT::default(),
            cancel_rect: RECT::default(),
            clear_rect: RECT::default(),
            hover: 0,
            body_font: CreateFontW(
                -((9 * dpi as i32) / 72),
                0,
                0,
                0,
                400,
                0,
                0,
                0,
                DEFAULT_CHARSET.0 as u32,
                0,
                0,
                CLEARTYPE_QUALITY.0 as u32,
                0,
                w!("Microsoft YaHei UI"),
            ),
            heading_font: CreateFontW(
                -((15 * dpi as i32) / 72),
                0,
                0,
                0,
                600,
                0,
                0,
                0,
                DEFAULT_CHARSET.0 as u32,
                0,
                0,
                CLEARTYPE_QUALITY.0 as u32,
                0,
                w!("Microsoft YaHei UI"),
            ),
            button_font: CreateFontW(
                -((9 * dpi as i32) / 72),
                0,
                0,
                0,
                400,
                0,
                0,
                0,
                DEFAULT_CHARSET.0 as u32,
                0,
                0,
                CLEARTYPE_QUALITY.0 as u32,
                0,
                w!("Microsoft YaHei UI"),
            ),
            edit_font: CreateFontW(
                -((10 * dpi as i32) / 72),
                0,
                0,
                0,
                400,
                0,
                0,
                0,
                DEFAULT_CHARSET.0 as u32,
                0,
                0,
                CLEARTYPE_QUALITY.0 as u32,
                0,
                w!("Microsoft YaHei UI"),
            ),
            edit_brush: CreateSolidBrush(rgb(42, 42, 46)),
        });
        let app_ptr = Box::into_raw(app);

        let hwnd = match CreateWindowExW(
            ex_style,
            class_name,
            w!("cua · 子会话自动登录"),
            style,
            x,
            y,
            width,
            height,
            parent,
            None,
            instance,
            Some(app_ptr as *const c_void),
        ) {
            Ok(hwnd) => hwnd,
            Err(error) => {
                let _ = Box::from_raw(app_ptr);
                return Err(anyhow!("CreateWindowExW(CuaCredentialDialog) failed: {error}"));
            }
        };

        EnableWindow(parent, false);
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
        if !(*app_ptr).account_edit.0.is_null() {
            let _ = SetFocus((*app_ptr).account_edit);
            let _ = SendMessageW((*app_ptr).account_edit, EM_SETSEL, WPARAM(0), LPARAM(-1));
        }

        let mut message = MSG::default();
        loop {
            while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                if message.message == windows::Win32::UI::WindowsAndMessaging::WM_QUIT {
                    break;
                }
                if !IsDialogMessageW(hwnd, &message).as_bool() {
                    let _ = TranslateMessage(&message);
                    DispatchMessageW(&message);
                }
            }
            if (*app_ptr).completed || !IsWindow(hwnd).as_bool() {
                break;
            }
            let _ = WaitMessage();
        }

        EnableWindow(parent, true);
        let _ = SetForegroundWindow(parent);
        let outcome = (*app_ptr).outcome;
        let _ = Box::from_raw(app_ptr);
        Ok(outcome)
    }
}
