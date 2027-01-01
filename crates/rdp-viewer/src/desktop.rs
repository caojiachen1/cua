//! Event-driven local video. The RDP surface stays current for instant fallback.
#[path = "../../../src/desktop_frames.rs"]
mod frames;
use anyhow::{ensure, Context, Result};
use std::io::{Read, Write};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc, Arc,
};
use std::time::{Duration, Instant};
use windows::core::Owned;
use windows::Win32::{
    Foundation::{
        DuplicateHandle, DUPLICATE_SAME_ACCESS, HANDLE, HWND, LPARAM, WAIT_OBJECT_0, WAIT_TIMEOUT,
        WPARAM,
    },
    System::{
        Pipes::{GetNamedPipeServerProcessId, GetNamedPipeServerSessionId},
        SystemInformation::GetTickCount64,
        Threading::{GetCurrentProcess, OpenProcess, WaitForSingleObject, PROCESS_DUP_HANDLE},
    },
    UI::WindowsAndMessaging::PostMessageW,
};

fn connect(session: u32, width: u16, height: u16) -> Result<(OwnedHandle, OwnedHandle)> {
    let pipe = crate::appfocus::agent_pipe()?;
    let mut client = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(pipe)?;
    let handle = HANDLE(client.as_raw_handle());
    let (mut pid, mut sid) = (0, 0);
    unsafe {
        GetNamedPipeServerProcessId(handle, &mut pid)?;
        GetNamedPipeServerSessionId(handle, &mut sid)?;
    }
    ensure!(sid == session && session != 0, "child session changed");
    let process = unsafe { Owned::new(OpenProcess(PROCESS_DUP_HANDLE, false, pid)?) };
    let request = serde_json::json!({"op":"desktop_stream_v1","width":width,"height":height});
    client.write_all(request.to_string().as_bytes())?;
    let mut buf = [0; 4096];
    let n = client.read(&mut buf)?;
    let response: serde_json::Value = serde_json::from_slice(&buf[..n])?;
    ensure!(
        response["ok"] == true,
        "desktop stream unavailable: {}",
        response["error"]
    );
    let duplicate = |key: &str| -> Result<OwnedHandle> {
        let raw = response[key].as_u64().context("missing stream handle")?;
        ensure!(raw > 0 && raw <= u32::MAX as u64, "invalid stream handle");
        let mut local = HANDLE::default();
        unsafe {
            DuplicateHandle(
                *process,
                HANDLE(raw as _),
                GetCurrentProcess(),
                &mut local,
                0,
                false,
                DUPLICATE_SAME_ACCESS,
            )?;
            Ok(OwnedHandle::from_raw_handle(local.0))
        }
    };
    Ok((duplicate("section")?, duplicate("event")?))
}

struct Stream {
    frames: frames::Frames,
    slot: usize,
    beat: u32,
    at: Instant,
    ready: bool,
}
impl Drop for Stream {
    fn drop(&mut self) {
        self.frames
            .header()
            .consumer
            .store(u32::MAX, Ordering::Release);
    }
}

struct Watch {
    stop: Arc<AtomicBool>,
    pending: Arc<AtomicBool>,
    rx: mpsc::Receiver<Result<OwnedHandle>>,
}
impl Drop for Watch {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
    }
}

#[derive(Default)]
pub struct Desktop {
    target: Option<(u32, u16, u16)>,
    watch: Option<Watch>,
    stream: Option<Stream>,
    retry: Option<Instant>,
}

impl Desktop {
    pub fn active(&self) -> bool {
        self.stream.as_ref().is_some_and(|s| s.ready)
    }
    pub fn request_half(&self, half: bool) {
        if let Some(stream) = &self.stream {
            stream
                .frames
                .header()
                .request_half
                .store(half as u32, Ordering::Release);
        }
    }
    pub fn pixels(&self) -> Option<(&[u8], u32)> {
        let stream = self.stream.as_ref().filter(|s| s.ready)?;
        // Borrowing self prevents exchanging this slot until painting returns.
        let pixels = unsafe { stream.frames.pixels(stream.slot) };
        if stream.frames.header().half[stream.slot].load(Ordering::Relaxed) == 1 {
            Some((&pixels[..pixels.len() / 4], 2))
        } else {
            Some((pixels, 1))
        }
    }
    pub fn frame_age_ms(&self) -> Option<u64> {
        let stream = self.stream.as_ref().filter(|s| s.ready)?;
        let published = stream.frames.header().published_ms[stream.slot].load(Ordering::Relaxed);
        Some(
            (unsafe { GetTickCount64() } as u32)
                .wrapping_sub(published)
                .into(),
        )
    }
    pub fn capture_us(&self) -> Option<u32> {
        self.stream
            .as_ref()
            .map(|s| s.frames.header().capture_us.load(Ordering::Relaxed))
    }
    pub fn stop(&mut self) {
        self.watch = None;
        self.stream = None;
        self.target = None;
        self.retry = None;
    }
    pub fn update(&mut self, hwnd: HWND, target: Option<(u32, u16, u16)>) -> bool {
        let active = self.active();
        if self.target != target {
            self.stop();
            self.target = target;
        }
        let Some((session, w, h)) = target else {
            return active;
        };
        if self.retry.is_some_and(|t| Instant::now() < t) {
            return false;
        }
        match self.poll(hwnd.0 as isize, session, w, h) {
            Ok(changed) => changed || active != self.active(),
            Err(e) => {
                tracing::debug!(%e, "using RDP video");
                self.watch = None;
                self.stream = None;
                self.retry = Some(Instant::now() + Duration::from_secs(2));
                active
            }
        }
    }
    fn poll(&mut self, hwnd: isize, session: u32, w: u16, h: u16) -> Result<bool> {
        let bytes = frames::frame_size(w.into(), h.into())?;
        if self.watch.is_none() {
            let (tx, rx) = mpsc::channel();
            let stop = Arc::new(AtomicBool::new(false));
            let pending = Arc::new(AtomicBool::new(false));
            let watch = Watch {
                rx,
                stop: stop.clone(),
                pending: pending.clone(),
            };
            std::thread::Builder::new()
                .name("desktop-ready".into())
                .spawn(move || {
                    let (section, event) = match connect(session, w, h) {
                        Ok(pair) => pair,
                        Err(e) => {
                            let _ = tx.send(Err(e));
                            return;
                        }
                    };
                    if tx.send(Ok(section)).is_err() {
                        return;
                    }
                    while !stop.load(Ordering::Acquire) {
                        match unsafe { WaitForSingleObject(HANDLE(event.as_raw_handle()), 100) } {
                            WAIT_TIMEOUT => continue,
                            WAIT_OBJECT_0 => {}
                            _ => break,
                        }
                        if !stop.load(Ordering::Acquire) && !pending.swap(true, Ordering::AcqRel) {
                            let _ = unsafe {
                                PostMessageW(
                                    HWND(hwnd as _),
                                    crate::rdp::WM_APP_FRAME,
                                    WPARAM(0),
                                    LPARAM(0),
                                )
                            };
                        }
                    }
                })?;
            self.watch = Some(watch);
        }
        let watch = self.watch.as_ref().unwrap();
        watch.pending.store(false, Ordering::Release);
        if self.stream.is_none() {
            let section = match watch.rx.try_recv() {
                Ok(r) => r?,
                Err(mpsc::TryRecvError::Empty) => return Ok(false),
                Err(e) => return Err(e.into()),
            };
            self.stream = Some(Stream {
                frames: frames::Frames::map(HANDLE(section.as_raw_handle()), bytes)?,
                slot: 2,
                beat: 0,
                at: Instant::now(),
                ready: false,
            });
        }
        let stream = self.stream.as_mut().unwrap();
        let header = stream.frames.header();
        let beat = header.heartbeat.load(Ordering::Acquire);
        if beat != stream.beat {
            stream.at = Instant::now();
            stream.beat = beat;
        }
        ensure!(
            header.closed.load(Ordering::Acquire) == 0
                && stream.at.elapsed() < Duration::from_millis(350),
            "desktop capture interrupted"
        );
        header.consumer.fetch_add(1, Ordering::Release);
        let Some(index) = header.take(stream.slot) else {
            return Ok(false);
        };
        stream.slot = index;
        stream.ready = true;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows::Win32::System::Memory::{CreateFileMappingW, PAGE_READWRITE};

    #[test]
    fn interrupted_or_hidden_stream_releases_the_reader() {
        for hidden in [false, true] {
            let bytes = frames::frame_size(8, 8).unwrap();
            let section = unsafe {
                Owned::new(
                    CreateFileMappingW(
                        INVALID_HANDLE_VALUE,
                        None,
                        PAGE_READWRITE,
                        0,
                        (frames::HEADER + 3 * bytes) as u32,
                        PCWSTR::null(),
                    )
                    .unwrap(),
                )
            };
            let source = frames::Frames::map(*section, bytes).unwrap();
            let header = source.header();
            header.publish(1);
            let target = Some((1, 8, 8));
            let mut desktop = Desktop {
                target,
                watch: Some(Watch {
                    stop: Default::default(),
                    pending: Default::default(),
                    rx: mpsc::channel().1,
                }),
                stream: Some(Stream {
                    frames: frames::Frames::map(*section, bytes).unwrap(),
                    slot: 2,
                    beat: 0,
                    at: Instant::now(),
                    ready: false,
                }),
                ..Default::default()
            };
            assert!(desktop.update(HWND::default(), target));
            assert_eq!(desktop.pixels().unwrap().0.len(), bytes);
            desktop.request_half(true);
            assert_eq!(header.request_half.load(Ordering::Acquire), 1);
            assert_eq!(desktop.pixels().unwrap().1, 1);
            header.half[0].store(1, Ordering::Relaxed);
            header.publish(0);
            assert!(desktop.update(HWND::default(), target));
            assert_eq!(desktop.pixels().unwrap().0.len(), bytes / 4);
            assert_eq!(desktop.pixels().unwrap().1, 2);
            desktop.stream.as_mut().unwrap().at -= Duration::from_secs(1);
            assert!(desktop.update(HWND::default(), if hidden { None } else { target }));
            assert!(desktop.pixels().is_none());
            assert_eq!(header.consumer.load(Ordering::Acquire), u32::MAX);
            assert_eq!(desktop.retry.is_some(), !hidden);
        }
    }
}
