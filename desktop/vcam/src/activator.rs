//! `IMFActivate` handed to the Frame Server; creates the media source on demand.
//! IMFActivate derives from IMFAttributes, so every attribute call is forwarded
//! to an inner attribute store.
use crate::{source::MediaSource, Agile, ObjectCount};
use std::sync::Mutex;
use windows::{
    core::{implement, IUnknown, Interface, Ref, Result, BOOL, GUID, PCWSTR, PWSTR},
    Win32::{
        Media::MediaFoundation::*,
        System::Com::StructuredStorage::PROPVARIANT,
    },
};

#[implement(IMFActivate)]
pub struct Activator {
    attrs: Agile<IMFAttributes>,
    source: Mutex<Option<Agile<IMFMediaSource>>>,
    _count: ObjectCount,
}

impl Activator {
    pub fn create() -> Result<IMFActivate> {
        let mut attrs = None;
        unsafe { MFCreateAttributes(&mut attrs, 4)? };
        let attrs = attrs.ok_or_else(|| windows::core::Error::from(windows::Win32::Foundation::E_OUTOFMEMORY))?;
        unsafe {
            attrs.SetUINT32(&MF_VIRTUALCAMERA_PROVIDE_ASSOCIATED_CAMERA_SOURCES, 1)?;
            attrs.SetGUID(&MFT_TRANSFORM_CLSID_Attribute, &crate::CLSID_VCAM)?;
        }
        Ok(Activator { attrs: Agile(attrs), source: Mutex::new(None), _count: ObjectCount::new() }.into())
    }
}

impl IMFActivate_Impl for Activator_Impl {
    fn ActivateObject(&self, riid: *const GUID, ppv: *mut *mut core::ffi::c_void) -> Result<()> {
        let mut src = self.source.lock().unwrap();
        if src.is_none() {
            *src = Some(Agile(MediaSource::create(&self.attrs)?));
        }
        unsafe { src.as_ref().unwrap().query(riid, ppv).ok() }
    }

    fn ShutdownObject(&self) -> Result<()> {
        if let Some(s) = self.source.lock().unwrap().take() {
            unsafe {
                let _ = s.Shutdown();
            }
        }
        Ok(())
    }

    fn DetachObject(&self) -> Result<()> {
        self.source.lock().unwrap().take();
        Ok(())
    }
}

/// Raw forwarding through the inner store's vtable keeps exact ABI semantics.
macro_rules! fwd {
    ($s:ident . $m:ident ( $($a:expr),* )) => {
        unsafe { (Interface::vtable(&$s.attrs.0).$m)(Interface::as_raw(&$s.attrs.0) $(, $a)*).ok() }
    };
}

fn raw<T: Interface>(r: &Ref<T>) -> *mut core::ffi::c_void {
    r.as_ref().map(|i| i.as_raw()).unwrap_or(std::ptr::null_mut())
}

impl IMFAttributes_Impl for Activator_Impl {
    fn GetItem(&self, k: *const GUID, v: *mut PROPVARIANT) -> Result<()> {
        fwd!(self.GetItem(k, v))
    }
    fn GetItemType(&self, k: *const GUID) -> Result<MF_ATTRIBUTE_TYPE> {
        unsafe { self.attrs.GetItemType(k) }
    }
    fn CompareItem(&self, k: *const GUID, v: *const PROPVARIANT) -> Result<BOOL> {
        unsafe { self.attrs.CompareItem(k, v) }
    }
    fn Compare(&self, theirs: Ref<IMFAttributes>, t: MF_ATTRIBUTES_MATCH_TYPE) -> Result<BOOL> {
        let mut r = BOOL(0);
        fwd!(self.Compare(raw::<IMFAttributes>(&theirs), t, &mut r))?;
        Ok(r)
    }
    fn GetUINT32(&self, k: *const GUID) -> Result<u32> {
        unsafe { self.attrs.GetUINT32(k) }
    }
    fn GetUINT64(&self, k: *const GUID) -> Result<u64> {
        unsafe { self.attrs.GetUINT64(k) }
    }
    fn GetDouble(&self, k: *const GUID) -> Result<f64> {
        unsafe { self.attrs.GetDouble(k) }
    }
    fn GetGUID(&self, k: *const GUID) -> Result<GUID> {
        unsafe { self.attrs.GetGUID(k) }
    }
    fn GetStringLength(&self, k: *const GUID) -> Result<u32> {
        unsafe { self.attrs.GetStringLength(k) }
    }
    fn GetString(&self, k: *const GUID, buf: PWSTR, cch: u32, len: *mut u32) -> Result<()> {
        fwd!(self.GetString(k, buf, cch, len))
    }
    fn GetAllocatedString(&self, k: *const GUID, s: *mut PWSTR, len: *mut u32) -> Result<()> {
        fwd!(self.GetAllocatedString(k, s, len))
    }
    fn GetBlobSize(&self, k: *const GUID) -> Result<u32> {
        unsafe { self.attrs.GetBlobSize(k) }
    }
    fn GetBlob(&self, k: *const GUID, buf: *mut u8, size: u32, out: *mut u32) -> Result<()> {
        fwd!(self.GetBlob(k, buf, size, out))
    }
    fn GetAllocatedBlob(&self, k: *const GUID, buf: *mut *mut u8, size: *mut u32) -> Result<()> {
        fwd!(self.GetAllocatedBlob(k, buf, size))
    }
    fn GetUnknown(&self, k: *const GUID, riid: *const GUID, ppv: *mut *mut core::ffi::c_void) -> Result<()> {
        fwd!(self.GetUnknown(k, riid, ppv))
    }
    fn SetItem(&self, k: *const GUID, v: *const PROPVARIANT) -> Result<()> {
        fwd!(self.SetItem(k, v))
    }
    fn DeleteItem(&self, k: *const GUID) -> Result<()> {
        fwd!(self.DeleteItem(k))
    }
    fn DeleteAllItems(&self) -> Result<()> {
        fwd!(self.DeleteAllItems())
    }
    fn SetUINT32(&self, k: *const GUID, v: u32) -> Result<()> {
        fwd!(self.SetUINT32(k, v))
    }
    fn SetUINT64(&self, k: *const GUID, v: u64) -> Result<()> {
        fwd!(self.SetUINT64(k, v))
    }
    fn SetDouble(&self, k: *const GUID, v: f64) -> Result<()> {
        fwd!(self.SetDouble(k, v))
    }
    fn SetGUID(&self, k: *const GUID, v: *const GUID) -> Result<()> {
        fwd!(self.SetGUID(k, v))
    }
    fn SetString(&self, k: *const GUID, v: &PCWSTR) -> Result<()> {
        fwd!(self.SetString(k, *v))
    }
    fn SetBlob(&self, k: *const GUID, buf: *const u8, size: u32) -> Result<()> {
        fwd!(self.SetBlob(k, buf, size))
    }
    fn SetUnknown(&self, k: *const GUID, unk: Ref<IUnknown>) -> Result<()> {
        fwd!(self.SetUnknown(k, raw::<IUnknown>(&unk)))
    }
    fn LockStore(&self) -> Result<()> {
        fwd!(self.LockStore())
    }
    fn UnlockStore(&self) -> Result<()> {
        fwd!(self.UnlockStore())
    }
    fn GetCount(&self) -> Result<u32> {
        unsafe { self.attrs.GetCount() }
    }
    fn GetItemByIndex(&self, i: u32, k: *mut GUID, v: *mut PROPVARIANT) -> Result<()> {
        fwd!(self.GetItemByIndex(i, k, v))
    }
    fn CopyAllItems(&self, dest: Ref<IMFAttributes>) -> Result<()> {
        fwd!(self.CopyAllItems(raw::<IMFAttributes>(&dest)))
    }
}
