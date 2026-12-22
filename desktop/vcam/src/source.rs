//! The media source object the Frame Server talks to.
use crate::{stream::MediaStream, Agile, ObjectCount, E_SET_NOT_FOUND};
use std::sync::Mutex;
use windows::{
    core::{implement, ComObject, IUnknown, Interface, Ref, Result, BOOL, GUID, HRESULT},
    Win32::{
        Foundation::{E_OUTOFMEMORY, E_POINTER, S_OK},
        Media::{
            KernelStreaming::{IKsControl, IKsControl_Impl, KSIDENTIFIER},
            MediaFoundation::*,
        },
        System::Com::StructuredStorage::PROPVARIANT,
    },
};

struct State {
    shutdown: bool,
    started_once: bool,
}

#[implement(IMFMediaSourceEx, IMFGetService, IKsControl)]
pub struct MediaSource {
    state: Mutex<State>,
    queue: Agile<IMFMediaEventQueue>,
    pd: Agile<IMFPresentationDescriptor>,
    attributes: Agile<IMFAttributes>,
    stream: ComObject<MediaStream>,
    _count: ObjectCount,
}

impl MediaSource {
    pub fn create(activator_attrs: &IMFAttributes) -> Result<IMFMediaSource> {
        unsafe {
            let stream = ComObject::new(MediaStream::new()?);
            let pd = MFCreatePresentationDescriptor(Some(&[Some(stream.descriptor().clone())]))?;
            pd.SelectStream(0)?;
            let mut attrs = None;
            MFCreateAttributes(&mut attrs, 4)?;
            let attributes = attrs.ok_or_else(|| windows::core::Error::from(E_OUTOFMEMORY))?;
            activator_attrs.CopyAllItems(&attributes)?;
            let source = ComObject::new(MediaSource {
                state: Mutex::new(State { shutdown: false, started_once: false }),
                queue: Agile(MFCreateEventQueue()?),
                pd: Agile(pd),
                attributes: Agile(attributes),
                stream: stream.clone(),
                _count: ObjectCount::new(),
            });
            let ex: IMFMediaSourceEx = source.to_interface();
            let iface: IMFMediaSource = ex.cast()?;
            // stream -> source reference is released again in Shutdown()
            stream.set_source(Some(iface.clone()));
            Ok(iface)
        }
    }

    fn check(&self) -> Result<()> {
        if self.state.lock().unwrap().shutdown {
            Err(MF_E_SHUTDOWN.into())
        } else {
            Ok(())
        }
    }
}

fn frame_format(t: &IMFMediaType) -> Result<(u32, u32, u32)> {
    let v = unsafe { t.GetUINT64(&MF_MT_FRAME_SIZE)? };
    let r = unsafe { t.GetUINT64(&MF_MT_FRAME_RATE).unwrap_or(((lb_frame::FPS as u64) << 32) | 1) };
    let (num, den) = ((r >> 32) as u32, (r & 0xffff_ffff) as u32);
    Ok(((v >> 32) as u32, (v & 0xffff_ffff) as u32, (num / den.max(1)).max(1)))
}

impl IMFMediaEventGenerator_Impl for MediaSource_Impl {
    fn GetEvent(&self, flags: MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS) -> Result<IMFMediaEvent> {
        unsafe { self.queue.GetEvent(flags.0) }
    }
    fn BeginGetEvent(&self, cb: Ref<IMFAsyncCallback>, state: Ref<IUnknown>) -> Result<()> {
        unsafe { self.queue.BeginGetEvent(cb.as_ref(), state.as_ref()) }
    }
    fn EndGetEvent(&self, result: Ref<IMFAsyncResult>) -> Result<IMFMediaEvent> {
        unsafe { self.queue.EndGetEvent(result.as_ref()) }
    }
    fn QueueEvent(&self, met: u32, ext: *const GUID, hr: HRESULT, value: *const PROPVARIANT) -> Result<()> {
        unsafe { self.queue.QueueEventParamVar(met, ext, hr, value) }
    }
}

impl IMFMediaSource_Impl for MediaSource_Impl {
    fn GetCharacteristics(&self) -> Result<u32> {
        self.check()?;
        Ok(MFMEDIASOURCE_IS_LIVE.0 as u32)
    }

    fn CreatePresentationDescriptor(&self) -> Result<IMFPresentationDescriptor> {
        self.check()?;
        unsafe { self.pd.Clone() }
    }

    fn Start(&self, pd: Ref<IMFPresentationDescriptor>, time_format: *const GUID, _start: *const PROPVARIANT) -> Result<()> {
        self.check()?;
        let pd = pd.ok().map_err(|_| windows::core::Error::from(E_POINTER))?;
        if !time_format.is_null() && unsafe { *time_format } != GUID::zeroed() {
            return Err(MF_E_UNSUPPORTED_TIME_FORMAT.into());
        }
        unsafe {
            let count = pd.GetStreamDescriptorCount()?;
            for i in 0..count {
                let mut selected = BOOL(0);
                let mut sd = None;
                pd.GetStreamDescriptorByIndex(i, &mut selected, &mut sd)?;
                let Some(sd) = sd else { continue };
                if sd.GetStreamIdentifier()? != 0 {
                    return Err(MF_E_INVALIDSTREAMNUMBER.into());
                }
                if selected.as_bool() {
                    self.pd.SelectStream(0)?;
                    let mt = sd.GetMediaTypeHandler()?.GetCurrentMediaType()?;
                    let (w, h, fps) = frame_format(&mt)?;
                    let first = {
                        let mut st = self.state.lock().unwrap();
                        let first = !st.started_once;
                        st.started_once = true;
                        first
                    };
                    let unk: IUnknown = self.stream.to_interface();
                    let ev = if first { MENewStream } else { MEUpdatedStream };
                    self.queue.QueueEventParamUnk(ev.0 as u32, &GUID::zeroed(), S_OK, &unk)?;
                    self.stream.start(w, h, fps)?;
                } else {
                    self.pd.DeselectStream(0)?;
                    let _ = self.stream.stop();
                }
            }
            let now = PROPVARIANT::from(MFGetSystemTime());
            self.queue.QueueEventParamVar(MESourceStarted.0 as u32, &GUID::zeroed(), S_OK, &now)
        }
    }

    fn Stop(&self) -> Result<()> {
        self.check()?;
        let _ = self.stream.stop();
        unsafe { self.queue.QueueEventParamVar(MESourceStopped.0 as u32, &GUID::zeroed(), S_OK, std::ptr::null()) }
    }

    fn Pause(&self) -> Result<()> {
        self.check()?;
        Err(MF_E_INVALID_STATE_TRANSITION.into())
    }

    fn Shutdown(&self) -> Result<()> {
        {
            let mut st = self.state.lock().unwrap();
            if st.shutdown {
                return Ok(());
            }
            st.shutdown = true;
        }
        self.stream.shutdown();
        unsafe { self.queue.Shutdown() }
    }
}

impl IMFMediaSourceEx_Impl for MediaSource_Impl {
    fn GetSourceAttributes(&self) -> Result<IMFAttributes> {
        self.check()?;
        Ok(self.attributes.0.clone())
    }
    fn GetStreamAttributes(&self, id: u32) -> Result<IMFAttributes> {
        self.check()?;
        if id != 0 {
            return Err(MF_E_INVALIDSTREAMNUMBER.into());
        }
        Ok(self.stream.attributes.0.clone())
    }
    fn SetD3DManager(&self, _manager: Ref<IUnknown>) -> Result<()> {
        self.check()?;
        Ok(()) // we deliver system-memory samples
    }
}

impl IMFGetService_Impl for MediaSource_Impl {
    fn GetService(&self, _service: *const GUID, _riid: *const GUID, ppv: *mut *mut core::ffi::c_void) -> Result<()> {
        if !ppv.is_null() {
            unsafe { *ppv = std::ptr::null_mut() };
        }
        Err(MF_E_UNSUPPORTED_SERVICE.into())
    }
}

impl IKsControl_Impl for MediaSource_Impl {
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
