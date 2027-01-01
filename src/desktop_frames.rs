//! Single producer / single consumer in an anonymous section. Each owns one
//! image until it swaps with the middle slot. A slow viewer skips old frames.
use anyhow::{ensure, Result};
use std::sync::atomic::{AtomicU32, Ordering};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::Memory::{
    MapViewOfFile, UnmapViewOfFile, FILE_MAP_WRITE, MEMORY_MAPPED_VIEW_ADDRESS,
};

const NEW: u32 = 4;
const INDEX: u32 = 3;
pub const HEADER: usize = 64;

#[repr(C)]
#[derive(Default)]
pub struct Header {
    exchange: AtomicU32,
    pub heartbeat: AtomicU32,
    pub capture_us: AtomicU32,
    pub closed: AtomicU32,
    pub consumer: AtomicU32,
    pub published_ms: [AtomicU32; 3],
    pub request_half: AtomicU32,
    pub half: [AtomicU32; 3],
}

impl Header {
    // Zero-filled section starts with slot 0 in the middle, producer
    // holding 1 and consumer holding 2. Only the producer sets NEW.
    #[allow(dead_code)] // Only used by the agent half of the protocol.
    pub fn publish(&self, slot: usize) -> usize {
        (self.exchange.swap(slot as u32 | NEW, Ordering::AcqRel) & INDEX) as usize
    }

    #[allow(dead_code)] // Only used by the viewer half of the protocol.
    pub fn take(&self, slot: usize) -> Option<usize> {
        if self.exchange.load(Ordering::Acquire) & NEW == 0 {
            return None;
        }
        let index = (self.exchange.swap(slot as u32, Ordering::AcqRel) & INDEX) as usize;
        (index < 3).then_some(index)
    }
}

pub fn frame_size(width: u32, height: u32) -> Result<usize> {
    ensure!(
        (1..=8192).contains(&width) && (1..=8192).contains(&height),
        "unsupported desktop dimensions"
    );
    Ok(width as usize * height as usize * 4)
}

pub struct Frames {
    view: MEMORY_MAPPED_VIEW_ADDRESS,
    bytes: usize,
}

impl Frames {
    pub fn map(handle: HANDLE, bytes: usize) -> Result<Self> {
        let view = unsafe { MapViewOfFile(handle, FILE_MAP_WRITE, 0, 0, HEADER + 3 * bytes) };
        ensure!(!view.Value.is_null(), "cannot map desktop frames");
        Ok(Self { view, bytes })
    }

    pub fn header(&self) -> &Header {
        unsafe { &*self.view.Value.cast::<Header>() }
    }

    /// Caller must own this slot or be comparing the previous, immutable
    /// publication. Do not retain the slice across a slot exchange.
    pub unsafe fn pixels(&self, slot: usize) -> &[u8] {
        assert!(slot < 3);
        let start = self.view.Value.cast::<u8>().add(HEADER + slot * self.bytes);
        std::slice::from_raw_parts(start, self.bytes)
    }
}

impl Drop for Frames {
    fn drop(&mut self) {
        unsafe {
            let _ = UnmapViewOfFile(self.view);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn slow_consumer_keeps_its_slot_and_gets_latest() {
        let header = Header::default();
        assert!(size_of::<Header>() <= HEADER);
        let (mut write, mut read) = (1, 2);
        assert_eq!(header.take(read), None);
        for n in 0..1000 {
            assert_ne!(write, read);
            let latest = write;
            write = header.publish(write);
            assert_ne!(write, read);
            if n % 9 == 0 {
                read = header.take(read).unwrap();
                assert_eq!(read, latest);
                assert_eq!(header.take(read), None);
            }
        }
    }

    #[test]
    fn concurrent_reader_never_observes_a_torn_frame() {
        let header = Header::default();
        let pixels = [const { [const { AtomicU32::new(0) }; 16] }; 3];
        const LAST: u32 = 20000;
        std::thread::scope(|scope| {
            let writer = scope.spawn(|| {
                let mut slot = 1;
                for seq in 1..=LAST {
                    for pixel in &pixels[slot] {
                        pixel.store(seq, Ordering::Relaxed);
                    }
                    slot = header.publish(slot);
                }
            });
            let mut slot = 2;
            let mut last = 0;
            loop {
                let done = writer.is_finished();
                if let Some(index) = header.take(slot) {
                    slot = index;
                    let seq = pixels[slot][0].load(Ordering::Relaxed);
                    assert!(seq > last);
                    assert!(pixels[slot]
                        .iter()
                        .all(|p| p.load(Ordering::Relaxed) == seq));
                    last = seq;
                } else if done {
                    break;
                }
            }
            writer.join().unwrap();
            assert_eq!(last, LAST);
        });
    }
}
