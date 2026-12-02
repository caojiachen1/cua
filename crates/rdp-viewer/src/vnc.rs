//! Minimal RFB 3.8 client for the `cua rfb-server` running inside the child
//! session. The protocol is deliberately the same subset the old
//! `RfbClientControl` used: VNC Authentication, Raw encoding, full
//! framebuffer requests at ~15 fps. It exists so the viewer keeps a usable
//! fallback when RDP routing/flag state is inconvenient; the RDP path stays
//! the primary, lower-latency renderer.

use des::cipher::{Block, BlockCipherEncrypt, KeyInit};
use des::Des;
use std::io::{Read, Write};
use std::net::{Shutdown, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

use crate::rdp::{DirtyRect, Frame, FrameSurface, RdpEvent};

const VNC_PORT: u16 = 5901;
const REQUEST_INTERVAL: Duration = Duration::from_millis(66);

#[derive(Debug)]
pub enum VncCommand {
    Pointer { mask: u8, x: u16, y: u16 },
    Key { keysym: u32, down: bool },
    Close,
}

pub struct VncHandle {
    stop: Arc<AtomicBool>,
    input: Sender<VncCommand>,
    join: Option<thread::JoinHandle<()>>,
}

impl VncHandle {
    pub fn pointer(&self, mask: u8, x: u16, y: u16) {
        let _ = self.input.send(VncCommand::Pointer { mask, x, y });
    }

    pub fn key(&self, keysym: u32, down: bool) {
        let _ = self.input.send(VncCommand::Key { keysym, down });
    }
}

impl Drop for VncHandle {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = self.input.send(VncCommand::Close);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

type SharedStream = Arc<Mutex<Option<TcpStream>>>;

/// Make sure the child session has `cua rfb-server` listening on 5901.
/// The server is launched through Task Scheduler because it must run inside
/// the child session's desktop, not the console session.
pub fn ensure_server(session_id: u32) -> Result<()> {
    if TcpStream::connect(("127.0.0.1", VNC_PORT)).is_ok() {
        return Ok(());
    }
    let cua = crate::appfocus::find_cua_exe()
        .context("cua.exe was not found beside the viewer")?;
    crate::appfocus::launch_in_session(session_id, &cua, "rfb-server --port 5901")
        .context("launch rfb-server in child session")?;
    let deadline = std::time::Instant::now() + Duration::from_secs(6);
    while std::time::Instant::now() < deadline {
        if TcpStream::connect(("127.0.0.1", VNC_PORT)).is_ok() {
            return Ok(());
        }
        thread::sleep(Duration::from_millis(150));
    }
    bail!("rfb-server did not listen on 127.0.0.1:{VNC_PORT} within 6s")
}

pub fn spawn(events: Sender<RdpEvent>, session_id: u32) -> Result<VncHandle> {
    let stop = Arc::new(AtomicBool::new(false));
    let stream: SharedStream = Arc::new(Mutex::new(None));
    let handshaken = Arc::new(AtomicBool::new(false));
    let (input_tx, input_rx) = mpsc::channel();

    let input_stop = Arc::clone(&stop);
    let input_stream = Arc::clone(&stream);
    let input_thread = thread::Builder::new()
        .name("cua-vnc-input".to_owned())
        .spawn(move || input_loop(input_rx, input_stream, input_stop))
        .context("spawn VNC input thread")?;

    let reader_stop = Arc::clone(&stop);
    let reader_stream = Arc::clone(&stream);
    let reader_handshaken = Arc::clone(&handshaken);
    let reader_events = events.clone();
    thread::Builder::new()
        .name("cua-vnc-reader".to_owned())
        .spawn(move || {
            reader_loop(
                reader_events,
                reader_stream,
                reader_handshaken,
                reader_stop,
                session_id,
            )
        })
        .context("spawn VNC reader thread")?;

    Ok(VncHandle {
        stop,
        input: input_tx,
        join: Some(input_thread),
    })
}

fn input_loop(rx: Receiver<VncCommand>, stream: SharedStream, stop: Arc<AtomicBool>) {
    while !stop.load(Ordering::SeqCst) {
        let Ok(command) = rx.recv_timeout(Duration::from_millis(250)) else {
            continue;
        };
        match command {
            VncCommand::Pointer { mask, x, y } => {
                let _ = write_message(&stream, [5, mask, 0, 0, 0, 0, 0, 0], Some((x, y)));
            }
            VncCommand::Key { keysym, down } => {
                let mut message = [4u8, u8::from(down), 0, 0, 0, 0, 0, 0];
                message[4..8].copy_from_slice(&keysym.to_be_bytes());
                let _ = write_message(&stream, message, None);
            }
            VncCommand::Close => break,
        }
    }
}

fn write_message(stream: &SharedStream, mut bytes: [u8; 8], xy: Option<(u16, u16)>) -> Result<()> {
    if let Some((x, y)) = xy {
        bytes[2..4].copy_from_slice(&x.to_be_bytes());
        bytes[4..6].copy_from_slice(&y.to_be_bytes());
    }
    let mut guard = stream.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let Some(socket) = guard.as_mut() else {
        return Ok(());
    };
    let len = match bytes[0] {
        5 => 6,
        4 => 8,
        3 => 10,
        _ => bytes.len(),
    };
    socket.write_all(&bytes[..len]).context("write RFB message")?;
    socket.flush().ok();
    Ok(())
}

fn reader_loop(
    events: Sender<RdpEvent>,
    stream: SharedStream,
    handshaken: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    session_id: u32,
) {
    let mut seq = 0u64;
    while !stop.load(Ordering::SeqCst) {
        match connect_once(&events, &stream, &handshaken, &stop, &mut seq) {
            Ok(()) => {}
            Err(error) => {
                if !stop.load(Ordering::SeqCst) {
                    let _ = events.send(RdpEvent::VncStatus(format!("VNC: {error}")));
                    // The RFB server lives in the child session and can be
                    // closed by logoff or a crash. Old VncHelper restarted it;
                    // do the same before the next reconnect attempt.
                    if let Err(start_error) = ensure_server(session_id) {
                        let _ = events.send(RdpEvent::VncStatus(format!(
                            "VNC: {start_error:#}"
                        )));
                    }
                }
            }
        }
        handshaken.store(false, Ordering::SeqCst);
        *stream.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
        if stop.load(Ordering::SeqCst) {
            break;
        }
        thread::sleep(Duration::from_millis(1500));
    }
}

fn connect_once(
    events: &Sender<RdpEvent>,
    shared: &SharedStream,
    handshaken: &AtomicBool,
    stop: &AtomicBool,
    seq: &mut u64,
) -> Result<()> {
    let mut socket = TcpStream::connect(("127.0.0.1", VNC_PORT))
        .with_context(|| format!("connect 127.0.0.1:{VNC_PORT}"))?;
    socket.set_nodelay(true).ok();

    let (width, height) = handshake(&mut socket)?;
    *shared.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(
        socket
            .try_clone()
            .context("clone VNC socket for input")?,
    );
    handshaken.store(true, Ordering::SeqCst);
    let _ = events.send(RdpEvent::VncConnected { width, height });

    // First full request; each processed server message is followed by the next
    // incremental request.  Keeping exactly one request outstanding matters:
    // the old time-gated sender could fall through to a blocking read without
    // sending anything, which deadlocked after the first frame.
    socket.write_all(&framebuffer_request(false))?;

    let surface = Arc::new(FrameSurface::new(width, height));
    let mut bgra = vec![0u8; width as usize * height as usize * 4];

    loop {
        if stop.load(Ordering::SeqCst) {
            let _ = socket.shutdown(Shutdown::Both);
            return Ok(());
        }

        // The server sends an empty update for every request when the screen
        // is unchanged, so this stays responsive without spinning.
        let mut kind = [0u8; 1];
        socket.read_exact(&mut kind).context("read RFB message type")?;
        match kind[0] {
            0 => {
                let mut header = [0u8; 3];
                socket.read_exact(&mut header)?;
                let count = u16::from_be_bytes([header[1], header[2]]) as usize;
                let mut dirty: Option<DirtyRect> = None;
                for _ in 0..count {
                    let mut rect = [0u8; 12];
                    socket.read_exact(&mut rect)?;
                    let x = u16::from_be_bytes([rect[0], rect[1]]);
                    let y = u16::from_be_bytes([rect[2], rect[3]]);
                    let w = u16::from_be_bytes([rect[4], rect[5]]);
                    let h = u16::from_be_bytes([rect[6], rect[7]]);
                    let encoding = i32::from_be_bytes([rect[8], rect[9], rect[10], rect[11]]);
                    if encoding != 0 {
                        bail!("unsupported RFB encoding {encoding}");
                    }
                    if w == 0 || h == 0 || x as u32 + w as u32 > width as u32 || y as u32 + h as u32 > height as u32 {
                        bail!("RFB rectangle outside framebuffer");
                    }
                    let mut rgba = vec![0u8; w as usize * h as usize * 4];
                    socket.read_exact(&mut rgba)?;
                    blit_rgba(&mut bgra, width, x, y, w, h, &rgba);
                    let rect = DirtyRect {
                        left: x,
                        top: y,
                        right: x.saturating_add(w),
                        bottom: y.saturating_add(h),
                    };
                    dirty = Some(match dirty {
                        Some(current) => current.union(rect),
                        None => rect,
                    });
                }
                if let Some(dirty) = dirty {
                    surface.replace_bgra(&bgra);
                    *seq += 1;
                    let _ = events.send(RdpEvent::VncFrame(Frame {
                        surface: Arc::clone(&surface),
                        dirty: Some(dirty),
                        seq: *seq,
                        created_at: Instant::now(),
                    }));
                }
            }
            1 => {
                let mut header = [0u8; 5];
                socket.read_exact(&mut header)?;
                let count = u16::from_be_bytes([header[3], header[4]]) as usize;
                let mut colors = vec![0u8; count.saturating_mul(6)];
                socket.read_exact(&mut colors)?;
            }
            2 => {}
            3 => {
                let mut header = [0u8; 7];
                socket.read_exact(&mut header)?;
                let len = u32::from_be_bytes([header[3], header[4], header[5], header[6]]) as usize;
                if len > 1 << 20 {
                    bail!("RFB server cut text too large");
                }
                let mut text = vec![0u8; len];
                socket.read_exact(&mut text)?;
            }
            other => bail!("unknown RFB server message {other}"),
        }

        // One response is consumed; ask for the next full-screen diff.
        socket
            .write_all(&framebuffer_request(true))
            .context("request next RFB update")?;
        thread::sleep(REQUEST_INTERVAL);
    }
}

fn password_path() -> PathBuf {
    let base = std::env::var("LOCALAPPDATA")
        .or_else(|_| std::env::var("USERPROFILE"))
        .unwrap_or_else(|_| ".".into());
    PathBuf::from(base).join("cua").join("rfb-password")
}

fn load_password() -> Result<[u8; 8]> {
    let path = password_path();
    let text = std::fs::read_to_string(&path)
        .with_context(|| format!("read {}", path.display()))?;
    let bytes = hex::decode(text.trim()).context("rfb password is not hex")?;
    if bytes.len() < 8 {
        bail!("rfb password file is too short");
    }
    let mut out = [0u8; 8];
    out.copy_from_slice(&bytes[..8]);
    Ok(out)
}

/// VNC Authentication: DES-ECB(challenge), password bytes bit-reversed.
fn vnc_response(password: &[u8; 8], challenge: &[u8; 16]) -> [u8; 16] {
    let mut key = [0u8; 8];
    for i in 0..8 {
        key[i] = password[i].reverse_bits();
    }
    let cipher = Des::new_from_slice(&key).expect("DES key is 8 bytes");
    let mut out = *challenge;
    for block in out.chunks_exact_mut(8) {
        let mut b = Block::<Des>::clone_from_slice(block);
        cipher.encrypt_block(&mut b);
        block.copy_from_slice(&b);
    }
    out
}

fn handshake(socket: &mut TcpStream) -> Result<(u16, u16)> {
    let mut banner = [0u8; 12];
    socket.read_exact(&mut banner).context("read RFB banner")?;
    if !banner.starts_with(b"RFB ") {
        bail!("server did not send an RFB banner");
    }
    socket.write_all(b"RFB 003.008\n")?;

    let mut count = [0u8; 1];
    socket.read_exact(&mut count)?;
    if count[0] == 0 {
        bail!("server refused the connection");
    }
    let mut types = vec![0u8; count[0] as usize];
    socket.read_exact(&mut types)?;
    if !types.contains(&2) {
        bail!("server offers no VNC authentication");
    }
    socket.write_all(&[2])?;
    let mut challenge = [0u8; 16];
    socket.read_exact(&mut challenge)
        .context("read VNC challenge")?;
    let password = load_password()?;
    socket.write_all(&vnc_response(&password, &challenge))?;
    let mut result = [0u8; 4];
    socket.read_exact(&mut result)?;
    if u32::from_be_bytes(result) != 0 {
        bail!("VNC authentication failed");
    }
    socket.write_all(&[1])?; // shared session

    let mut head = [0u8; 4];
    socket.read_exact(&mut head)?;
    let width = u16::from_be_bytes([head[0], head[1]]);
    let height = u16::from_be_bytes([head[2], head[3]]);
    if width == 0 || height == 0 {
        bail!("server reported an empty framebuffer");
    }
    let mut pixel_format = [0u8; 16];
    socket.read_exact(&mut pixel_format)?;
    let mut name_len = [0u8; 4];
    socket.read_exact(&mut name_len)?;
    let name_len = u32::from_be_bytes(name_len) as usize;
    if name_len > 4096 {
        bail!("RFB desktop name too long");
    }
    if name_len > 0 {
        let mut name = vec![0u8; name_len];
        socket.read_exact(&mut name)?;
    }
    Ok((width, height))
}

fn framebuffer_request(incremental: bool) -> [u8; 10] {
    [
        3,
        u8::from(incremental),
        0,
        0,
        0,
        0,
        0xff,
        0xff,
        0xff,
        0xff,
    ]
}

fn blit_rgba(
    bgra: &mut [u8],
    width: u16,
    x: u16,
    y: u16,
    w: u16,
    h: u16,
    rgba: &[u8],
) {
    let stride = width as usize * 4;
    for row in 0..h as usize {
        let src_base = row * w as usize * 4;
        let dst_base = (y as usize + row) * stride + x as usize * 4;
        for col in 0..w as usize {
            let src = src_base + col * 4;
            let dst = dst_base + col * 4;
            bgra[dst] = rgba[src + 2];
            bgra[dst + 1] = rgba[src + 1];
            bgra[dst + 2] = rgba[src];
            bgra[dst + 3] = 255;
        }
    }
}
