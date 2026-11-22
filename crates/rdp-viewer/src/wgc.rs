//! Read-only view of the child agent's continuous WGC shared-memory stream.
use anyhow::{bail, Context, Result};
use std::ffi::c_void;
use std::ptr;

use windows::Win32::Foundation::{CloseHandle, GENERIC_READ, HANDLE};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    OPEN_EXISTING,
};
use windows::Win32::System::Memory::{
    CreateFileMappingW, MapViewOfFile, UnmapViewOfFile, FILE_MAP_READ,
    MEMORY_MAPPED_VIEW_ADDRESS, PAGE_READONLY,
};

const MAGIC: &[u8; 8] = b"CUADWGC1";
const HEADER_SIZE: usize = 128;

pub struct WgcFrame {
    pub width: u32,
    pub height: u32,
    pub origin_x: i32,
    pub origin_y: i32,
    pub bgra: Vec<u8>,
}

pub struct WgcReader {
    mapping: HANDLE,
    view: *mut u8,
    last_seq: u32,
    width: u32,
    height: u32,
    origin_x: i32,
    origin_y: i32,
}

impl Drop for WgcReader {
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

impl WgcReader {
    pub fn open(path: &str) -> Result<Self> {
        let wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            let file = CreateFileW(
                windows::core::PCWSTR(wide.as_ptr()),
                GENERIC_READ.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                None,
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                None,
            )
            .context("open WGC shared memory")?;
            let mapping = CreateFileMappingW(
                file,
                None,
                PAGE_READONLY,
                0,
                0,
                windows::core::PCWSTR::null(),
            )
            .context("map WGC shared memory")?;
            let _ = CloseHandle(file);
            let address = MapViewOfFile(mapping, FILE_MAP_READ, 0, 0, 0);
            if address.Value.is_null() {
                let _ = CloseHandle(mapping);
                bail!("MapViewOfFile(WGC) failed");
            }
            Ok(Self {
                mapping,
                view: address.Value as *mut u8,
                last_seq: 0,
                width: 0,
                height: 0,
                origin_x: 0,
                origin_y: 0,
            })
        }
    }

    pub fn read_new(&mut self) -> Option<WgcFrame> {
        unsafe {
            let mut magic = [0u8; 8];
            ptr::copy_nonoverlapping(self.view, magic.as_mut_ptr(), 8);
            if &magic != MAGIC {
                return None;
            }
            let seq = (self.view.add(8) as *const u32).read_volatile();
            if seq == 0 || seq == self.last_seq {
                return None;
            }
            let active = (self.view.add(12) as *const u32).read_volatile() & 1;
            let width = (self.view.add(16) as *const u32).read_volatile();
            let height = (self.view.add(20) as *const u32).read_volatile();
            let origin_x = (self.view.add(24) as *const i32).read_volatile();
            let origin_y = (self.view.add(28) as *const i32).read_volatile();
            let stride = (self.view.add(32) as *const u32).read_volatile() as usize;
            if width == 0 || height == 0 || width > 8192 || height > 8192 {
                return None;
            }
            if stride != width as usize * 4 {
                return None;
            }
            let bytes = stride * height as usize;
            let src = self.view.add(HEADER_SIZE + active as usize * bytes);
            let mut bgra = vec![0u8; bytes];
            ptr::copy_nonoverlapping(src, bgra.as_mut_ptr(), bytes);
            let seq_after = (self.view.add(8) as *const u32).read_volatile();
            if seq_after != seq {
                return None;
            }
            self.last_seq = seq;
            self.width = width;
            self.height = height;
            self.origin_x = origin_x;
            self.origin_y = origin_y;
            Some(WgcFrame {
                width,
                height,
                origin_x,
                origin_y,
                bgra,
            })
        }
    }

    pub fn is_live(&self) -> bool {
        !self.view.is_null() && self.width > 0 && self.height > 0
    }

    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    pub fn origin(&self) -> (i32, i32) {
        (self.origin_x, self.origin_y)
    }
}
