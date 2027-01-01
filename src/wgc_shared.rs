//! Continuous Windows Graphics Capture publisher over a shared-memory double buffer.
//!
//! The child-session agent owns a WGC session for one HWND and publishes frames as
//! tight BGRA rows. The viewer maps the same file read-only, so the frame never
//! travels through the JSON pipe and does not require a second RDP stream.
use anyhow::{anyhow, bail, Context, Result};
use std::ffi::c_void;
use std::path::PathBuf;
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use windows::core::{factory, Interface};
use windows::Graphics::Capture::{Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureItem};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Win32::Foundation::{CloseHandle, GENERIC_READ, GENERIC_WRITE, HANDLE, HWND};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP, D3D_FEATURE_LEVEL, D3D_FEATURE_LEVEL_11_0,
};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreateDIBSection, ClientToScreen, DIB_RGB_COLORS,
    DeleteDC, DeleteObject, GetDC, GetDIBits, GetWindowDC, ReleaseDC, SelectObject, BITMAPINFO,
    BITMAPINFOHEADER, HDC, HGDIOBJ, SRCCOPY,
};
use windows::Win32::Storage::Xps::{PrintWindow, PRINT_WINDOW_FLAGS, PW_CLIENTONLY};
use windows::Win32::UI::WindowsAndMessaging::PW_RENDERFULLCONTENT;
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D, D3D11_CPU_ACCESS_READ,
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION,
    D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{
    IDXGIAdapter, IDXGIDevice, IDXGIOutput, IDXGIOutput1, IDXGIOutputDuplication, IDXGIResource,
    DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, CREATE_ALWAYS, FILE_ATTRIBUTE_TEMPORARY, FILE_SHARE_DELETE, FILE_SHARE_READ,
    FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows::Win32::System::Memory::{
    CreateFileMappingW, MapViewOfFile, UnmapViewOfFile, FILE_MAP_READ, FILE_MAP_WRITE,
    MEMORY_MAPPED_VIEW_ADDRESS, PAGE_READONLY, PAGE_READWRITE,
};
use windows::Win32::System::WinRT::Direct3D11::{
    CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::System::WinRT::{RoInitialize, RO_INIT_MULTITHREADED};

pub const MAGIC: &[u8; 8] = b"CUADWGC1";
pub const HEADER_SIZE: usize = 128;
pub const MAX_DIMENSION: u32 = 8192;

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct SharedHeader {
    pub magic: [u8; 8],
    pub seq: u32,
    pub active: u32,
    pub width: u32,
    pub height: u32,
    pub origin_x: i32,
    pub origin_y: i32,
    pub stride: u32,
    pub reserved: u32,
    pub updated_ms: u64,
}

static STREAM: OnceLock<Mutex<Option<StreamHandle>>> = OnceLock::new();

struct StreamHandle {
    stop: Arc<AtomicBool>,
    join: thread::JoinHandle<()>,
    path: PathBuf,
    width: u32,
    height: u32,
    origin_x: i32,
    origin_y: i32,
}

pub struct StreamInfo {
    pub path: String,
    pub width: u32,
    pub height: u32,
    pub origin_x: i32,
    pub origin_y: i32,
}

fn registry() -> &'static Mutex<Option<StreamHandle>> {
    STREAM.get_or_init(|| Mutex::new(None))
}

pub fn stream_path(hwnd: isize) -> PathBuf {
    let root = crate::util::ensure_data_dir();
    let pid = std::process::id();
    root.join(format!("wgc-{pid}-{hwnd}.bgra"))
}

fn wgc_debug(message: &str) {
    use std::io::Write;
    let path = crate::util::ensure_data_dir().join("wgc-publisher.log");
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

pub fn stop() {
    let mut guard = match registry().lock() {
        Ok(g) => g,
        Err(poisoned) => poisoned.into_inner(),
    };
    if let Some(handle) = guard.take() {
        handle.stop.store(true, Ordering::Release);
        let _ = handle.join.join();
        let _ = std::fs::remove_file(&handle.path);
    }
}

pub fn start(hwnd: isize, fps: u32) -> Result<StreamInfo> {
    stop();
    let hwnd = HWND(hwnd as *mut c_void);
    if hwnd.0.is_null() {
        bail!("null hwnd");
    }
    unsafe {
        if windows::Win32::UI::WindowsAndMessaging::IsIconic(hwnd).as_bool() {
            bail!("window is minimized");
        }
    }
    let hwnd_raw = hwnd.0 as isize;

    let (ready_tx, ready_rx) = mpsc::channel::<Result<(PathBuf, u32, u32, i32, i32), String>>();
    let stop_flag = Arc::new(AtomicBool::new(false));
    let thread_flag = stop_flag.clone();
    let path = stream_path(hwnd.0 as isize);
    let thread_path = path.clone();
    let fps = fps.clamp(1, 60);

    let join = thread::Builder::new()
        .name("cua-wgc-publisher".into())
        .spawn(move || {
            let hwnd = HWND(hwnd_raw as *mut c_void);
            let result = run_publisher(hwnd, fps, &thread_path, thread_flag, ready_tx);
            if let Err(error) = result {
                let _ = std::fs::remove_file(&thread_path);
                eprintln!("cua wgc publisher: {error:#}");
            }
        })
        .context("spawn wgc publisher")?;

    let ready = ready_rx
        .recv_timeout(Duration::from_secs(8))
        .map_err(|_| "WGC publisher did not become ready".to_string())
        .and_then(|r| r);
    let (path, width, height, origin_x, origin_y) = match ready {
        Ok(v) => v,
        Err(e) => {
            // The publisher thread is still alive (slow D3D init, bad GPU, RDP
            // session): signal stop and reap it off-thread so the caller is not
            // held past the deadline and the thread + backing file are not
            // orphaned with no handle to stop them.
            stop_flag.store(true, Ordering::Release);
            let cleanup_path = path.clone();
            thread::spawn(move || {
                let _ = join.join();
                let _ = std::fs::remove_file(&cleanup_path);
            });
            return Err(anyhow!(e));
        }
    };

    let mut guard = match registry().lock() {
        Ok(g) => g,
        Err(poisoned) => poisoned.into_inner(),
    };
    *guard = Some(StreamHandle {
        stop: stop_flag,
        join,
        path: path.clone(),
        width,
        height,
        origin_x,
        origin_y,
    });

    Ok(StreamInfo {
        path: path.to_string_lossy().into_owned(),
        width,
        height,
        origin_x,
        origin_y,
    })
}

struct Device {
    d3d: ID3D11Device,
    winrt: IDirect3DDevice,
}

fn create_device() -> Result<Device> {
    unsafe {
        let _ = RoInitialize(RO_INIT_MULTITHREADED);
        let levels = [D3D_FEATURE_LEVEL_11_0];
        for driver in [D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP] {
            let mut d3d: Option<ID3D11Device> = None;
            let created = D3D11CreateDevice(
                None,
                driver,
                None,
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&levels),
                D3D11_SDK_VERSION,
                Some(&mut d3d),
                None,
                None,
            );
            if created.is_err() {
                continue;
            }
            let Some(d3d) = d3d else { continue };
            let dxgi: IDXGIDevice = d3d.cast().context("cast IDXGIDevice")?;
            let inspectable = CreateDirect3D11DeviceFromDXGIDevice(&dxgi)
                .context("CreateDirect3D11DeviceFromDXGIDevice")?;
            let winrt: IDirect3DDevice = inspectable.cast().context("cast IDirect3DDevice")?;
            return Ok(Device { d3d, winrt });
        }
    }
    bail!("D3D11CreateDevice failed for hardware and WARP")
}

struct Publisher {
    d3d: ID3D11Device,
    staging: ID3D11Texture2D,
    width: u32,
    height: u32,
    row_bytes: usize,
}

impl Publisher {
    fn new(d3d: ID3D11Device, staging_width: u32, staging_height: u32, width: u32, height: u32) -> Result<Self> {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: staging_width,
            Height: staging_height,
            MipLevels: 1,
            ArraySize: 1,
            Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            MiscFlags: 0,
        };
        let mut staging: Option<ID3D11Texture2D> = None;
        unsafe {
            d3d.CreateTexture2D(&desc, None, Some(&mut staging))
                .context("CreateTexture2D(staging)")?;
        }
        let staging = staging.ok_or_else(|| anyhow!("staging texture not created"))?;
        Ok(Self {
            d3d,
            staging,
            width,
            height,
            row_bytes: width as usize * 4,
        })
    }

    fn copy_into(
        &self,
        frame: &Direct3D11CaptureFrame,
        dst: *mut u8,
        dst_stride: usize,
        src_x: u32,
        src_y: u32,
    ) -> Result<()> {
        unsafe {
            let surface = frame.Surface().context("frame.Surface")?;
            let access: IDirect3DDxgiInterfaceAccess = surface
                .cast()
                .context("cast IDirect3DDxgiInterfaceAccess")?;
            let texture: ID3D11Texture2D = access.GetInterface().context("GetInterface")?;
            let mut src_desc = D3D11_TEXTURE2D_DESC::default();
            texture.GetDesc(&mut src_desc);
            let ctx = self.d3d.GetImmediateContext().context("GetImmediateContext")?;
            ctx.CopyResource(&self.staging, &texture);
            ctx.Flush();
            let mut mapped = Default::default();
            ctx.Map(&self.staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .context("Map staging")?;
            let max_rows = src_desc.Height.saturating_sub(src_y);
            let max_cols = src_desc.Width.saturating_sub(src_x);
            let rows = self.height.min(max_rows) as usize;
            let cols = self.width.min(max_cols) as usize;
            let src_stride = mapped.RowPitch as usize;
            for y in 0..rows {
                let src = (mapped.pData as *const u8)
                    .add((y + src_y as usize) * src_stride)
                    .add(src_x as usize * 4);
                let row = dst.add(y * dst_stride);
                ptr::copy_nonoverlapping(src, row, cols * 4);
                // GDI ignores alpha for 32bpp DIBs, but zero alpha makes other
                // consumers treat the frame as transparent. Keep it opaque.
                let mut px = row as *mut u8;
                for _ in 0..cols {
                    *px.add(3) = 255;
                    px = px.add(4);
                }
            }
            ctx.Unmap(&self.staging, 0);
        }
        Ok(())
    }
}

struct Mapping {
    mapping: HANDLE,
    view: *mut u8,
    size: usize,
}

unsafe impl Send for Mapping {}

impl Drop for Mapping {
    fn drop(&mut self) {
        unsafe {
            if !self.view.is_null() {
                let _ = UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS {
                    Value: self.view as *mut c_void,
                });
            }
            let _ = CloseHandle(self.mapping);
        }
    }
}

fn create_mapping(path: &PathBuf, size: usize) -> Result<Mapping> {
    let wide: Vec<u16> = path
        .as_os_str()
        .to_string_lossy()
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    unsafe {
        let file = CreateFileW(
            windows::core::PCWSTR(wide.as_ptr()),
            GENERIC_READ.0 | GENERIC_WRITE.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            CREATE_ALWAYS,
            FILE_ATTRIBUTE_TEMPORARY,
            None,
        )
        .context("CreateFileW(wgc shared memory)")?;
        let mapping = CreateFileMappingW(
            file,
            None,
            PAGE_READWRITE,
            0,
            size as u32,
            windows::core::PCWSTR::null(),
        )
        .context("CreateFileMappingW(wgc shared memory)")?;
        let _ = CloseHandle(file);
        let address = MapViewOfFile(mapping, FILE_MAP_WRITE, 0, 0, size);
        if address.Value.is_null() {
            let _ = CloseHandle(mapping);
            bail!("MapViewOfFile(wgc shared memory) failed");
        }
        Ok(Mapping {
            mapping,
            view: address.Value as *mut u8,
            size,
        })
    }
}

fn write_header(view: *mut u8, width: u32, height: u32, origin_x: i32, origin_y: i32, active: u32) {
    // Keep layout stable: 8-byte magic, four u32s, two i32s, two u32s, u64.
    unsafe {
        let h = view as *mut u8;
        ptr::copy_nonoverlapping(MAGIC.as_ptr(), h, 8);
        (h.add(8) as *mut u32).write_volatile(1);
        (h.add(12) as *mut u32).write_volatile(active);
        (h.add(16) as *mut u32).write_volatile(width);
        (h.add(20) as *mut u32).write_volatile(height);
        (h.add(24) as *mut i32).write_volatile(origin_x);
        (h.add(28) as *mut i32).write_volatile(origin_y);
        (h.add(32) as *mut u32).write_volatile(width * 4);
        (h.add(36) as *mut u32).write_volatile(0);
    }
}

fn printwindow_frame(hwnd: HWND, width: u32, height: u32, dst: *mut u8, stride: usize) -> Result<()> {
    let w = width as i32;
    let h = height as i32;
    unsafe {
        // Copy the foreground window's client area straight from the session's
        // screen DC. Unlike a window DC / PrintWindow, the screen DC is owned
        // by the session and cannot block on the target app's message queue.
        let screen_dc = GetDC(None);
        if screen_dc.is_invalid() {
            bail!("GetDC(NULL) failed");
        }
        let mem = CreateCompatibleDC(screen_dc);
        if mem.is_invalid() {
            let _ = ReleaseDC(None, screen_dc);
            bail!("CreateCompatibleDC failed");
        }
        let bmp = CreateCompatibleBitmap(screen_dc, w, h);
        if bmp.is_invalid() {
            let _ = DeleteDC(mem);
            let _ = ReleaseDC(None, screen_dc);
            bail!("CreateCompatibleBitmap failed");
        }
        let old = SelectObject(mem, HGDIOBJ(bmp.0));
        let origin = client_metrics(hwnd)
            .map(|(_, _, _, _, x, y)| (x, y))
            .unwrap_or((0, 0));
        let mut captured = BitBlt(
            mem,
            0,
            0,
            w,
            h,
            screen_dc,
            origin.0,
            origin.1,
            SRCCOPY,
        )
        .is_ok();
        let _ = ReleaseDC(None, screen_dc);
        if !captured {
            // Fall back for windows whose pixels are not on the session screen.
            let window_dc = GetWindowDC(hwnd);
            if !window_dc.is_invalid() {
                let _ = PrintWindow(
                    hwnd,
                    mem,
                    PRINT_WINDOW_FLAGS(PW_RENDERFULLCONTENT),
                );
                let _ = ReleaseDC(hwnd, window_dc);
                captured = true;
            }
        }
        let mut info = BITMAPINFO::default();
        info.bmiHeader = BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        };
        let copied = if captured {
            GetDIBits(
                mem,
                bmp,
                0,
                height,
                Some(dst as *mut c_void),
                &mut info,
                DIB_RGB_COLORS,
            )
        } else {
            0
        };
        let _ = SelectObject(mem, old);
        let _ = DeleteObject(HGDIOBJ(bmp.0));
        let _ = DeleteDC(mem);
        if copied == 0 {
            bail!("GetDIBits returned no rows");
        }
        let mut px = dst;
        for _ in 0..width as usize * height as usize {
            *px.add(3) = 255;
            px = px.add(4);
        }
        let _ = stride;
    }
    Ok(())
}

/// Stops and joins the duplication capture thread when its publisher returns
/// for any reason — an error used to leave the thread polling DXGI for the life
/// of the process, because only `stop()` ever set the flag it watched. It has
/// to be a flag of its own: the publisher's `stop` also gates the WGC and
/// PrintWindow rungs the caller falls back to, and setting it here retired
/// every one of them.
struct CaptureThread {
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl Drop for CaptureThread {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn run_duplication(
    mut duplication: DeskDuplication,
    hwnd: HWND,
    view: *mut u8,
    width: u32,
    height: u32,
    frame_bytes: usize,
    stop: Arc<AtomicBool>,
    _fps: u32,
) -> Result<()> {
    wgc_debug(&format!(
        "desktop duplication enter hwnd={} {width}x{height}",
        hwnd.0 as isize
    ));
    let latest = Arc::new(Mutex::new(Vec::<u8>::with_capacity(frame_bytes)));
    let dirty = Arc::new(AtomicBool::new(false));
    let alive = Arc::new(AtomicBool::new(true));
    let capture_stop = Arc::new(AtomicBool::new(false));
    let thread_stop = capture_stop.clone();
    let capture_latest = latest.clone();
    let capture_dirty = dirty.clone();
    let capture_alive = alive.clone();
    let hwnd_raw = hwnd.0 as isize;
    let capture = thread::spawn(move || {
        let hwnd = HWND(hwnd_raw as *mut c_void);
        let mut frame = vec![0u8; frame_bytes];
        while !thread_stop.load(Ordering::Acquire) {
            let origin = window_metrics(hwnd)
                .map(|(_, _, x, y)| (x, y))
                .unwrap_or((0, 0));
            match duplication.grab(origin.0, origin.1, width, height, frame.as_mut_ptr()) {
                Ok(true) => {
                    if let Ok(mut slot) = capture_latest.lock() {
                        if slot.len() != frame_bytes {
                            slot.resize(frame_bytes, 0);
                        }
                        unsafe {
                            ptr::copy_nonoverlapping(frame.as_ptr(), slot.as_mut_ptr(), frame_bytes);
                        }
                        capture_dirty.store(true, Ordering::Release);
                    }
                }
                Ok(false) => thread::sleep(Duration::from_millis(2)),
                Err(error) => {
                    wgc_debug(&format!("desktop duplication capture: {error:#}"));
                    capture_alive.store(false, Ordering::Release);
                    break;
                }
            }
        }
    });
    // Declared after everything the thread borrowed, so it is dropped (which
    // stops and joins the thread) before any of it goes away.
    let _capture_thread = CaptureThread {
        stop: capture_stop,
        handle: Some(capture),
    };

    let period = Duration::from_millis(16);
    let mut next_emit = Instant::now();
    let mut active = 0u32;
    let mut seq = 1u32;
    let mut origin = window_metrics(hwnd)
        .map(|(_, _, x, y)| (x, y))
        .unwrap_or((0, 0));
    let mut logged_frame = false;
    let mut first_deadline = Instant::now() + Duration::from_secs(8);
    while !stop.load(Ordering::Acquire) {
        if !alive.load(Ordering::Acquire) {
            return Err(anyhow!("desktop duplication lost the output"));
        }
        let now = Instant::now();
        if now < next_emit {
            thread::sleep((next_emit - now).min(Duration::from_millis(2)));
            continue;
        }
        origin = window_metrics(hwnd)
            .map(|(_, _, x, y)| (x, y))
            .unwrap_or(origin);
        let inactive = 1 - active;
        if dirty.swap(false, Ordering::AcqRel) {
            let target = unsafe { view.add(HEADER_SIZE + inactive as usize * frame_bytes) };
            let guard = latest.lock().map_err(|_| anyhow!("latest frame poisoned"))?;
            if guard.len() >= frame_bytes {
                unsafe {
                    ptr::copy_nonoverlapping(guard.as_ptr(), target, frame_bytes);
                }
                active = inactive;
                drop(guard);
                if !logged_frame {
                    wgc_debug("first duplication frame emitted");
                    logged_frame = true;
                }
            }
        } else if !logged_frame && Instant::now() > first_deadline {
            return Err(anyhow!("desktop duplication produced no first frame"));
        }
        seq = seq.wrapping_add(1);
        if seq % 2 == 0 {
            seq += 1;
        }
        unsafe {
            (view.add(8) as *mut u32).write_volatile(seq);
            (view.add(12) as *mut u32).write_volatile(active);
            (view.add(24) as *mut i32).write_volatile(origin.0);
            (view.add(28) as *mut i32).write_volatile(origin.1);
        }
        seq = seq.wrapping_add(1);
        next_emit = Instant::now() + period;
    }
    Ok(())
}

fn run_printwindow(
    hwnd: HWND,
    view: *mut u8,
    width: u32,
    height: u32,
    frame_bytes: usize,
    stop: Arc<AtomicBool>,
    fps: u32,
) {
    wgc_debug(&format!(
        "printwindow enter hwnd={} {width}x{height}",
        hwnd.0 as isize
    ));
    let period = Duration::from_millis((1000 / fps.max(1) as u64).max(1));
    let mut next_emit = Instant::now();
    let mut active = 0u32;
    let mut seq = 1u32;
    let stride = width as usize * 4;
    let mut logged_error = false;
    let mut logged_frame = false;
    let surface = match CaptureSurface::new(hwnd, width, height) {
        Ok(surface) => surface,
        Err(error) => {
            wgc_debug(&format!("capture surface unavailable: {error:#}"));
            return;
        }
    };
    let mut origin = window_metrics(hwnd)
        .map(|(_, _, x, y)| (x, y))
        .unwrap_or((0, 0));
    while !stop.load(Ordering::Acquire) {
        let now = Instant::now();
        if now < next_emit {
            thread::sleep((next_emit - now).min(Duration::from_millis(16)));
            continue;
        }
        origin = window_metrics(hwnd)
            .map(|(_, _, x, y)| (x, y))
            .unwrap_or(origin);
        let inactive = 1 - active;
        let buffer = unsafe { view.add(HEADER_SIZE + inactive as usize * frame_bytes) };
        if let Err(error) = surface.capture(buffer) {
            if !logged_error {
                wgc_debug(&format!("printwindow error: {error:#}"));
                logged_error = true;
            }
            thread::sleep(Duration::from_millis(20));
            continue;
        }
        if !logged_frame {
            wgc_debug("first frame emitted");
            logged_frame = true;
        }
        seq = seq.wrapping_add(1);
        if seq % 2 == 0 {
            seq += 1;
        }
        // Publish the buffer that was just written, not the one being retired:
        // the flip has to happen before the header write or every frame seen by
        // the consumer is one behind (and the first frame is the zeroed one).
        active = inactive;
        unsafe {
            (view.add(8) as *mut u32).write_volatile(seq);
            (view.add(12) as *mut u32).write_volatile(active);
            (view.add(24) as *mut i32).write_volatile(origin.0);
            (view.add(28) as *mut i32).write_volatile(origin.1);
        }
        seq = seq.wrapping_add(1);
        next_emit = Instant::now() + period;
    }
    let _ = stride;
}

// A two-level texture lets the GPU combine each 2x2 block before readback.
// The source dimensions are fixed for the lifetime of a desktop stream.
struct HalfSize {
    texture: ID3D11Texture2D,
    view: windows::Win32::Graphics::Direct3D11::ID3D11ShaderResourceView,
}

impl HalfSize {
    fn new(device: &ID3D11Device, mut desc: D3D11_TEXTURE2D_DESC) -> Result<Self> {
        use windows::Win32::Graphics::Direct3D11::{
            D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE,
            D3D11_RESOURCE_MISC_GENERATE_MIPS, D3D11_USAGE_DEFAULT,
        };
        desc.MipLevels = 2;
        desc.Usage = D3D11_USAGE_DEFAULT;
        desc.BindFlags = (D3D11_BIND_RENDER_TARGET | D3D11_BIND_SHADER_RESOURCE).0 as u32;
        desc.MiscFlags = D3D11_RESOURCE_MISC_GENERATE_MIPS.0 as u32;
        desc.CPUAccessFlags = 0;
        let mut texture = None;
        let mut view = None;
        unsafe {
            device.CreateTexture2D(&desc, None, Some(&mut texture))?;
            let texture = texture.context("missing mip texture")?;
            device.CreateShaderResourceView(&texture, None, Some(&mut view))?;
            Ok(Self { texture, view: view.context("missing mip view")? })
        }
    }
}

struct AcquiredFrame(IDXGIOutputDuplication);

impl Drop for AcquiredFrame {
    fn drop(&mut self) {
        unsafe { let _ = self.0.ReleaseFrame(); }
    }
}

pub(crate) struct DeskDuplication {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    duplication: IDXGIOutputDuplication,
    output_rect: windows::Win32::Foundation::RECT,
    staging: Option<ID3D11Texture2D>,
    staging_size: (u32, u32, u32),
    half: Option<HalfSize>,
}

impl DeskDuplication {
    /// Duplicate the output that shows the point. A duplication is bound to one
    /// output and every pixel outside it copies as black, so a window on the
    /// second display needs that display's duplication, not the first one's.
    fn new(device: &ID3D11Device, x: i32, y: i32) -> Result<Self> {
        unsafe {
            let (output, output_rect) = Self::output_at(device, x, y)?;
            let duplication = Self::duplicate(device, &output)?;
            let context = device.GetImmediateContext().context("immediate D3D11 context")?;
            Ok(Self {
                device: device.clone(),
                context,
                duplication,
                output_rect,
                staging: None,
                staging_size: (0, 0, 0),
                half: None,
            })
        }
    }

    unsafe fn duplicate(device: &ID3D11Device, output: &IDXGIOutput) -> Result<IDXGIOutputDuplication> {
        let output1: IDXGIOutput1 = output.cast().context("cast IDXGIOutput1")?;
        output1.DuplicateOutput(device).context("DuplicateOutput")
    }

    /// The attached output containing (`x`, `y`), else the first attached one:
    /// a window can sit in the gap between two displays.
    unsafe fn output_at(
        device: &ID3D11Device,
        x: i32,
        y: i32,
    ) -> Result<(IDXGIOutput, windows::Win32::Foundation::RECT)> {
        let dxgi: IDXGIDevice = device.cast().context("cast IDXGIDevice")?;
        let adapter: IDXGIAdapter = dxgi.GetAdapter().context("DXGI adapter")?;
        let mut first: Option<(IDXGIOutput, windows::Win32::Foundation::RECT)> = None;
        for index in 0.. {
            let output = match adapter.EnumOutputs(index) {
                Ok(output) => output,
                Err(_) => break,
            };
            let desc = output.GetDesc().context("output desc")?;
            if !desc.AttachedToDesktop.as_bool() {
                continue;
            }
            let rect = desc.DesktopCoordinates;
            if first.is_none() {
                first = Some((output.clone(), rect));
            }
            if Self::contains(rect, x, y) {
                return Ok((output, rect));
            }
        }
        first.ok_or_else(|| anyhow!("no desktop-attached DXGI output"))
    }

    fn contains(rect: windows::Win32::Foundation::RECT, x: i32, y: i32) -> bool {
        x >= rect.left && x < rect.right && y >= rect.top && y < rect.bottom
    }

    /// Follow the window to another display: once its origin leaves the
    /// duplicated output, switch to the one it is on now. A switch that fails
    /// keeps the current duplication.
    unsafe fn follow(&mut self, x: i32, y: i32) {
        if Self::contains(self.output_rect, x, y) {
            return;
        }
        let Ok((output, rect)) = Self::output_at(&self.device, x, y) else {
            return;
        };
        // Distinct outputs never share a top-left corner.
        if rect.left == self.output_rect.left && rect.top == self.output_rect.top {
            return;
        }
        if let Ok(duplication) = Self::duplicate(&self.device, &output) {
            self.duplication = duplication;
            self.output_rect = rect;
        }
    }

    pub(crate) fn primary(width: i32, height: i32) -> Result<Self> {
        let device = create_device()?;
        let capture = Self::new(&device.d3d, 0, 0)?;
        let r = capture.output_rect;
        if (r.left, r.top, r.right, r.bottom) != (0, 0, width, height) {
            bail!("primary output dimensions changed");
        }
        Ok(capture)
    }

    /// The destination is one exclusively owned tightly packed BGRX slot.
    pub(crate) fn desktop_frame(&mut self, dst: &mut [u8], half: bool) -> Result<bool> {
        let w = self.output_rect.right as u32;
        let h = self.output_rect.bottom as u32;
        if dst.len() != w as usize * h as usize * 4 {
            bail!("desktop slot size mismatch");
        }
        let divisor = if half { 2 } else { 1 };
        self.acquire(0, 0, w / divisor, h / divisor, dst.as_mut_ptr(), true)
    }

    fn grab(&mut self, origin_x: i32, origin_y: i32, width: u32, height: u32, dst: *mut u8) -> Result<bool> {
        unsafe { self.follow(origin_x, origin_y) };
        self.acquire(origin_x, origin_y, width, height, dst, false)
    }

    fn acquire(
        &mut self, origin_x: i32, origin_y: i32, width: u32, height: u32, dst: *mut u8, desktop: bool,
    ) -> Result<bool> {
        unsafe {
            let timeout = if desktop { 80 } else { 1 };
            let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
            let mut resource: Option<IDXGIResource> = None;
            match self.duplication.AcquireNextFrame(timeout, &mut info, &mut resource) {
                Ok(()) => {}
                Err(error) if error.code() == DXGI_ERROR_WAIT_TIMEOUT => return Ok(false),
                Err(error) => return Err(error).context("AcquireNextFrame"),
            }
            let frame = AcquiredFrame(self.duplication.clone());
            let result = self.copy_frame(origin_x, origin_y, width, height, dst, resource, desktop, frame);
            result?;
            Ok(true)
        }
    }

    fn copy_frame(
        &mut self,
        origin_x: i32,
        origin_y: i32,
        width: u32,
        height: u32,
        dst: *mut u8,
        resource: Option<IDXGIResource>,
        desktop: bool,
        frame: AcquiredFrame,
    ) -> Result<()> {
        unsafe {
            let resource = resource.ok_or_else(|| anyhow!("duplication returned no resource"))?;
            let texture: ID3D11Texture2D = resource.cast().context("cast ID3D11Texture2D")?;
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            texture.GetDesc(&mut desc);
            let half = desktop && width * 2 == desc.Width && height * 2 == desc.Height;
            if desktop {
                if desc.Width != self.output_rect.right as u32 || desc.Height != self.output_rect.bottom as u32
                    || desc.Format != DXGI_FORMAT_B8G8R8A8_UNORM || desc.MipLevels != 1
                {
                    bail!("unsupported desktop texture");
                }
                if half && self.half.is_none() {
                    self.half = Some(HalfSize::new(&self.device, desc)?);
                }
                desc.Width = width;
                desc.Height = height;
            }
            let key = (desc.Width, desc.Height, desc.Format.0 as u32);
            if self.staging.is_none() || self.staging_size != key {
                let mut staging_desc = desc;
                staging_desc.Usage = D3D11_USAGE_STAGING;
                staging_desc.BindFlags = 0;
                staging_desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
                staging_desc.MiscFlags = 0;
                let mut staging: Option<ID3D11Texture2D> = None;
                self.device
                    .CreateTexture2D(
                        &staging_desc,
                        None,
                        Some(&mut staging as *mut Option<ID3D11Texture2D>),
                    )
                    .context("CreateTexture2D staging")?;
                self.staging = staging;
                self.staging_size = key;
            }
            let staging = self
                .staging
                .as_ref()
                .ok_or_else(|| anyhow!("staging texture unavailable"))?;
            if half {
                let mip = self.half.as_ref().context("missing half-size texture")?;
                self.context.CopySubresourceRegion(&mip.texture, 0, 0, 0, 0, &texture, 0, None);
                self.context.GenerateMips(&mip.view);
                self.context.CopySubresourceRegion(staging, 0, 0, 0, 0, &mip.texture, 1, None);
            } else {
                self.context.CopyResource(staging, &texture);
            }
            // Let the compositor prepare the next desktop while we wait for
            // the GPU readback and copy this one into the shared slot.
            drop(frame);
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.context
                .Map(
                    staging,
                    0,
                    D3D11_MAP_READ,
                    0,
                    Some(&mut mapped as *mut D3D11_MAPPED_SUBRESOURCE),
                )
                .context("Map staging")?;
            let copy = (|| -> Result<()> {
                if mapped.pData.is_null() {
                    bail!("mapped staging is null");
                }
                let pitch = mapped.RowPitch as usize;
                if desktop && pitch == width as usize * 4 {
                    ptr::copy_nonoverlapping(mapped.pData.cast::<u8>(), dst, pitch * height as usize);
                    return Ok(());
                }
                let left = origin_x - self.output_rect.left;
                let top = origin_y - self.output_rect.top;
                let src_width = desc.Width as i32;
                let src_height = desc.Height as i32;
                let swap = desc.Format == DXGI_FORMAT_R8G8B8A8_UNORM;
                if !swap && left >= 0 && top >= 0 && left + width as i32 <= src_width && top + height as i32 <= src_height {
                    for row in 0..height as usize {
                        let src_row = (mapped.pData as *const u8)
                            .add((top as usize + row) * pitch)
                            .add(left as usize * 4);
                        let out_row = (dst as *mut u8).add(row * width as usize * 4);
                        ptr::copy_nonoverlapping(src_row, out_row, width as usize * 4);
                    }
                    if desktop {
                        return Ok(()); // BGRX has no alpha channel to normalize.
                    }
                    let pixels = (dst as *mut u8).cast::<u32>();
                    for index in 0..width as usize * height as usize {
                        *pixels.add(index) |= 0xff00_0000;
                    }
                    return Ok(());
                }
                for row in 0..height as usize {
                    let sy = top + row as i32;
                    if sy < 0 || sy >= src_height {
                        ptr::write_bytes((dst as *mut u8).add(row * width as usize * 4), 0, width as usize * 4);
                        continue;
                    }
                    let src_row = (mapped.pData as *const u8).add(sy as usize * pitch);
                    let out_row = (dst as *mut u8).add(row * width as usize * 4);
                    for col in 0..width as usize {
                        let sx = left + col as i32;
                        if sx < 0 || sx >= src_width {
                            *out_row.add(col * 4) = 0;
                            *out_row.add(col * 4 + 1) = 0;
                            *out_row.add(col * 4 + 2) = 0;
                            *out_row.add(col * 4 + 3) = 255;
                            continue;
                        }
                        let px = src_row.add(sx as usize * 4);
                        if swap {
                            *out_row.add(col * 4) = *px.add(2);
                            *out_row.add(col * 4 + 1) = *px.add(1);
                            *out_row.add(col * 4 + 2) = *px;
                        } else {
                            *out_row.add(col * 4) = *px;
                            *out_row.add(col * 4 + 1) = *px.add(1);
                            *out_row.add(col * 4 + 2) = *px.add(2);
                        }
                        *out_row.add(col * 4 + 3) = 255;
                    }
                }
                Ok(())
            })();
            self.context.Unmap(staging, 0);
            copy
        }
    }
}

struct CaptureSurface {
    hwnd: HWND,
    source: HDC,
    mem: HDC,
    bitmap: windows::Win32::Graphics::Gdi::HBITMAP,
    old: HGDIOBJ,
    bits: *mut u8,
    width: u32,
    height: u32,
}

impl CaptureSurface {
    fn new(hwnd: HWND, width: u32, height: u32) -> Result<Self> {
        unsafe {
            let source = GetDC(hwnd);
            if source.is_invalid() {
                bail!("GetDC(hwnd) failed");
            }
            let mem = CreateCompatibleDC(source);
            if mem.is_invalid() {
                let _ = ReleaseDC(hwnd, source);
                bail!("CreateCompatibleDC failed");
            }
            let mut info = BITMAPINFO::default();
            info.bmiHeader = BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width as i32,
                biHeight: -(height as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            };
            let mut bits: *mut c_void = ptr::null_mut();
            let bitmap = CreateDIBSection(
                source,
                &info,
                DIB_RGB_COLORS,
                &mut bits,
                None,
                0,
            )
            .context("CreateDIBSection")?;
            if bits.is_null() {
                let _ = DeleteObject(HGDIOBJ(bitmap.0));
                let _ = DeleteDC(mem);
                let _ = ReleaseDC(hwnd, source);
                bail!("CreateDIBSection returned no pixels");
            }
            let old = SelectObject(mem, HGDIOBJ(bitmap.0));
            Ok(Self {
                hwnd,
                source,
                mem,
                bitmap,
                old,
                bits: bits as *mut u8,
                width,
                height,
            })
        }
    }

    fn capture(&self, dst: *mut u8) -> Result<()> {
        unsafe {
            let ok = PrintWindow(
                self.hwnd,
                self.mem,
                PRINT_WINDOW_FLAGS(PW_RENDERFULLCONTENT),
            );
            if !ok.as_bool() {
                bail!("PrintWindow rejected the client capture");
            }
            let bytes = self.width as usize * self.height as usize * 4;
            ptr::copy_nonoverlapping(self.bits, dst, bytes);
            let mut px = dst;
            for _ in 0..self.width as usize * self.height as usize {
                *px.add(3) = 255;
                px = px.add(4);
            }
        }
        Ok(())
    }
}

impl Drop for CaptureSurface {
    fn drop(&mut self) {
        unsafe {
            let _ = SelectObject(self.mem, self.old);
            let _ = DeleteObject(HGDIOBJ(self.bitmap.0));
            let _ = DeleteDC(self.mem);
            let _ = ReleaseDC(self.hwnd, self.source);
        }
    }
}

fn run_publisher(
    hwnd: HWND,
    fps: u32,
    path: &PathBuf,
    stop: Arc<AtomicBool>,
    ready: mpsc::Sender<Result<(PathBuf, u32, u32, i32, i32), String>>,
) -> Result<()> {
    let report = |result: Result<(PathBuf, u32, u32, i32, i32), String>| {
        let _ = ready.send(result);
    };

    let device = match create_device() {
        Ok(d) => d,
        Err(e) => {
            report(Err(format!("WGC device: {e:#}")));
            return Err(e);
        }
    };
    let interop: IGraphicsCaptureItemInterop =
        factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>().map_err(|e| anyhow!("factory: {e}"))?;
    let item: GraphicsCaptureItem = unsafe {
        match interop.CreateForWindow(hwnd) {
            Ok(item) => item,
            Err(e) => {
                report(Err(format!("WGC CreateForWindow: {e}")));
                return Err(anyhow!("WGC CreateForWindow: {e}"));
            }
        }
    };
    let size = match item.Size() {
        Ok(s) => s,
        Err(e) => {
            report(Err(format!("WGC item.Size: {e}")));
            return Err(anyhow!("WGC item.Size: {e}"));
        }
    };
    let (item_width, item_height) = (size.Width.max(1) as u32, size.Height.max(1) as u32);
    let (width, height, origin_x, origin_y) =
        window_metrics(hwnd).unwrap_or((item_width, item_height, 0, 0));
    if width > MAX_DIMENSION || height > MAX_DIMENSION || item_width > MAX_DIMENSION || item_height > MAX_DIMENSION {
        let error = anyhow!("capture size {item_width}x{item_height} exceeds {MAX_DIMENSION}");
        report(Err(error.to_string()));
        return Err(error);
    }
    let stride = width as usize * 4;
    let frame_bytes = stride * height as usize;
    let total = HEADER_SIZE + frame_bytes * 2;
    let mapping = match create_mapping(path, total) {
        Ok(m) => m,
        Err(e) => {
            report(Err(format!("shared memory: {e:#}")));
            return Err(e);
        }
    };
    let view = mapping.view;
    write_header(view, width, height, origin_x, origin_y, 0);

    match DeskDuplication::new(&device.d3d, origin_x, origin_y) {
        Ok(mut duplication) => {
            report(Ok((path.clone(), width, height, origin_x, origin_y)));
            if let Err(error) = run_duplication(
                duplication,
                hwnd,
                view,
                width,
                height,
                frame_bytes,
                stop.clone(),
                fps,
            ) {
                wgc_debug(&format!("desktop duplication stopped: {error:#}"));
            } else {
                return Ok(());
            }
        }
        Err(error) => {
            wgc_debug(&format!("desktop duplication unavailable: {error:#}"));
        }
    }

    let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
        &device.winrt,
        DirectXPixelFormat::B8G8R8A8UIntNormalized,
        2,
        size,
    )
    .map_err(|e| anyhow!("CreateFreeThreaded: {e}"))?;
    let session = pool
        .CreateCaptureSession(&item)
        .map_err(|e| anyhow!("CreateCaptureSession: {e}"))?;
    let _ = session.SetIsCursorCaptureEnabled(false);
    session.StartCapture().map_err(|e| anyhow!("StartCapture: {e}"))?;

    let mut publisher = match Publisher::new(device.d3d, item_width, item_height, width, height) {
        Ok(p) => p,
        Err(e) => {
            report(Err(format!("D3D11 staging: {e:#}")));
            return Err(e);
        }
    };

    // A frame can have a different size while the window is being resized. The
    // buffer stays at the initial size; resize triggers a fresh publisher.
    let origin = (origin_x, origin_y);
    write_header(view, width, height, origin.0, origin.1, 0);
    report(Ok((path.clone(), width, height, origin.0, origin.1)));

    // WinRT's TryGetNextFrame can block indefinitely when a child session has
    // no DWM composition output. Do not wait for WGC here: the shared-memory
    // contract is what the viewer consumes, and the screen-DC path below keeps
    // APP mode at the requested frame rate.
    let _ = session.Close();
    let _ = pool.Close();
    run_printwindow(hwnd, view, width, height, frame_bytes, stop, fps);
    return Ok(());
}

fn window_origin(hwnd: HWND) -> Option<(i32, i32)> {
    let mut rect = windows::Win32::Foundation::RECT::default();
    unsafe {
        windows::Win32::UI::WindowsAndMessaging::GetWindowRect(hwnd, &mut rect).ok()?;
    }
    Some((rect.left, rect.top))
}

fn window_metrics(hwnd: HWND) -> Option<(u32, u32, i32, i32)> {
    unsafe {
        let mut window = windows::Win32::Foundation::RECT::default();
        windows::Win32::UI::WindowsAndMessaging::GetWindowRect(hwnd, &mut window).ok()?;
        let width = (window.right - window.left).max(1) as u32;
        let height = (window.bottom - window.top).max(1) as u32;
        Some((width, height, window.left, window.top))
    }
}

fn client_metrics(hwnd: HWND) -> Option<(u32, u32, u32, u32, i32, i32)> {
    unsafe {
        let mut window = windows::Win32::Foundation::RECT::default();
        windows::Win32::UI::WindowsAndMessaging::GetWindowRect(hwnd, &mut window).ok()?;
        let mut client = windows::Win32::Foundation::RECT::default();
        windows::Win32::UI::WindowsAndMessaging::GetClientRect(hwnd, &mut client).ok()?;
        let mut origin = windows::Win32::Foundation::POINT::default();
        if !ClientToScreen(hwnd, &mut origin).as_bool() {
            return None;
        }
        let width = (client.right - client.left).max(1) as u32;
        let height = (client.bottom - client.top).max(1) as u32;
        let offset_x = (client.left - window.left).max(0) as u32;
        let offset_y = (client.top - window.top).max(0) as u32;
        Some((width, height, offset_x, offset_y, origin.x, origin.y))
    }
}

pub fn header_from_path(path: &str) -> Option<(u32, u32, i32, i32)> {
    let wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let file = CreateFileW(
            windows::core::PCWSTR(wide.as_ptr()),
            GENERIC_READ.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_NORMAL,
            None,
        )
        .ok()?;
        let mapping = CreateFileMappingW(
            file,
            None,
            PAGE_READONLY,
            0,
            HEADER_SIZE as u32,
            windows::core::PCWSTR::null(),
        )
        .ok()?;
        let _ = CloseHandle(file);
        let address = MapViewOfFile(mapping, FILE_MAP_READ, 0, 0, HEADER_SIZE);
        if address.Value.is_null() {
            let _ = CloseHandle(mapping);
            return None;
        }
        let view = address.Value as *const u8;
        let mut magic = [0u8; 8];
        ptr::copy_nonoverlapping(view, magic.as_mut_ptr(), 8);
        if &magic != MAGIC {
            let _ = UnmapViewOfFile(address);
            let _ = CloseHandle(mapping);
            return None;
        }
        let width = (view.add(16) as *const u32).read_volatile();
        let height = (view.add(20) as *const u32).read_volatile();
        let ox = (view.add(24) as *const i32).read_volatile();
        let oy = (view.add(28) as *const i32).read_volatile();
        let _ = UnmapViewOfFile(address);
        let _ = CloseHandle(mapping);
        Some((width, height, ox, oy))
    }
}


