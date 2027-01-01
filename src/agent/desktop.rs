//! Local desktop video. Only the child agent captures its own active desktop.
//! The viewer duplicates the anonymous section and event through the existing
//! agent connection. No image files or global named objects are created.
#[path = "../desktop_frames.rs"]
mod frames;
use anyhow::{ensure, Result};
use serde_json::{json, Value};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc,
};
use std::time::{Duration, Instant};
use windows::core::{Owned, PCWSTR};
use windows::Win32::{
    Foundation::{HANDLE, INVALID_HANDLE_VALUE},
    Graphics::Gdi::{
        BitBlt, CreateCompatibleDC, CreateDIBSection, DeleteDC, GdiFlush, GetDC, ReleaseDC,
        SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, CAPTUREBLT, DIB_RGB_COLORS, HBITMAP,
        HDC, SRCCOPY,
    },
    Media::{timeBeginPeriod, timeEndPeriod},
    System::{
        Memory::{CreateFileMappingW, PAGE_READWRITE},
        StationsAndDesktops::{GetThreadDesktop, GetUserObjectInformationW, UOI_IO},
        SystemInformation::GetTickCount64,
        Threading::{CreateEventW, GetCurrentThreadId, SetEvent},
    },
    UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN},
};

static RUNNING: AtomicBool = AtomicBool::new(false);
struct Lease;
impl Drop for Lease {
    fn drop(&mut self) {
        RUNNING.store(false, Ordering::Release);
    }
}

pub(super) fn start(request: &Value) -> Result<Value> {
    let w = unsafe { GetSystemMetrics(SM_CXSCREEN) };
    let h = unsafe { GetSystemMetrics(SM_CYSCREEN) };
    ensure!(
        request["width"] == w && request["height"] == h,
        "desktop size changed"
    );
    let bytes = frames::frame_size(w as u32, h as u32)?;
    ensure!(
        !RUNNING.swap(true, Ordering::AcqRel),
        "desktop stream already active"
    );
    let lease = Lease;
    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new()
        .name("desktop-video".into())
        .spawn(move || {
            let _lease = lease;
            if let Err(e) = publish(w, h, bytes, &tx) {
                let _ = tx.send(Err(e));
            }
        })?;
    rx.recv_timeout(Duration::from_secs(2))?
}

struct MemoryDc(HDC);
impl Drop for MemoryDc {
    fn drop(&mut self) {
        unsafe {
            let _ = DeleteDC(self.0);
        }
    }
}
struct Timer;
impl Drop for Timer {
    fn drop(&mut self) {
        unsafe {
            timeEndPeriod(1);
        }
    }
}

fn publish(w: i32, h: i32, bytes: usize, ready: &mpsc::Sender<Result<Value>>) -> Result<()> {
    unsafe {
        let section = Owned::new(CreateFileMappingW(
            INVALID_HANDLE_VALUE,
            None,
            PAGE_READWRITE,
            0,
            (frames::HEADER + 3 * bytes) as u32,
            PCWSTR::null(),
        )?);
        let event = Owned::new(CreateEventW(None, false, false, PCWSTR::null())?);
        let frames = frames::Frames::map(*section, bytes)?;
        let header = frames.header();
        let mut bitmaps: Vec<(Owned<HBITMAP>, *mut u8)> = Vec::new();
        let dc = MemoryDc(CreateCompatibleDC(None));
        ensure!(!dc.0.is_invalid(), "memory DC unavailable");
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        for i in 0..3 {
            let mut bits = std::ptr::null_mut();
            let bitmap = Owned::new(CreateDIBSection(
                dc.0,
                &info,
                DIB_RGB_COLORS,
                &mut bits,
                *section,
                (frames::HEADER + i * bytes) as u32,
            )?);
            ensure!(!bits.is_null(), "missing pixel buffer");
            bitmaps.push((bitmap, bits.cast()));
        }
        let desktop = GetThreadDesktop(GetCurrentThreadId())?;
        let _timer = (timeBeginPeriod(1) == 0).then(|| Timer);
        // Direct GDI writes avoid a staging copy at 1080p. Larger surfaces
        // benefit from asynchronous desktop duplication instead.
        let mut duplication = if bytes > 1920 * 1080 * 4 {
            crate::wgc_shared::DeskDuplication::primary(w, h).ok()
        } else {
            None
        };
        let mut slot: usize = 1;
        let mut previous = None;
        let mut last_reader = 0;
        let mut reader_at = Instant::now();
        let mut changed_at = Instant::now();
        let mut deadline = Instant::now();
        loop {
            let consumer = header.consumer.load(Ordering::Acquire);
            if consumer == u32::MAX || reader_at.elapsed() > Duration::from_secs(2) {
                break;
            }
            if consumer != last_reader {
                reader_at = Instant::now();
                last_reader = consumer;
            }
            let mut active = 0i32;
            if GetUserObjectInformationW(
                HANDLE(desktop.0),
                UOI_IO,
                Some((&mut active as *mut i32).cast()),
                4,
                None,
            )
            .is_err()
                || active == 0
                || w != GetSystemMetrics(SM_CXSCREEN)
                || h != GetSystemMetrics(SM_CYSCREEN)
            {
                break;
            }
            let started = Instant::now();
            // DXGI waits for the next composition and copies directly into the
            // producer's DIB. Some display drivers only support GDI capture.
            let half = duplication.is_some()
                && w % 2 == 0
                && h % 2 == 0
                && header.request_half.load(Ordering::Acquire) != 0;
            let resized = previous
                .is_some_and(|p: usize| header.half[p].load(Ordering::Relaxed) != half as u32);
            if let Some(source) = &mut duplication {
                let dst = std::slice::from_raw_parts_mut(bitmaps[slot].1, bytes);
                match source.desktop_frame(dst, half) {
                    Ok(true) => {}
                    Ok(false) if previous.is_some() && !resized => {
                        header.heartbeat.fetch_add(1, Ordering::Release);
                        continue;
                    }
                    Ok(false) if resized => {
                        // A static desktop may never signal a new frame. Duplicate
                        // the output again to acquire its current pixels at the new size.
                        drop(duplication.take());
                        duplication = crate::wgc_shared::DeskDuplication::primary(w, h).ok();
                        continue;
                    }
                    _ => {
                        duplication = None;
                        continue;
                    }
                }
            } else {
                let old = SelectObject(dc.0, *bitmaps[slot].0);
                if old.is_invalid() {
                    break;
                }
                let screen = GetDC(None);
                let ok = !screen.is_invalid()
                    && BitBlt(dc.0, 0, 0, w, h, screen, 0, 0, SRCCOPY | CAPTUREBLT).is_ok()
                    && GdiFlush().as_bool();
                let _ = ReleaseDC(None, screen);
                let _ = SelectObject(dc.0, old);
                if !ok {
                    break;
                }
            }
            header
                .capture_us
                .store(started.elapsed().as_micros() as u32, Ordering::Relaxed);
            header.heartbeat.fetch_add(1, Ordering::Release);
            let len = if half { bytes / 4 } else { bytes };
            if resized
                || previous.is_none_or(|p| frames.pixels(p)[..len] != frames.pixels(slot)[..len])
            {
                if previous.is_none() {
                    let handles = json!({
                        "ok": true,
                        "section": section.0 as usize,
                        "event": event.0 as usize,
                    });
                    if ready.send(Ok(handles)).is_err() {
                        break;
                    }
                }
                header.half[slot].store(half as u32, Ordering::Relaxed);
                header.published_ms[slot].store(GetTickCount64() as u32, Ordering::Relaxed);
                previous = Some(slot);
                slot = header.publish(slot);
                if slot >= 3 || SetEvent(*event).is_err() {
                    break;
                }
                changed_at = Instant::now();
            }
            // Use absolute deadlines. Capture and comparison time count towards the budget.
            let hz = if duplication.is_none() && changed_at.elapsed() > Duration::from_millis(500) {
                20
            } else {
                120
            };
            deadline += Duration::from_nanos(1_000_000_000 / hz);
            let now = Instant::now();
            if deadline > now {
                std::thread::sleep(deadline - now);
            } else {
                deadline = now;
            }
        }
        header.closed.store(1, Ordering::Release);
        let _ = SetEvent(*event);
        ensure!(previous.is_some(), "desktop unavailable for capture");
        Ok(())
    }
}
