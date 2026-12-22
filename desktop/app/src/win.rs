//! Windows-only parts of the app:
//! * registering the session-lifetime virtual camera (Windows 11 `MFCreateVirtualCamera`),
//! * the shared-memory frame sink that feeds `lensbridge_vcam.dll`.
use crate::video::FrameSink;
use lb_frame::{FrameShm, SHM_NAME_GLOBAL, SHM_NAME_LOCAL, TOTAL_BYTES};
use std::{
    sync::mpsc,
    thread::JoinHandle,
    time::{Duration, Instant},
};
use windows::{
    core::{Interface, GUID, HRESULT, HSTRING, PCWSTR},
    Win32::{
        Foundation::{CloseHandle, HANDLE},
        Media::MediaFoundation::{
            IMFVirtualCamera, MFShutdown, MFStartup, MFVirtualCameraAccess, MFVirtualCameraAccess_CurrentUser,
            MFVirtualCameraLifetime, MFVirtualCameraLifetime_Session, MFVirtualCameraType,
            MFVirtualCameraType_SoftwareCameraSource, MFSTARTUP_FULL, MF_VERSION,
        },
        System::{
            Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED},
            LibraryLoader::{GetProcAddress, LoadLibraryW},
            Memory::{MapViewOfFile, OpenFileMappingW, UnmapViewOfFile, FILE_MAP_READ, FILE_MAP_WRITE, MEMORY_MAPPED_VIEW_ADDRESS},
        },
    },
};

// ---------------------------------------------------------------------------
// Virtual camera registration
// ---------------------------------------------------------------------------

type MfCreateVirtualCameraFn = unsafe extern "system" fn(
    MFVirtualCameraType,
    MFVirtualCameraLifetime,
    MFVirtualCameraAccess,
    PCWSTR,
    PCWSTR,
    *const GUID,
    u32,
    *mut *mut core::ffi::c_void,
) -> HRESULT;

pub struct VirtualCamera {
    stop: Option<mpsc::Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for VirtualCamera {
    fn drop(&mut self) {
        self.stop.take();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn hresult_hint(hr: HRESULT) -> String {
    match hr.0 as u32 {
        0x80040154 => "DLL kamera virtual belum terdaftar. Jalankan installer (install.ps1) sebagai Administrator.".into(),
        0x80070005 => "Akses ditolak. Periksa Pengaturan › Privasi › Kamera.".into(),
        _ => format!("gagal (HRESULT 0x{:08X})", hr.0 as u32),
    }
}

impl VirtualCamera {
    /// Registers "LensBridge Camera" for as long as the app runs.
    pub fn start() -> Result<(Self, String), String> {
        let (stop_tx, stop_rx) = mpsc::channel::<()>();
        let (res_tx, res_rx) = mpsc::channel::<Result<String, String>>();
        let thread = std::thread::Builder::new()
            .name("vcam".into())
            .spawn(move || unsafe {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED).ok();
                if let Err(e) = MFStartup(MF_VERSION, MFSTARTUP_FULL) {
                    let _ = res_tx.send(Err(format!("MFStartup: {e}")));
                    CoUninitialize();
                    return;
                }
                let cam = (|| -> Result<IMFVirtualCamera, String> {
                    let lib = LoadLibraryW(&HSTRING::from("mfsensorgroup.dll"))
                        .map_err(|_| "membutuhkan Windows 11 (mfsensorgroup.dll tidak ditemukan)".to_string())?;
                    let proc = GetProcAddress(lib, windows::core::s!("MFCreateVirtualCamera"))
                        .ok_or_else(|| "membutuhkan Windows 11 build 22000 atau lebih baru".to_string())?;
                    let create: MfCreateVirtualCameraFn = std::mem::transmute(proc);
                    let name = HSTRING::from(lb_frame::VCAM_FRIENDLY_NAME);
                    let clsid = HSTRING::from(lb_frame::VCAM_CLSID_STR);
                    let mut raw = std::ptr::null_mut();
                    create(
                        MFVirtualCameraType_SoftwareCameraSource,
                        MFVirtualCameraLifetime_Session,
                        MFVirtualCameraAccess_CurrentUser,
                        PCWSTR(name.as_ptr()),
                        PCWSTR(clsid.as_ptr()),
                        std::ptr::null(),
                        0,
                        &mut raw,
                    )
                    .ok()
                    .map_err(|e| hresult_hint(e.code()))?;
                    let cam = IMFVirtualCamera::from_raw(raw);
                    cam.Start(None).map_err(|e| hresult_hint(e.code()))?;
                    Ok(cam)
                })();
                match cam {
                    Ok(cam) => {
                        let _ = res_tx.send(Ok(format!("Kamera virtual \"{}\" aktif", lb_frame::VCAM_FRIENDLY_NAME)));
                        let _ = stop_rx.recv(); // blocks until VirtualCamera is dropped
                        let _ = cam.Stop();
                        let _ = cam.Shutdown();
                        drop(cam);
                    }
                    Err(e) => {
                        let _ = res_tx.send(Err(e));
                    }
                }
                let _ = MFShutdown();
                CoUninitialize();
            })
            .map_err(|e| e.to_string())?;
        let status = res_rx.recv_timeout(Duration::from_secs(15)).map_err(|_| "timeout".to_string())??;
        Ok((Self { stop: Some(stop_tx), thread: Some(thread) }, status))
    }
}

// ---------------------------------------------------------------------------
// Shared memory sink
// ---------------------------------------------------------------------------

struct Mapping {
    handle: HANDLE,
    view: MEMORY_MAPPED_VIEW_ADDRESS,
    shm: FrameShm,
}

// The mapping is only used from the decoder thread; the raw handles are plain kernel objects.
unsafe impl Send for Mapping {}

impl Drop for Mapping {
    fn drop(&mut self) {
        unsafe {
            let _ = UnmapViewOfFile(self.view);
            let _ = CloseHandle(self.handle);
        }
    }
}

fn open_mapping() -> Option<Mapping> {
    for name in [SHM_NAME_GLOBAL, SHM_NAME_LOCAL] {
        unsafe {
            let Ok(handle) = OpenFileMappingW((FILE_MAP_READ | FILE_MAP_WRITE).0, false, &HSTRING::from(name)) else {
                continue;
            };
            let view = MapViewOfFile(handle, FILE_MAP_READ | FILE_MAP_WRITE, 0, 0, TOTAL_BYTES);
            if view.Value.is_null() {
                let _ = CloseHandle(handle);
                continue;
            }
            let shm = FrameShm::from_raw(view.Value as *mut u8);
            if shm.is_valid() {
                return Some(Mapping { handle, view, shm });
            }
            let _ = UnmapViewOfFile(view);
            let _ = CloseHandle(handle);
        }
    }
    None
}

pub struct ShmSink {
    map: Option<Mapping>,
    last_try: Option<Instant>,
    start: Instant,
    frames: u64,
}

impl ShmSink {
    pub fn new() -> Self {
        Self { map: None, last_try: None, start: Instant::now(), frames: 0 }
    }

    fn ensure(&mut self) {
        if self.map.is_none() && self.last_try.is_none_or(|t| t.elapsed() > Duration::from_secs(1)) {
            self.last_try = Some(Instant::now());
            self.map = open_mapping();
            if self.map.is_some() {
                tracing::info!("connected to virtual camera shared memory");
            }
        }
    }
}

impl FrameSink for ShmSink {
    fn target(&mut self) -> Option<(u32, u32)> {
        self.ensure();
        let m = self.map.as_ref()?;
        // no application is using the camera: only the preview is rendered (saves CPU)
        m.shm.consumer_active().then(|| m.shm.requested())
    }

    fn submit(&mut self, nv12: &[u8], w: u32, h: u32, timestamp_us: u64) {
        let Some(m) = &self.map else { return };
        if m.shm.requested() != (w, h) {
            return; // the app switched resolution in between; the next frame will match
        }
        let len = lb_frame::nv12_size(w, h);
        m.shm.write_frame(w, h, timestamp_us, |buf| buf[..len].copy_from_slice(&nv12[..len]));
        self.frames += 1;
    }

    fn tick(&mut self) {
        self.ensure();
        if let Some(m) = &self.map {
            m.shm.heartbeat(self.start.elapsed().as_millis() as u64);
        }
    }

    fn status(&self) -> String {
        match &self.map {
            None => "kamera virtual belum dibuka aplikasi apa pun".into(),
            Some(m) if !m.shm.consumer_active() => "kamera virtual siap (tidak sedang dipakai)".into(),
            Some(m) => {
                let (w, h) = m.shm.requested();
                format!("dipakai aplikasi @ {w}×{h} ({} frame terkirim)", self.frames)
            }
        }
    }
}
