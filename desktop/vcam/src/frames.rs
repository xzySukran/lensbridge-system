//! Consumer side of the shared-memory frame transport (runs inside the Frame Server).
use lb_frame::{
    scale::{nv12_fit_nearest, placeholder_nv12},
    FrameShm, SHM_NAME_GLOBAL, SHM_NAME_LOCAL, TOTAL_BYTES,
};
use std::time::{Duration, Instant};
use windows::{
    core::{HSTRING, PCWSTR},
    Win32::{
        Foundation::{CloseHandle, LocalFree, HANDLE, HLOCAL, INVALID_HANDLE_VALUE},
        Security::{
            Authorization::{ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1},
            PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES,
        },
        System::Memory::{CreateFileMappingW, MapViewOfFile, UnmapViewOfFile, FILE_MAP_ALL_ACCESS, MEMORY_MAPPED_VIEW_ADDRESS, PAGE_READWRITE},
    },
};

/// SYSTEM, LocalService and Administrators: full access; interactive users
/// (the LensBridge app): read/write. Medium integrity label so a normal app can write.
const SDDL: &str = "D:P(A;;GA;;;SY)(A;;GA;;;LS)(A;;GA;;;BA)(A;;GRGW;;;IU)S:(ML;;NW;;;ME)";

/// A frame older than this is considered stale (phone disconnected) -> placeholder.
const STALE_AFTER: Duration = Duration::from_millis(1500);

struct Mapping {
    handle: HANDLE,
    view: MEMORY_MAPPED_VIEW_ADDRESS,
    shm: FrameShm,
}

impl Drop for Mapping {
    fn drop(&mut self) {
        unsafe {
            let _ = UnmapViewOfFile(self.view);
            let _ = CloseHandle(self.handle);
        }
    }
}

fn create_mapping() -> Option<Mapping> {
    unsafe {
        let mut psd = PSECURITY_DESCRIPTOR::default();
        let sa_ok = ConvertStringSecurityDescriptorToSecurityDescriptorW(&HSTRING::from(SDDL), SDDL_REVISION_1, &mut psd, None).is_ok();
        let sa = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: psd.0,
            bInheritHandle: false.into(),
        };
        let mut result = None;
        for name in [SHM_NAME_GLOBAL, SHM_NAME_LOCAL] {
            let h = CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                if sa_ok { Some(&sa as *const _) } else { None },
                PAGE_READWRITE,
                (TOTAL_BYTES as u64 >> 32) as u32,
                TOTAL_BYTES as u32,
                PCWSTR(HSTRING::from(name).as_ptr()),
            );
            let Ok(handle) = h else { continue };
            let view = MapViewOfFile(handle, FILE_MAP_ALL_ACCESS, 0, 0, TOTAL_BYTES);
            if view.Value.is_null() {
                let _ = CloseHandle(handle);
                continue;
            }
            let shm = FrameShm::from_raw(view.Value as *mut u8);
            shm.init();
            result = Some(Mapping { handle, view, shm });
            break;
        }
        if sa_ok {
            let _ = LocalFree(Some(HLOCAL(psd.0)));
        }
        result
    }
}

pub struct FrameSource {
    map: Option<Mapping>,
    last_try: Instant,
    started: Instant,
    buf: Vec<u8>,
    buf_w: u32,
    buf_h: u32,
    delivered_no: u64,
    last_new_frame: Option<Instant>,
    phase: u32,
}

// Only used from the stream worker thread.
unsafe impl Send for FrameSource {}

impl FrameSource {
    pub fn new() -> Self {
        Self {
            map: create_mapping(),
            last_try: Instant::now(),
            started: Instant::now(),
            buf: Vec::new(),
            buf_w: 0,
            buf_h: 0,
            delivered_no: 0,
            last_new_frame: None,
            phase: 0,
        }
    }

    fn ensure(&mut self) {
        if self.map.is_none() && self.last_try.elapsed() > Duration::from_secs(2) {
            self.last_try = Instant::now();
            self.map = create_mapping();
        }
    }

    pub fn set_active(&mut self, active: bool, w: u32, h: u32) {
        self.ensure();
        if let Some(m) = &self.map {
            if active {
                m.shm.set_requested(w, h);
            }
            m.shm.set_consumer_active(active, self.started.elapsed().as_millis() as u64);
        }
    }

    /// True when the app has published a frame we have not delivered yet.
    pub fn has_new_frame(&self) -> bool {
        self.map.as_ref().is_some_and(|m| m.shm.latest_frame_no() != self.delivered_no)
    }

    /// Fill `dst` (NV12, `w`x`h`) with the newest frame or the placeholder.
    pub fn fill(&mut self, dst: &mut [u8], w: u32, h: u32) {
        self.ensure();
        let now = Instant::now();
        if let Some(m) = &self.map {
            m.shm.set_requested(w, h);
            m.shm.set_consumer_active(true, self.started.elapsed().as_millis() as u64);
            if m.shm.latest_frame_no() != self.delivered_no {
                if let Some(info) = m.shm.read_latest(&mut self.buf) {
                    self.delivered_no = info.frame_no;
                    self.buf_w = info.width;
                    self.buf_h = info.height;
                    self.last_new_frame = Some(now);
                }
            }
        }
        let fresh = self.last_new_frame.is_some_and(|t| now.duration_since(t) < STALE_AFTER);
        if fresh && self.buf_w > 0 {
            nv12_fit_nearest(&self.buf, self.buf_w as usize, self.buf_h as usize, dst, w as usize, h as usize);
        } else {
            self.phase = self.phase.wrapping_add(1);
            placeholder_nv12(dst, w as usize, h as usize, self.phase);
        }
    }
}
