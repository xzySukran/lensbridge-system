//! The single video stream of the virtual camera.
//!
//! `RequestSample` only queues the request token; a worker thread answers it
//! as soon as the app publishes a new frame (lowest latency), or after one
//! frame interval with the last frame / placeholder so the stream never stalls.
use crate::{frames::FrameSource, Agile, ObjectCount, E_SET_NOT_FOUND};
use std::{
    collections::VecDeque,
    sync::{Arc, Condvar, Mutex},
    thread::JoinHandle,
    time::{Duration, Instant},
};
use windows::{
    core::{implement, IUnknown, Interface, Ref, Result, GUID, HRESULT},
    Win32::{
        Foundation::{E_OUTOFMEMORY, S_OK},
        Media::{
            KernelStreaming::{IKsControl, IKsControl_Impl, KSIDENTIFIER, PINNAME_VIDEO_CAPTURE},
            MediaFoundation::*,
        },
        System::Com::{CoInitializeEx, CoUninitialize, StructuredStorage::PROPVARIANT, COINIT_MULTITHREADED},
    },
};

/// Don't deliver faster than this even if frames arrive in bursts.
const MIN_GAP: Duration = Duration::from_millis(8);


struct State {
    running: bool,
    shutdown: bool,
    tokens: VecDeque<Option<Agile<IUnknown>>>,
    width: u32,
    height: u32,
    fps: u32,
}

struct Shared {
    queue: Agile<IMFMediaEventQueue>,
    state: Mutex<State>,
    cv: Condvar,
}

#[implement(IMFMediaStream2, IKsControl)]
pub struct MediaStream {
    shared: Arc<Shared>,
    source: Mutex<Option<Agile<IMFMediaSource>>>,
    descriptor: Agile<IMFStreamDescriptor>,
    pub attributes: Agile<IMFAttributes>,
    worker: Mutex<Option<JoinHandle<()>>>,
    _count: ObjectCount,
}

fn media_type(w: u32, h: u32, fps: u32) -> Result<IMFMediaType> {
    unsafe {
        let t = MFCreateMediaType()?;
        t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        t.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
        t.SetUINT64(&MF_MT_FRAME_SIZE, ((w as u64) << 32) | h as u64)?;
        t.SetUINT64(&MF_MT_FRAME_RATE, ((fps as u64) << 32) | 1)?;
        t.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, (1u64 << 32) | 1)?;
        t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        t.SetUINT32(&MF_MT_ALL_SAMPLES_INDEPENDENT, 1)?;
        t.SetUINT32(&MF_MT_FIXED_SIZE_SAMPLES, 1)?;
        t.SetUINT32(&MF_MT_DEFAULT_STRIDE, w)?;
        t.SetUINT32(&MF_MT_SAMPLE_SIZE, lb_frame::nv12_size(w, h) as u32)?;
        t.SetUINT32(&MF_MT_AVG_BITRATE, ((lb_frame::nv12_size(w, h) * 8) as u32).saturating_mul(fps))?;
        Ok(t)
    }
}

impl MediaStream {
    pub fn new() -> Result<Self> {
        unsafe {
            let mut types: Vec<Option<IMFMediaType>> = Vec::new();
            let mut default = 0;
            for &(w, h) in lb_frame::MODES {
                for &fps in lb_frame::FRAME_RATES {
                    if (w, h, fps) == (1280, 720, 30) {
                        default = types.len();
                    }
                    types.push(Some(media_type(w, h, fps)?));
                }
            }
            let descriptor = MFCreateStreamDescriptor(0, &types)?;
            let handler = descriptor.GetMediaTypeHandler()?;
            handler.SetCurrentMediaType(types[default].as_ref().unwrap())?; // 1280x720@30 by default

            let mut attrs = None;
            MFCreateAttributes(&mut attrs, 8)?;
            let attributes = attrs.ok_or_else(|| windows::core::Error::from(E_OUTOFMEMORY))?;
            for a in [&attributes, &descriptor.cast::<IMFAttributes>()?] {
                a.SetGUID(&MF_DEVICESTREAM_STREAM_CATEGORY, &PINNAME_VIDEO_CAPTURE)?;
                a.SetUINT32(&MF_DEVICESTREAM_STREAM_ID, 0)?;
                a.SetUINT32(&MF_DEVICESTREAM_FRAMESERVER_SHARED, 1)?;
                a.SetUINT32(&MF_DEVICESTREAM_ATTRIBUTE_FRAMESOURCE_TYPES, MFFrameSourceTypes_Color.0 as u32)?;
            }
            Ok(Self {
                shared: Arc::new(Shared {
                    queue: Agile(MFCreateEventQueue()?),
                    state: Mutex::new(State { running: false, shutdown: false, tokens: VecDeque::new(), width: 1280, height: 720, fps: 30 }),
                    cv: Condvar::new(),
                }),
                source: Mutex::new(None),
                descriptor: Agile(descriptor),
                attributes: Agile(attributes),
                worker: Mutex::new(None),
                _count: ObjectCount::new(),
            })
        }
    }

    pub fn set_source(&self, s: Option<IMFMediaSource>) {
        *self.source.lock().unwrap() = s.map(Agile);
    }

    pub fn descriptor(&self) -> &IMFStreamDescriptor {
        &self.descriptor
    }

    fn queue(&self) -> &IMFMediaEventQueue {
        &self.shared.queue.0
    }

    pub fn start(&self, w: u32, h: u32, fps: u32) -> Result<()> {
        {
            let mut st = self.shared.state.lock().unwrap();
            if st.shutdown {
                return Err(MF_E_SHUTDOWN.into());
            }
            st.running = true;
            st.width = w & !1;
            st.height = h & !1;
            st.fps = fps.clamp(1, 120);
        }
        self.shared.cv.notify_all();
        let mut worker = self.worker.lock().unwrap();
        if worker.is_none() {
            let shared = self.shared.clone();
            *worker = Some(
                std::thread::Builder::new()
                    .name("lensbridge-vcam".into())
                    .spawn(move || worker_loop(shared))
                    .map_err(|_| windows::core::Error::from(E_OUTOFMEMORY))?,
            );
        }
        unsafe { self.queue().QueueEventParamVar(MEStreamStarted.0 as u32, &GUID::zeroed(), S_OK, std::ptr::null()) }
    }

    pub fn stop(&self) -> Result<()> {
        {
            let mut st = self.shared.state.lock().unwrap();
            if st.shutdown {
                return Err(MF_E_SHUTDOWN.into());
            }
            st.running = false;
            st.tokens.clear();
        }
        self.shared.cv.notify_all();
        unsafe { self.queue().QueueEventParamVar(MEStreamStopped.0 as u32, &GUID::zeroed(), S_OK, std::ptr::null()) }
    }

    pub fn shutdown(&self) {
        {
            let mut st = self.shared.state.lock().unwrap();
            st.shutdown = true;
            st.running = false;
            st.tokens.clear();
        }
        self.shared.cv.notify_all();
        if let Some(t) = self.worker.lock().unwrap().take() {
            let _ = t.join();
        }
        unsafe {
            let _ = self.queue().Shutdown();
        }
        self.set_source(None);
    }
}

fn make_sample(frames: &mut FrameSource, w: u32, h: u32, fps: u32, token: Option<&IUnknown>) -> Result<IMFSample> {
    unsafe {
        let size = lb_frame::nv12_size(w, h) as u32;
        let buffer = MFCreateMemoryBuffer(size)?;
        let mut ptr = std::ptr::null_mut();
        let mut max = 0u32;
        buffer.Lock(&mut ptr, Some(&mut max), None)?;
        if ptr.is_null() || max < size {
            let _ = buffer.Unlock();
            return Err(E_OUTOFMEMORY.into());
        }
        frames.fill(std::slice::from_raw_parts_mut(ptr, size as usize), w, h);
        buffer.Unlock()?;
        buffer.SetCurrentLength(size)?;

        let sample = MFCreateSample()?;
        sample.AddBuffer(&buffer)?;
        sample.SetSampleTime(MFGetSystemTime())?;
        sample.SetSampleDuration(10_000_000 / fps as i64)?;
        sample.SetUINT32(&MFSampleExtension_CleanPoint, 1)?;
        if let Some(t) = token {
            sample.SetUnknown(&MFSampleExtension_Token, t)?;
        }
        Ok(sample)
    }
}

fn worker_loop(shared: Arc<Shared>) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED).ok();
    }
    let mut frames = FrameSource::new();
    let mut last_sent = Instant::now() - Duration::from_secs(1);
    let mut was_running = false;
    loop {
        // 1. wait until streaming and a request is pending
        let (w, h, fps) = {
            let mut st = shared.state.lock().unwrap();
            loop {
                if st.shutdown {
                    break;
                }
                if st.running != was_running {
                    was_running = st.running;
                    frames.set_active(st.running, st.width, st.height);
                }
                if st.running && !st.tokens.is_empty() {
                    break;
                }
                st = shared.cv.wait_timeout(st, Duration::from_millis(200)).unwrap().0;
            }
            if st.shutdown {
                break;
            }
            (st.width, st.height, st.fps)
        };
        let frame_interval = Duration::from_nanos(1_000_000_000 / fps as u64);
        // 2. wait for a fresh frame, but never longer than one frame interval
        loop {
            let now = Instant::now();
            let since = now.duration_since(last_sent);
            if (frames.has_new_frame() && since >= MIN_GAP) || since >= frame_interval {
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        // 3. answer the oldest request
        let token = {
            let mut st = shared.state.lock().unwrap();
            if !st.running || st.shutdown {
                continue;
            }
            match st.tokens.pop_front() {
                Some(t) => t,
                None => continue,
            }
        };
        match make_sample(&mut frames, w, h, fps, token.as_ref().map(|t| &t.0)) {
            Ok(sample) => unsafe {
                let _ = shared.queue.0.QueueEventParamUnk(MEMediaSample.0 as u32, &GUID::zeroed(), S_OK, &sample);
            },
            Err(e) => unsafe {
                let _ = shared.queue.0.QueueEventParamVar(MEError.0 as u32, &GUID::zeroed(), e.code(), std::ptr::null());
            },
        }
        last_sent = Instant::now();
    }
    frames.set_active(false, 0, 0);
    unsafe { CoUninitialize() };
}

impl IMFMediaEventGenerator_Impl for MediaStream_Impl {
    fn GetEvent(&self, flags: MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS) -> Result<IMFMediaEvent> {
        unsafe { self.queue().GetEvent(flags.0) }
    }
    fn BeginGetEvent(&self, cb: Ref<IMFAsyncCallback>, state: Ref<IUnknown>) -> Result<()> {
        unsafe { self.queue().BeginGetEvent(cb.as_ref(), state.as_ref()) }
    }
    fn EndGetEvent(&self, result: Ref<IMFAsyncResult>) -> Result<IMFMediaEvent> {
        unsafe { self.queue().EndGetEvent(result.as_ref()) }
    }
    fn QueueEvent(&self, met: u32, ext: *const GUID, hr: HRESULT, value: *const PROPVARIANT) -> Result<()> {
        unsafe { self.queue().QueueEventParamVar(met, ext, hr, value) }
    }
}

impl IMFMediaStream_Impl for MediaStream_Impl {
    fn GetMediaSource(&self) -> Result<IMFMediaSource> {
        self.source.lock().unwrap().as_ref().map(|s| s.0.clone()).ok_or_else(|| MF_E_SHUTDOWN.into())
    }
    fn GetStreamDescriptor(&self) -> Result<IMFStreamDescriptor> {
        Ok(self.descriptor.0.clone())
    }
    fn RequestSample(&self, token: Ref<IUnknown>) -> Result<()> {
        {
            let mut st = self.shared.state.lock().unwrap();
            if st.shutdown {
                return Err(MF_E_SHUTDOWN.into());
            }
            if !st.running {
                return Err(MF_E_MEDIA_SOURCE_WRONGSTATE.into());
            }
            if st.tokens.len() > 16 {
                st.tokens.pop_front();
            }
            st.tokens.push_back(token.cloned().map(Agile));
        }
        self.shared.cv.notify_all();
        Ok(())
    }
}

impl IMFMediaStream2_Impl for MediaStream_Impl {
    fn SetStreamState(&self, value: MF_STREAM_STATE) -> Result<()> {
        let mut st = self.shared.state.lock().unwrap();
        if st.shutdown {
            return Err(MF_E_SHUTDOWN.into());
        }
        st.running = value == MF_STREAM_STATE_RUNNING;
        if !st.running {
            st.tokens.clear();
        }
        drop(st);
        self.shared.cv.notify_all();
        Ok(())
    }
    fn GetStreamState(&self) -> Result<MF_STREAM_STATE> {
        let st = self.shared.state.lock().unwrap();
        if st.shutdown {
            return Err(MF_E_SHUTDOWN.into());
        }
        Ok(if st.running { MF_STREAM_STATE_RUNNING } else { MF_STREAM_STATE_STOPPED })
    }
}

impl IKsControl_Impl for MediaStream_Impl {
    fn KsProperty(&self, _p: *const KSIDENTIFIER, _pl: u32, _d: *mut core::ffi::c_void, _dl: u32, _r: *mut u32) -> Result<()> {
        Err(E_SET_NOT_FOUND.into())
    }
    fn KsMethod(&self, _p: *const KSIDENTIFIER, _pl: u32, _d: *mut core::ffi::c_void, _dl: u32, _r: *mut u32) -> Result<()> {
        Err(E_SET_NOT_FOUND.into())
    }
    fn KsEvent(&self, _p: *const KSIDENTIFIER, _pl: u32, _d: *mut core::ffi::c_void, _dl: u32, _r: *mut u32) -> Result<()> {
        Err(E_SET_NOT_FOUND.into())
    }
}
