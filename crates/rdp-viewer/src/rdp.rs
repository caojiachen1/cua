use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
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
}

impl FrameSurface {
    pub fn new(width: u16, height: u16) -> Self {
        Self {
            width,
            height,
            pixels: Mutex::new(vec![0; width as usize * height as usize * 4]),
        }
    }

    pub fn pixels(&self) -> std::sync::MutexGuard<'_, Vec<u8>> {
        self.pixels.lock().unwrap()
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

#[derive(Clone, Debug)]
pub struct Frame {
    pub surface: Arc<FrameSurface>,
    pub dirty: Option<DirtyRect>,
    pub seq: u64,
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
    Frame(Frame),
    PointerDefault,
    PointerHidden,
    PointerPosition { x: u16, y: u16 },
    PointerBitmap(Arc<ironrdp_graphics::pointer::DecodedPointer>),
    AppFocus(Option<FocusRect>),
    AppFocusError(String),
    Error(String),
    Disconnected,
}

#[derive(Debug)]
pub enum InputCommand {
    Events(Vec<FastPathInputEvent>),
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
    credential: ChildCredential,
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
                credential,
                session_stop,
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

fn run_session(
    pipe: PipeStream,
    closer: PipeCloser,
    events: Sender<RdpEvent>,
    input_rx: Receiver<InputCommand>,
    width: u16,
    height: u16,
    credential: ChildCredential,
    stop: Arc<AtomicBool>,
) -> Result<()> {
    let _ = events.send(RdpEvent::Status(
        "Negotiating local child session".to_owned(),
    ));

    let config = make_config(width, height, credential);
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
    let mut connector = ClientConnector::new(config, client_addr);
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
    closer.set_read_timeout(Duration::from_millis(10));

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
    let mut last_frame = Instant::now() - Duration::from_secs(1);
    let surface = Arc::new(FrameSurface::new(desktop_size.width, desktop_size.height));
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

        if drain_input(&mut framed, &input_rx)? {
            break;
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
                }));
            } else if display_ready
                && pending.is_some()
                && last_frame.elapsed() >= Duration::from_millis(16)
            {
                last_frame = Instant::now();
                seq = seq.wrapping_add(1);
                let _ = events.send(RdpEvent::Frame(Frame {
                    surface: Arc::clone(&surface),
                    dirty: pending.take(),
                    seq,
                }));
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

fn drain_input<S>(framed: &mut ironrdp_blocking::Framed<S>, input_rx: &Receiver<InputCommand>) -> Result<bool>
where
    S: std::io::Read + std::io::Write,
{
    loop {
        match input_rx.try_recv() {
            Ok(InputCommand::Events(events)) => {
                if events.is_empty() {
                    continue;
                }
                let input = FastPathInput::new(events)
                    .map_err(|error| anyhow::anyhow!("build fast-path input: {error:?}"))?;
                let bytes = ironrdp_core::encode_vec(&input).context("encode fast-path input")?;
                framed.write_all(&bytes).context("write fast-path input")?;
            }
            Ok(InputCommand::Close) => return Ok(true),
            Err(mpsc::TryRecvError::Empty) => return Ok(false),
            Err(mpsc::TryRecvError::Disconnected) => return Ok(true),
        }
    }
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

fn make_config(width: u16, height: u16, credential: ChildCredential) -> Config {
    // Advertising RemoteFX is what makes the server offer SurfaceCommands +
    // BitmapCodecs instead of legacy per-tile bitmap updates. The child-session
    // host uses the same codec, and IronRDP decodes it in-process.
    let codecs = client_codecs_capabilities(&["remotefx:on", "qoi:off"]).unwrap_or_default();
    Config {
        desktop_size: DesktopSize { width, height },
        monitor_layout: None,
        desktop_scale_factor: 100,
        desktop_physical_size: Some((u32::from(width), u32::from(height))),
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
