use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use ironrdp_connector::sspi::{NetworkRequest, Result as SspiResult};
use ironrdp_connector::{
    BitmapConfig, ClientConnector, ClientConnectorState, Config, ConnectionResult, Credentials, DesktopSize,
    ServerName,
};
use ironrdp_dvc::DrdynvcClient;
use ironrdp_egfx::client::{BitmapUpdate, GraphicsPipelineClient, GraphicsPipelineHandler};
use ironrdp_egfx::pdu::CapabilitySet;
use ironrdp_egfx::decode::{H264Decoder, OpenH264Decoder};
use ironrdp_pdu::geometry::InclusiveRectangle;
use ironrdp_pdu::nego::SecurityProtocol;
use ironrdp_graphics::image_processing::PixelFormat;
use ironrdp_pdu::gcc::{ConnectionType, KeyboardType};
use ironrdp_pdu::input::fast_path::{FastPathInput, FastPathInputEvent};
use ironrdp_pdu::rdp::capability_sets::{
    MajorPlatformType, RailSupportLevel, client_codecs_capabilities,
};
use ironrdp_pdu::rdp::client_info::PerformanceFlags;
use ironrdp_session::image::DecodedImage;
use ironrdp_session::{ActiveStageBuilder, ActiveStageOutput};
use native_tls::TlsConnector;
use tracing::{debug, error, info, warn};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

pub const WM_APP_FRAME: u32 = 0x8000 + 1;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RdpCodec {
    /// EGFX H.264 4:4:4: sharp text, around 27 fps on this transport.
    #[default]
    Clear,
    /// Bitmap RemoteFX: about 60 fps, but visibly lossy.
    Smooth,
}

impl RdpCodec {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "clear" | "h264" | "h264-444" => Some(Self::Clear),
            "smooth" | "rfx" | "remotefx" => Some(Self::Smooth),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Clear => "clear",
            Self::Smooth => "smooth",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Clear => "H.264 4:4:4",
            Self::Smooth => "RemoteFX",
        }
    }
}

use crate::childsession::{ChildCredential, PipeCloser, PipeStream};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DirtyRect {
    pub left: u16,
    pub top: u16,
    pub right: u16,
    pub bottom: u16,
}

impl DirtyRect {
    pub fn width(self) -> u16 {
        self.right.saturating_sub(self.left)
    }

    pub fn height(self) -> u16 {
        self.bottom.saturating_sub(self.top)
    }

    pub fn union(self, other: DirtyRect) -> DirtyRect {
        if self.width() == 0 || self.height() == 0 {
            return other;
        }
        if other.width() == 0 || other.height() == 0 {
            return self;
        }
        DirtyRect {
            left: self.left.min(other.left),
            top: self.top.min(other.top),
            right: self.right.max(other.right),
            bottom: self.bottom.max(other.bottom),
        }
    }
}

/// The single surface shared by the RDP thread and the window. The protocol
/// thread copies only damaged rectangles into it; the UI paints directly from
/// it without cloning the whole framebuffer every frame.
#[derive(Debug)]
pub struct FrameSurface {
    pub width: u16,
    pub height: u16,
    pixels: Mutex<Vec<u8>>,
    input_latency_us: AtomicU64,
    bitmap_copy_us: AtomicU64,
}

impl FrameSurface {
    pub fn new(width: u16, height: u16) -> Self {
        Self {
            width,
            height,
            pixels: Mutex::new(vec![0; width as usize * height as usize * 4]),
            input_latency_us: AtomicU64::new(0),
            bitmap_copy_us: AtomicU64::new(0),
        }
    }

    pub fn note_input_latency(&self, micros: u64) {
        self.input_latency_us.store(micros, Ordering::Relaxed);
    }

    pub fn input_latency_us(&self) -> u64 {
        self.input_latency_us.load(Ordering::Relaxed)
    }

    pub fn note_bitmap_copy(&self, micros: u64) {
        self.bitmap_copy_us.store(micros, Ordering::Relaxed);
    }

    pub fn bitmap_copy_us(&self) -> u64 {
        self.bitmap_copy_us.load(Ordering::Relaxed)
    }

    pub fn pixels(&self) -> std::sync::MutexGuard<'_, Vec<u8>> {
        self.pixels.lock().unwrap()
    }

    /// Publish a whole BGRA frame. Used by the RFB fallback path, whose
    /// protocol delivers complete raw rectangles rather than RDP-style
    /// incremental surface updates.
    pub fn replace_bgra(&self, source: &[u8]) {
        let mut pixels = self.pixels.lock().unwrap();
        if pixels.len() == source.len() {
            pixels.copy_from_slice(source);
        }
    }

    fn apply(&self, source: &[u8], rect: DirtyRect) {
        let width = self.width as usize;
        let left = rect.left as usize;
        let right = rect.right as usize;
        let top = rect.top as usize;
        let bottom = rect.bottom as usize;
        if right <= left || bottom <= top || right > width {
            return;
        }
        let mut pixels = self.pixels.lock().unwrap();
        let row_bytes = (right - left) * 4;
        for row in top..bottom {
            let src_offset = (row * width + left) * 4;
            let dst_offset = src_offset;
            pixels[dst_offset..dst_offset + row_bytes]
                .copy_from_slice(&source[src_offset..src_offset + row_bytes]);
        }
    }
}

#[derive(Debug, Default)]
struct GfxShared {
    surface: Mutex<Option<Arc<FrameSurface>>>,
    dirty: Mutex<Option<DirtyRect>>,
    active: AtomicBool,
    avc420: AtomicBool,
    avc444: AtomicBool,
    decoded: std::sync::atomic::AtomicU64,
    logged: AtomicBool,
}

impl GfxShared {
    fn take_dirty(&self) -> Option<DirtyRect> {
        self.dirty.lock().ok().and_then(|mut slot| slot.take())
    }
}

/// Bridges the EGFX dynamic channel into the same framebuffer the legacy
/// bitmap path paints. Without this bridge the pipeline negotiates H.264 and
/// then drops every decoded frame, which looks like a stalled screen.
struct GfxBridge {
    shared: Arc<GfxShared>,
    h264: bool,
}

impl GraphicsPipelineHandler for GfxBridge {
    fn on_capabilities_confirmed(&mut self, caps: &CapabilitySet) {
        self.shared.avc420.store(self.h264, Ordering::Release);
        let avc444 = matches!(
            caps,
            CapabilitySet::V10_7 { .. }
                | CapabilitySet::V10_6 { .. }
                | CapabilitySet::V10_5 { .. }
                | CapabilitySet::V10_4 { .. }
                | CapabilitySet::V10_3 { .. }
                | CapabilitySet::V10_2 { .. }
                | CapabilitySet::V10_1 { .. }
                | CapabilitySet::V10 { .. }
        );
        self.shared.avc444.store(avc444 && self.h264, Ordering::Release);
        self.shared.active.store(true, Ordering::Release);
        info!(avc420 = self.h264, avc444, "EGFX capabilities confirmed");
    }

    fn on_surface_created(&mut self, _surface: &ironrdp_egfx::client::Surface) {}

    fn on_surface_mapped(&mut self, _surface_id: u16, _x: u32, _y: u32) {}

    fn on_frame_complete(&mut self, _frame_id: u32) {}

    fn on_bitmap_updated(&mut self, update: &BitmapUpdate) {
        if update.data.is_empty() || update.width == 0 || update.height == 0 {
            return;
        }
        let count = self.shared.decoded.fetch_add(1, Ordering::Relaxed) + 1;
        if !self.shared.logged.swap(true, Ordering::Relaxed) {
            info!(count, width = update.width, height = update.height, "first decoded bitmap");
        }
        let Some(surface) = self
            .shared
            .surface
            .lock()
            .ok()
            .and_then(|slot| slot.clone())
        else {
            return;
        };
        let dest = &update.destination_rectangle;
        let left = usize::from(dest.left).min(usize::from(surface.width));
        let top = usize::from(dest.top).min(usize::from(surface.height));
        let dst_w = usize::from(dest.right.saturating_sub(dest.left));
        let dst_h = usize::from(dest.bottom.saturating_sub(dest.top));
        let copy_w = dst_w
            .min(usize::from(update.width))
            .min(usize::from(surface.width).saturating_sub(left));
        let copy_h = dst_h
            .min(usize::from(update.height))
            .min(usize::from(surface.height).saturating_sub(top));
        if copy_w == 0 || copy_h == 0 {
            return;
        }
        let src_stride = usize::from(update.width) * 4;
        let dst_stride = usize::from(surface.width) * 4;
        let copy_started = Instant::now();
        let mut pixels = surface.pixels();
        // EGFX hands us RGBA; the shared surface and the GDI blit are BGRA.
        // Convert four bytes at a time through u32: the byte-at-a-time loop
        // below is the hot path for full-screen H.264 updates.
        for row in 0..copy_h {
            let src = row * src_stride;
            let dst = (top + row) * dst_stride + left * 4;
            let src_row = &update.data[src..src + copy_w * 4];
            let dst_row = &mut pixels[dst..dst + copy_w * 4];
            for (s, d) in src_row.chunks_exact(4).zip(dst_row.chunks_exact_mut(4)) {
                let rgba = u32::from_le_bytes([s[0], s[1], s[2], s[3]]);
                let bgra = 0xFF00_0000
                    | (rgba & 0x0000_FF00)
                    | ((rgba & 0x00FF_0000) >> 16)
                    | ((rgba & 0x0000_00FF) << 16);
                d.copy_from_slice(&bgra.to_le_bytes());
            }
        }
        drop(pixels);
        surface.note_bitmap_copy(copy_started.elapsed().as_micros() as u64);
        let rect = DirtyRect {
            left: dest.left,
            top: dest.top,
            right: dest.left.saturating_add(copy_w as u16),
            bottom: dest.top.saturating_add(copy_h as u16),
        };
        if let Ok(mut pending) = self.shared.dirty.lock() {
            *pending = Some(match *pending {
                Some(previous) => previous.union(rect),
                None => rect,
            });
        }
    }
}

#[derive(Clone, Debug)]
pub struct Frame {
    pub surface: Arc<FrameSurface>,
    pub dirty: Option<DirtyRect>,
    pub seq: u64,
    pub created_at: Instant,
}

impl Frame {
    pub fn width(&self) -> u16 {
        self.surface.width
    }

    pub fn height(&self) -> u16 {
        self.surface.height
    }
}

#[derive(Clone, Debug)]
pub struct FocusRect {
    pub hwnd: isize,
    pub left: u16,
    pub top: u16,
    pub width: u16,
    pub height: u16,
    pub title: String,
    pub process: String,
}

#[derive(Debug)]
pub enum RdpEvent {
    Status(String),
    Connected { width: u16, height: u16 },
    GfxStatus {
        active: bool,
        avc420: bool,
        avc444: bool,
    },
    Frame(Frame),
    PointerDefault,
    PointerHidden,
    PointerPosition { x: u16, y: u16 },
    PointerBitmap(Arc<ironrdp_graphics::pointer::DecodedPointer>),
    AppFocus(Option<FocusRect>),
    AppFocusError(String),
    ChildStarted(Result<u32, String>),
    AgentReady(Result<String, String>),
    VncConnected { width: u16, height: u16 },
    VncFrame(Frame),
    VncStatus(String),
    AgentCursor { x: i32, y: i32, click: bool },
    WgcStart {
        request: u64,
        hwnd: isize,
        result: Result<(String, u32, u32, i32, i32), String>,
    },
    Error(String),
    Disconnected,
}

#[derive(Debug)]
pub enum InputCommand {
    Events {
        events: Vec<FastPathInputEvent>,
        queued_at: Instant,
    },
    Close,
}

pub struct RdpHandle {
    pub stop: Arc<AtomicBool>,
    pub input: Sender<InputCommand>,
    pub join: thread::JoinHandle<()>,
}

pub fn spawn(
    pipe: PipeStream,
    closer: PipeCloser,
    events: Sender<RdpEvent>,
    width: u16,
    height: u16,
    scale_factor: u32,
    credential: ChildCredential,
    codec: RdpCodec,
    frame_notify: isize,
) -> Result<RdpHandle> {
    let stop = Arc::new(AtomicBool::new(false));
    let session_stop = Arc::clone(&stop);
    let (input_tx, input_rx) = mpsc::channel();

    let join = thread::Builder::new()
        .name("rdp-session".to_owned())
        .spawn(move || {
            if let Err(error) = run_session(
                pipe,
                closer,
                events.clone(),
                input_rx,
                width,
                height,
                scale_factor,
                credential,
                codec,
                session_stop,
                frame_notify,
            ) {
                error!("RDP session failed: {error:#}");
                let _ = events.send(RdpEvent::Error(format!("{error:#}")));
            }
            let _ = events.send(RdpEvent::Disconnected);
        })
        .context("spawn RDP session thread")?;

    Ok(RdpHandle {
        stop,
        input: input_tx,
        join,
    })
}

fn notify_frame(hwnd: isize) {
    if hwnd != 0 {
        let _ = unsafe { PostMessageW(HWND(hwnd as *mut std::ffi::c_void), WM_APP_FRAME, WPARAM(0), LPARAM(0)) };
    }
}

fn run_session(
    pipe: PipeStream,
    closer: PipeCloser,
    events: Sender<RdpEvent>,
    input_rx: Receiver<InputCommand>,
    width: u16,
    height: u16,
    scale_factor: u32,
    credential: ChildCredential,
    codec: RdpCodec,
    stop: Arc<AtomicBool>,
    frame_notify: isize,
) -> Result<()> {
    let _ = events.send(RdpEvent::Status(
        "Negotiating local child session".to_owned(),
    ));

    let config = make_config(width, height, scale_factor, credential);
    let client_addr = SocketAddr::from(([127, 0, 0, 1], 0));

    let tls = TlsConnector::builder()
        .danger_accept_invalid_certs(true)
        .danger_accept_invalid_hostnames(true)
        .min_protocol_version(Some(native_tls::Protocol::Tlsv12))
        .max_protocol_version(Some(native_tls::Protocol::Tlsv12))
        .build()
        .context("build TLS connector")?;
    let tls_stream = tls
        .connect("localhost", pipe)
        .map_err(|error| anyhow::anyhow!("TLS handshake with child session failed: {error}"))?;
    info!("TLS Established with child session transport");

    let cert_der = tls_stream
        .peer_certificate()
        .context("read TLS peer certificate")?
        .context("child session transport did not present a certificate")?
        .to_der()
        .context("encode TLS peer certificate")?;
    let (_, parsed_cert) =
        x509_parser::parse_x509_certificate(&cert_der).map_err(|error| anyhow::anyhow!("parse TLS peer certificate: {error}"))?;
    let server_public_key = parsed_cert.public_key().subject_public_key.data.to_vec();
    info!(
        bytes = server_public_key.len(),
        "TLS peer public key extracted"
    );

    let mut framed = ironrdp_blocking::Framed::new(LoggedStream { inner: tls_stream });
    // Clear mode keeps the EGFX H.264 4:4:4 path: roughly 27 fps, but the only
    // path that keeps text genuinely sharp. Smooth mode deliberately skips
    // EGFX and uses bitmap RemoteFX for 60 fps; it stays available because
    // motion tracking is materially better even though the image is lossy.
    let use_egfx = codec == RdpCodec::Clear;
    let h264: Option<Box<dyn H264Decoder>> = if use_egfx {
        match OpenH264Decoder::new() {
            Ok(decoder) => Some(Box::new(decoder)),
            Err(error) => {
                warn!("H.264 decoder unavailable, EGFX will fall back to other codecs: {error}");
                None
            }
        }
    } else {
        None
    };
    // EGFX only works when its processor is registered before the connection.
    // Advertising SUPPORT_DYN_VC_GFX_PROTOCOL without it makes the server route
    // graphics into a channel the client never handles.
    let has_h264 = h264.is_some();
    let gfx_shared = Arc::new(GfxShared::default());
    let gfx = GraphicsPipelineClient::new(
        Box::new(GfxBridge {
            shared: Arc::clone(&gfx_shared),
            h264: has_h264,
        }),
        h264,
    );
    let drdynvc = DrdynvcClient::new().with_dynamic_channel(gfx);
    let mut connector = ClientConnector::new(config, client_addr);
    if use_egfx {
        connector = connector.with_static_channel(drdynvc);
    }
    connector.state = ClientConnectorState::EnhancedSecurityUpgrade {
        selected_protocol: SecurityProtocol::HYBRID,
    };

    let should_upgrade = ironrdp_blocking::skip_connect_begin(&mut connector);
    let upgraded = ironrdp_blocking::mark_as_upgraded(should_upgrade, &mut connector);
    let initial = ironrdp_blocking::connect_finalize(
        upgraded,
        connector,
        &mut framed,
        &mut NoNetworkClient,
        ServerName::new("localhost"),
        server_public_key,
        None,
    )
    .context("RDP connect_finalize over TLS")?
    .into_connected()
    .context("RDP connection outcome")?;

    let ConnectionResult {
        io_channel_id,
        user_channel_id,
        message_channel_id,
        share_id,
        static_channels,
        desktop_size,
        enable_server_pointer,
        pointer_software_rendering,
        compression_type,
        ..
    } = initial;

    info!(
        width = desktop_size.width,
        height = desktop_size.height,
        "RDP child session connected"
    );
    closer.set_read_timeout(Duration::from_millis(2));

    // RDP clients announce the keyboard toggle state and input-focus before
    // any pointer/keyboard event. Without this first synchronize PDU some
    // servers leave the input channel "cold" and silently drop mouse buttons.
    {
        use ironrdp_pdu::input::fast_path::SynchronizeFlags;
        let sync = FastPathInput::new(vec![FastPathInputEvent::SyncEvent(
            SynchronizeFlags::empty(),
        )])
        .context("build input synchronize")?;
        let bytes = ironrdp_core::encode_vec(&sync).context("encode input synchronize")?;
        framed.write_all(&bytes).context("write input synchronize")?;
    }

    let mut image = DecodedImage::new(
        PixelFormat::BgrA32,
        desktop_size.width,
        desktop_size.height,
    );
    let mut active_stage = ActiveStageBuilder {
        static_channels,
        user_channel_id,
        io_channel_id,
        message_channel_id,
        share_id,
        compression_type,
        enable_server_pointer,
        pointer_software_rendering,
    }
    .build();

    let _ = (&closer, &stop);

    let _ = events.send(RdpEvent::Connected {
        width: desktop_size.width,
        height: desktop_size.height,
    });

    let mut seq = 0u64;
    let mut gfx_reported = false;
    let mut last_frame = Instant::now() - Duration::from_secs(1);
    let surface = Arc::new(FrameSurface::new(desktop_size.width, desktop_size.height));
    if let Ok(mut slot) = gfx_shared.surface.lock() {
        *slot = Some(Arc::clone(&surface));
    }
    let mut first_paint: Option<Instant> = None;
    let mut display_ready = false;
    let mut pending: Option<DirtyRect> = None;

    // While the server is sending the initial desktop as a series of bitmap
    // tiles, don't show a half-painted screen. Track 64x64 coverage and reveal
    // the first frame only once the surface is complete (or the grace period
    // expires, in case the server never touches an empty area).
    let tile_cols = desktop_size.width.div_ceil(64);
    let tile_rows = desktop_size.height.div_ceil(64);
    let mut covered = vec![false; tile_cols as usize * tile_rows as usize];
    let mut covered_count = 0usize;
    let tile_total = covered.len();

    loop {
        if stop.load(Ordering::SeqCst) {
            break;
        }

        if drain_input(&mut framed, &input_rx, &surface)? {
            break;
        }

        if !gfx_reported && gfx_shared.active.load(Ordering::Acquire) {
            gfx_reported = true;
            let _ = events.send(RdpEvent::GfxStatus {
                active: true,
                avc420: gfx_shared.avc420.load(Ordering::Acquire),
                avc444: gfx_shared.avc444.load(Ordering::Acquire),
            });
        }

        {
            let first_elapsed = first_paint.map_or(Duration::ZERO, |start| start.elapsed());
            let ready = first_paint.is_some()
                && ((covered_count == tile_total && first_elapsed >= Duration::from_millis(180))
                    || first_elapsed >= Duration::from_millis(800));
            if !display_ready && ready {
                display_ready = true;
                last_frame = Instant::now();
                seq = seq.wrapping_add(1);
                let _ = events.send(RdpEvent::Frame(Frame {
                    surface: Arc::clone(&surface),
                    dirty: pending.take(),
                    seq,
                    created_at: Instant::now(),
                }));
                notify_frame(frame_notify);
            } else if display_ready
                && pending.is_some()
                && last_frame.elapsed() >= Duration::from_millis(2)
            {
                last_frame = Instant::now();
                seq = seq.wrapping_add(1);
                let _ = events.send(RdpEvent::Frame(Frame {
                    surface: Arc::clone(&surface),
                    dirty: pending.take(),
                    seq,
                    created_at: Instant::now(),
                }));
                notify_frame(frame_notify);
            }
        }

        let pdu = match framed.read_pdu() {
            Ok(pdu) => pdu,
            Err(error) => {
                if stop.load(Ordering::SeqCst) {
                    break;
                }
                if error.kind() == std::io::ErrorKind::WouldBlock
                    || error.to_string().contains("pipe read timeout")
                {
                    continue;
                }
                return Err(error).context("read RDP PDU");
            }
        };
        let (action, payload) = pdu;

        let outputs = active_stage
            .process(&mut image, action, &payload, framed.last_read_at())
            .context("process RDP PDU")?;

        let mut copy_rect: Option<DirtyRect> = None;
        for output in outputs {
            match output {
                ActiveStageOutput::ResponseFrame(frame) => {
                    framed.write_all(&frame).context("write RDP response")?;
                }
                ActiveStageOutput::GraphicsUpdate(update) => {
                    let rect = normalize_rect(update, desktop_size.width, desktop_size.height);
                    if rect.width() == 0 || rect.height() == 0 {
                        continue;
                    }
                    copy_rect = Some(match copy_rect {
                        Some(previous) => previous.union(rect),
                        None => rect,
                    });
                    pending = Some(match pending {
                        Some(previous) => previous.union(rect),
                        None => rect,
                    });

                    if !display_ready {
                        let now = Instant::now();
                        if first_paint.is_none() {
                            first_paint = Some(now);
                            info!("first desktop bitmap received");
                        }
                        mark_coverage(rect, tile_cols, tile_rows, &mut covered, &mut covered_count);
                    }
                }
                ActiveStageOutput::PointerDefault => {
                    let _ = events.send(RdpEvent::PointerDefault);
                }
                ActiveStageOutput::PointerHidden => {
                    let _ = events.send(RdpEvent::PointerHidden);
                }
                ActiveStageOutput::PointerPosition { x, y } => {
                    let _ = events.send(RdpEvent::PointerPosition { x, y });
                }
                ActiveStageOutput::PointerBitmap(pointer) => {
                    let _ = events.send(RdpEvent::PointerBitmap(pointer));
                }
                ActiveStageOutput::Terminate(reason) => {
                    warn!("RDP session terminated: {reason:?}");
                    closer.close();
                    return Ok(());
                }
                _ => {}
            }
        }

        if let Some(rect) = gfx_shared.take_dirty() {
            let rect = DirtyRect {
                left: rect.left.min(desktop_size.width.saturating_sub(1)),
                top: rect.top.min(desktop_size.height.saturating_sub(1)),
                right: rect.right.min(desktop_size.width),
                bottom: rect.bottom.min(desktop_size.height),
            };
            if rect.width() > 0 && rect.height() > 0 {
                pending = Some(match pending {
                    Some(previous) => previous.union(rect),
                    None => rect,
                });
                if !display_ready {
                    let now = Instant::now();
                    if first_paint.is_none() {
                        first_paint = Some(now);
                        info!("first EGFX bitmap received");
                    }
                    mark_coverage(rect, tile_cols, tile_rows, &mut covered, &mut covered_count);
                }
            }
        }

        if let Some(rect) = copy_rect {
            surface.apply(image.data(), rect);
        }
    }

    closer.close();
    Ok(())
}

fn normalize_rect(rect: InclusiveRectangle, width: u16, height: u16) -> DirtyRect {
    let left = rect.left.min(width.saturating_sub(1));
    let top = rect.top.min(height.saturating_sub(1));
    let right = rect.right.saturating_add(1).min(width);
    let bottom = rect.bottom.saturating_add(1).min(height);
    DirtyRect {
        left,
        top,
        right: right.max(left),
        bottom: bottom.max(top),
    }
}

fn mark_coverage(
    rect: DirtyRect,
    cols: u16,
    rows: u16,
    covered: &mut [bool],
    covered_count: &mut usize,
) {
    if rect.width() == 0 || rect.height() == 0 {
        return;
    }
    let first_col = rect.left / 64;
    let last_col = (rect.right.saturating_sub(1)) / 64;
    let first_row = rect.top / 64;
    let last_row = (rect.bottom.saturating_sub(1)) / 64;
    for row in first_row..=last_row.min(rows.saturating_sub(1)) {
        for col in first_col..=last_col.min(cols.saturating_sub(1)) {
            let index = row as usize * cols as usize + col as usize;
            if !covered[index] {
                covered[index] = true;
                *covered_count += 1;
            }
        }
    }
}

fn drain_input<S>(
    framed: &mut ironrdp_blocking::Framed<S>,
    input_rx: &Receiver<InputCommand>,
    surface: &FrameSurface,
) -> Result<bool>
where
    S: std::io::Read + std::io::Write,
{
    let mut events = Vec::new();
    let mut queued_at: Option<Instant> = None;
    loop {
        match input_rx.try_recv() {
            Ok(InputCommand::Events {
                events: mut incoming,
                queued_at: incoming_queued,
            }) => {
                if incoming.is_empty() {
                    continue;
                }
                if queued_at.is_none() {
                    queued_at = Some(incoming_queued);
                }
                events.append(&mut incoming);
            }
            Ok(InputCommand::Close) => return Ok(true),
            Err(mpsc::TryRecvError::Empty) => break,
            Err(mpsc::TryRecvError::Disconnected) => return Ok(true),
        }
    }
    if events.is_empty() {
        return Ok(false);
    }
    // One PDU for the whole burst: a 4 ms mouse sample may contain several
    // moves plus a button edge, and writing them separately puts each latter
    // event behind the previous socket write.
    let input = FastPathInput::new(events)
        .map_err(|error| anyhow::anyhow!("build fast-path input: {error:?}"))?;
    let bytes = ironrdp_core::encode_vec(&input).context("encode fast-path input")?;
    framed.write_all(&bytes).context("write fast-path input")?;
    if let Some(started) = queued_at {
        surface.note_input_latency(started.elapsed().as_micros() as u64);
    }
    Ok(false)
}

struct LoggedStream<S> {
    inner: S,
}

impl<S: std::io::Read> std::io::Read for LoggedStream<S> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let read = self.inner.read(buf)?;
        if read > 0 && std::env::var_os("CUA_RDP_DUMP").is_some() {
            let prefix_len = read.min(64);
            let prefix = buf[..prefix_len]
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<Vec<_>>()
                .join("");
            debug!(len = read, prefix, "RDP plaintext read");
        }
        Ok(read)
    }
}

impl<S: std::io::Write> std::io::Write for LoggedStream<S> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if std::env::var_os("CUA_RDP_DUMP").is_some() {
            let prefix_len = buf.len().min(32);
            let prefix = buf[..prefix_len]
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<Vec<_>>()
                .join("");
            debug!(len = buf.len(), prefix, "RDP plaintext write");
        }
        self.inner.write(buf)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

fn make_config(width: u16, height: u16, scale_factor: u32, credential: ChildCredential) -> Config {
    // Advertising RemoteFX is what makes the server offer SurfaceCommands +
    // BitmapCodecs instead of legacy per-tile bitmap updates. The child-session
    // host uses the same codec, and IronRDP decodes it in-process.
    let codecs = client_codecs_capabilities(&["remotefx:on", "qoi:off"]).unwrap_or_default();
    Config {
        desktop_size: DesktopSize { width, height },
        monitor_layout: None,
        // RDP only accepts DPI values 100/140/180 for device_scale_factor. Sending
        // the UI scale (150) made the server ignore the scale request and fall back
        // to a 96-DPI child desktop. Keep the device at 100 and let the desktop
        // scale factor carry the requested 150%.
        desktop_scale_factor: scale_factor,
        // Do not advertise pixel dimensions as millimeters: the server then infers
        // a bogus physical DPI (96) instead of honoring desktop_scale_factor.
        desktop_physical_size: None,
        desktop_orientation: None,
        device_scale_factor: Some(100),
        monitor_extended_layout: None,
        relative_mouse_input: false,
        enable_tls: true,
        enable_credssp: true,
        enable_standard_rdp_security: true,
        credentials: Credentials::UsernamePassword {
            username: credential.username,
            password: credential.password,
        },
        domain: credential.domain,
        client_build: 19045,
        client_name: std::env::var("COMPUTERNAME").unwrap_or_else(|_| "CUA".to_owned()),
        keyboard_type: KeyboardType::IBM_ENHANCED,
        keyboard_subtype: 0,
        keyboard_functional_keys_count: 12,
        keyboard_layout: 0x409,
        connection_type: ConnectionType::Lan,
        ime_file_name: String::new(),
        bitmap: Some(BitmapConfig {
            lossy_compression: false,
            color_depth: 32,
            codecs,
        }),
        dig_product_id: String::new(),
        client_dir: String::new(),
        alternate_shell: String::new(),
        work_dir: String::new(),
        remote_application_mode: false,
        rail_support_level: RailSupportLevel::SUPPORTED,
        platform: MajorPlatformType::WINDOWS,
        hardware_id: None,
        request_data: None,
        autologon: true,
        enable_audio_playback: false,
        enable_audio_capture: false,
        performance_flags: PerformanceFlags::default(),
        license_cache: None,
        timezone_info: Default::default(),
        compression_type: None,
        enable_server_pointer: true,
        pointer_software_rendering: false,
        multitransport_flags: None,
        support_dyn_vc_gfx_protocol: true,
    }
}

struct NoNetworkClient;

impl ironrdp_connector::sspi::network_client::NetworkClient for NoNetworkClient {
    fn send(&self, _request: &NetworkRequest) -> SspiResult<Vec<u8>> {
        unreachable!("network client is disabled for local standard RDP security")
    }
}


