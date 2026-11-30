// stream.rs — watch-only MJPEG channel over HTTP.
//
// The viewer path uses RDP/RFB, which drags a whole session along. For "let a
// second person watch this window" the useful minimum is a browser-openable
// MJPEG stream: WGC capture -> JPEG -> multipart/x-mixed-replace. No input, no
// audio, no session. It is intentionally loopback-only unless a token is set.
use anyhow::{bail, Context, Result};
use image::codecs::jpeg::JpegEncoder;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub struct Options {
    pub window: String,
    pub bind: String,
    pub port: u16,
    pub fps: u32,
    pub quality: u8,
    pub token: String,
}

const MAX_CLIENTS: usize = 4;

pub fn serve(opts: &Options) -> Result<()> {
    if opts.bind != "127.0.0.1" && opts.bind != "localhost" && opts.token.trim().is_empty() {
        bail!("binding {0} exposes the stream; pass --token or keep --bind 127.0.0.1", opts.bind);
    }
    let hwnd = crate::win::resolve_window(&opts.window)?;
    let info = crate::win::snapshot_window(hwnd)
        .ok_or_else(|| anyhow::anyhow!("cannot snapshot window '{}'", opts.window))?;
    let addr = format!("{}:{}", opts.bind, opts.port);
    let listener = TcpListener::bind(&addr).with_context(|| format!("bind {addr}"))?;
    let clients = Arc::new(AtomicUsize::new(0));
    let token = Arc::new(opts.token.clone());
    let fps = opts.fps.clamp(1, 30);
    let quality = opts.quality.clamp(30, 95);
    eprintln!(
        "[cua-stream] {} ({}) on http://{}/  {} fps, token={}",
        info.title,
        info.class,
        addr,
        fps,
        if token.is_empty() { "none" } else { "required" }
    );
    for conn in listener.incoming() {
        let Ok(conn) = conn else { continue };
        if clients.load(Ordering::SeqCst) >= MAX_CLIENTS {
            let _ = write_status(conn, 503, "too many viewers");
            continue;
        }
        clients.fetch_add(1, Ordering::SeqCst);
        let token = token.clone();
        let clients2 = clients.clone();
        let raw = hwnd.0 as isize;
        std::thread::spawn(move || {
            let _ = handle(conn, raw, fps, quality, &token);
            clients2.fetch_sub(1, Ordering::SeqCst);
        });
    }
    Ok(())
}

fn handle(mut conn: TcpStream, hwnd_raw: isize, fps: u32, quality: u8, token: &str) -> Result<()> {
    conn.set_read_timeout(Some(Duration::from_secs(3)))?;
    let mut buf = [0u8; 4096];
    let n = conn.read(&mut buf)?;
    let req = String::from_utf8_lossy(&buf[..n]);
    let path = req
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .unwrap_or("/");
    let (route, query) = path.split_once('?').unwrap_or((path, ""));
    if !token.trim().is_empty() && !query.split('&').any(|kv| kv == format!("token={token}")) {
        return write_status(conn, 403, "token required");
    }
    match route {
        "/" => {
            let src = if token.trim().is_empty() {
                "/stream.mjpg".to_string()
            } else {
                format!("/stream.mjpg?token={token}")
            };
            let html = format!(
                "<!doctype html><meta charset=utf-8><title>cua stream</title>\
                 <body style=\"margin:0;background:#111\">\
                 <img src=\"{src}\" style=\"max-width:100%;height:auto;display:block;margin:auto\">"
            );
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                html.len()
            );
            conn.write_all(head.as_bytes())?;
            conn.write_all(html.as_bytes())?;
            Ok(())
        }
        "/stream.mjpg" => stream_mjpeg(conn, hwnd_raw, fps, quality),
        _ => write_status(conn, 404, "not found"),
    }
}

fn stream_mjpeg(mut conn: TcpStream, hwnd_raw: isize, fps: u32, quality: u8) -> Result<()> {
    let hwnd = windows::Win32::Foundation::HWND(hwnd_raw as *mut _);
    conn.write_all(
        b"HTTP/1.1 200 OK\r\nContent-Type: multipart/x-mixed-replace; boundary=frame\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
    )?;
    let frame_time = Duration::from_millis(1000 / fps as u64);
    let mut next = Instant::now();
    loop {
        if let Ok(shot) = crate::capture::shot_window(hwnd, false) {
            let img = image::RgbaImage::from_raw(shot.width, shot.height, shot.rgba)
                .ok_or_else(|| anyhow::anyhow!("frame buffer has the wrong size"))?;
            let mut jpeg = Vec::new();
            let mut enc = JpegEncoder::new_with_quality(&mut jpeg, quality);
            enc.encode_image(&image::DynamicImage::ImageRgba8(img))?;
            let head = format!(
                "--frame\r\nContent-Type: image/jpeg\r\nContent-Length: {}\r\n\r\n",
                jpeg.len()
            );
            conn.write_all(head.as_bytes())?;
            conn.write_all(&jpeg)?;
            conn.write_all(b"\r\n")?;
            conn.flush()?;
        }
        next += frame_time;
        let now = Instant::now();
        if next > now {
            std::thread::sleep(next - now);
        } else {
            next = now;
        }
    }
}

fn write_status(mut conn: TcpStream, code: u16, msg: &str) -> Result<()> {
    let reason = match code {
        403 => "Forbidden",
        404 => "Not Found",
        503 => "Service Unavailable",
        _ => "OK",
    };
    let body = format!("{msg}\n");
    let head = format!(
        "HTTP/1.1 {code} {reason}\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    conn.write_all(head.as_bytes())?;
    conn.write_all(body.as_bytes())?;
    Ok(())
}
