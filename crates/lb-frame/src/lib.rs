//! Shared-memory frame transport between the LensBridge app (producer) and the
//! virtual-camera media source DLL (consumer, runs inside the Windows Frame Server).
//!
//! Layout (all little endian, `HEADER_BYTES` header then `SLOTS` NV12 frame slots):
//! * the consumer writes the resolution it is currently streaming (`req_width/req_height`),
//! * the producer scales/letterboxes every decoded frame to that size and publishes it
//!   in the slot not currently marked "latest" (double buffering + per-slot seqlock).
//!
//! This crate is OS-independent: it only works on a raw `*mut u8` region. Creating
//! the file mapping is done by the app / DLL with Win32 APIs.
#![allow(clippy::missing_safety_doc)]

pub mod scale;

use std::sync::atomic::{fence, AtomicU32, AtomicU64, Ordering};

pub const MAGIC: u32 = 0x5246_424C; // "LBFR"
pub const VERSION: u32 = 1;
pub const MAX_WIDTH: u32 = 1920;
pub const MAX_HEIGHT: u32 = 1080;
pub const SLOTS: usize = 2;
pub const HEADER_BYTES: usize = 4096;
pub const SLOT_BYTES: usize = (MAX_WIDTH * MAX_HEIGHT * 3 / 2) as usize;
pub const TOTAL_BYTES: usize = HEADER_BYTES + SLOTS * SLOT_BYTES;

/// Object names. The DLL runs as LocalService in session 0, so it creates the
/// mapping in the Global namespace (services hold SeCreateGlobalPrivilege) and
/// grants interactive users read/write; the app only opens it.
pub const SHM_NAME_GLOBAL: &str = "Global\\LensBridgeFrames_v1";
pub const SHM_NAME_LOCAL: &str = "Local\\LensBridgeFrames_v1";

/// Resolutions advertised by the virtual camera (NV12).
pub const MODES: &[(u32, u32)] = &[(1920, 1080), (1280, 720), (960, 540), (640, 360)];
/// Frame rates advertised for every resolution (the app picks one).
pub const FRAME_RATES: &[u32] = &[30, 60];
pub const FPS: u32 = 30;

pub const fn nv12_size(w: u32, h: u32) -> usize {
    (w as usize) * (h as usize) * 3 / 2
}

#[repr(C)]
pub struct SlotHeader {
    /// Seqlock: odd while the producer writes the slot.
    pub seq: AtomicU64,
    pub width: AtomicU32,
    pub height: AtomicU32,
    pub frame_no: AtomicU64,
    /// Producer clock (µs since producer start) when the frame was decoded.
    pub timestamp_us: AtomicU64,
}

#[repr(C)]
pub struct Header {
    pub magic: AtomicU32,
    pub version: AtomicU32,
    // consumer -> producer
    pub req_width: AtomicU32,
    pub req_height: AtomicU32,
    pub consumer_heartbeat: AtomicU64,
    /// 1 while the virtual camera is streaming to an application.
    pub consumer_active: AtomicU32,
    pub _pad0: AtomicU32,
    // producer -> consumer
    pub producer_heartbeat: AtomicU64,
    /// Number of the newest complete frame (0 = none). Slot = frame_no % SLOTS.
    pub latest: AtomicU64,
    pub slots: [SlotHeader; SLOTS],
}

const _: () = assert!(std::mem::size_of::<Header>() <= HEADER_BYTES);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameInfo {
    pub width: u32,
    pub height: u32,
    pub frame_no: u64,
    pub timestamp_us: u64,
}

/// View over a mapped region of at least [`TOTAL_BYTES`].
pub struct FrameShm {
    base: *mut u8,
}

unsafe impl Send for FrameShm {}
unsafe impl Sync for FrameShm {}

impl FrameShm {
    /// # Safety
    /// `base` must point to a writable mapping of at least `TOTAL_BYTES`,
    /// 8-byte aligned, valid for the lifetime of the returned value.
    pub unsafe fn from_raw(base: *mut u8) -> Self {
        Self { base }
    }

    /// Initialise a freshly created (zeroed) mapping. Called by the creator only.
    pub fn init(&self) {
        let h = self.header();
        if h.magic.load(Ordering::Acquire) != MAGIC {
            h.version.store(VERSION, Ordering::Relaxed);
            h.req_width.store(1280, Ordering::Relaxed);
            h.req_height.store(720, Ordering::Relaxed);
            h.magic.store(MAGIC, Ordering::Release);
        }
    }

    pub fn is_valid(&self) -> bool {
        let h = self.header();
        h.magic.load(Ordering::Acquire) == MAGIC && h.version.load(Ordering::Relaxed) == VERSION
    }

    pub fn header(&self) -> &Header {
        unsafe { &*(self.base as *const Header) }
    }

    fn slot_ptr(&self, i: usize) -> *mut u8 {
        unsafe { self.base.add(HEADER_BYTES + i * SLOT_BYTES) }
    }

    // ---------------- consumer side ----------------

    pub fn set_requested(&self, w: u32, h: u32) {
        let hd = self.header();
        hd.req_width.store(w.min(MAX_WIDTH), Ordering::Relaxed);
        hd.req_height.store(h.min(MAX_HEIGHT), Ordering::Release);
    }

    pub fn set_consumer_active(&self, active: bool, now_ms: u64) {
        let hd = self.header();
        hd.consumer_active.store(active as u32, Ordering::Relaxed);
        hd.consumer_heartbeat.store(now_ms, Ordering::Release);
    }

    pub fn latest_frame_no(&self) -> u64 {
        self.header().latest.load(Ordering::Acquire)
    }

    /// Copy the newest frame into `out` (resized to fit). Returns `None` if
    /// there is no frame yet or the producer kept overwriting it.
    pub fn read_latest(&self, out: &mut Vec<u8>) -> Option<FrameInfo> {
        let hd = self.header();
        for _ in 0..4 {
            let n = hd.latest.load(Ordering::Acquire);
            if n == 0 {
                return None;
            }
            let i = (n as usize) % SLOTS;
            let s = &hd.slots[i];
            let s1 = s.seq.load(Ordering::Acquire);
            if s1 & 1 == 1 {
                continue;
            }
            let w = s.width.load(Ordering::Relaxed).min(MAX_WIDTH);
            let h = s.height.load(Ordering::Relaxed).min(MAX_HEIGHT);
            let info = FrameInfo {
                width: w,
                height: h,
                frame_no: s.frame_no.load(Ordering::Relaxed),
                timestamp_us: s.timestamp_us.load(Ordering::Relaxed),
            };
            let len = nv12_size(w, h);
            out.resize(len, 0);
            unsafe { std::ptr::copy_nonoverlapping(self.slot_ptr(i), out.as_mut_ptr(), len) };
            fence(Ordering::Acquire);
            if s.seq.load(Ordering::Relaxed) == s1 {
                return Some(info);
            }
        }
        None
    }

    // ---------------- producer side ----------------

    pub fn requested(&self) -> (u32, u32) {
        let hd = self.header();
        let h = hd.req_height.load(Ordering::Acquire).clamp(2, MAX_HEIGHT) & !1;
        let w = hd.req_width.load(Ordering::Relaxed).clamp(2, MAX_WIDTH) & !1;
        (w, h)
    }

    pub fn consumer_active(&self) -> bool {
        self.header().consumer_active.load(Ordering::Acquire) == 1
    }

    pub fn heartbeat(&self, now_ms: u64) {
        self.header().producer_heartbeat.store(now_ms, Ordering::Release);
    }

    /// Publish a frame of `w`x`h` NV12. `fill` receives the destination slice.
    pub fn write_frame(&self, w: u32, h: u32, timestamp_us: u64, fill: impl FnOnce(&mut [u8])) -> u64 {
        assert!(w <= MAX_WIDTH && h <= MAX_HEIGHT && w.is_multiple_of(2) && h.is_multiple_of(2));
        let hd = self.header();
        let n = hd.latest.load(Ordering::Relaxed) + 1;
        let i = (n as usize) % SLOTS;
        let s = &hd.slots[i];
        let seq = s.seq.load(Ordering::Relaxed);
        s.seq.store(seq.wrapping_add(1) | 1, Ordering::Relaxed);
        fence(Ordering::Release);
        let buf = unsafe { std::slice::from_raw_parts_mut(self.slot_ptr(i), nv12_size(w, h)) };
        fill(buf);
        s.width.store(w, Ordering::Relaxed);
        s.height.store(h, Ordering::Relaxed);
        s.frame_no.store(n, Ordering::Relaxed);
        s.timestamp_us.store(timestamp_us, Ordering::Relaxed);
        s.seq.store((seq | 1).wrapping_add(1), Ordering::Release);
        hd.latest.store(n, Ordering::Release);
        n
    }
}

/// COM class id of the virtual camera media source (`lensbridge_vcam.dll`).
pub const VCAM_CLSID_STR: &str = "{C94B6696-5062-4260-98A6-C91AEA059C04}";
pub const VCAM_CLSID_U128: u128 = 0xC94B6696_5062_4260_98A6_C91AEA059C04;
/// Name shown to applications (Zoom, Teams, OBS, browser…).
pub const VCAM_FRIENDLY_NAME: &str = "LensBridge Camera";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn producer_consumer_roundtrip() {
        let mut mem = vec![0u64; TOTAL_BYTES / 8 + 1];
        let shm = unsafe { FrameShm::from_raw(mem.as_mut_ptr() as *mut u8) };
        shm.init();
        assert!(shm.is_valid());
        let mut out = Vec::new();
        assert!(shm.read_latest(&mut out).is_none());
        shm.set_requested(640, 360);
        assert_eq!(shm.requested(), (640, 360));
        for k in 1..5u8 {
            let n = shm.write_frame(640, 360, k as u64, |b| b.fill(k));
            assert_eq!(n, k as u64);
            let info = shm.read_latest(&mut out).unwrap();
            assert_eq!((info.width, info.height, info.frame_no), (640, 360, k as u64));
            assert!(out.iter().all(|&x| x == k));
            assert_eq!(out.len(), nv12_size(640, 360));
        }
    }
}
