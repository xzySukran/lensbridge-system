//! `lensbridge_vcam.dll` – a Media Foundation media source exposed to every
//! camera app through the Windows 11 Frame Server (`MFCreateVirtualCamera`).
//!
//! Architecture (no kernel driver needed):
//! ```text
//!  LensBridge app ──(shared memory, NV12)──► this DLL (in Frame Server svc) ──► Zoom / Teams / OBS / browser
//! ```
//! COM objects: ClassFactory -> Activator (IMFActivate) -> MediaSource (IMFMediaSourceEx)
//! -> MediaStream (IMFMediaStream2). The stream delivers NV12 samples from
//! [`frames::FrameSource`].
#![allow(non_snake_case)]
#![cfg(any(windows, feature = "check"))]

mod activator;
mod frames;
mod reg;
mod source;
mod stream;

use std::sync::atomic::{AtomicIsize, AtomicPtr, Ordering};
use windows::{
    core::{implement, Interface, Ref, BOOL, GUID, HRESULT},
    Win32::{
        Foundation::{CLASS_E_CLASSNOTAVAILABLE, CLASS_E_NOAGGREGATION, E_POINTER, HINSTANCE, S_FALSE, S_OK},
        Media::MediaFoundation::IMFActivate,
        System::{
            Com::{IClassFactory, IClassFactory_Impl},
            LibraryLoader::DisableThreadLibraryCalls,
            SystemServices::DLL_PROCESS_ATTACH,
        },
    },
};

pub const CLSID_VCAM: GUID = GUID::from_u128(lb_frame::VCAM_CLSID_U128);

static MODULE: AtomicPtr<core::ffi::c_void> = AtomicPtr::new(std::ptr::null_mut());
static LOCKS: AtomicIsize = AtomicIsize::new(0);
/// Live COM objects created by this DLL (DllCanUnloadNow).
pub(crate) static OBJECTS: AtomicIsize = AtomicIsize::new(0);

pub(crate) struct ObjectCount;
impl ObjectCount {
    pub fn new() -> Self {
        OBJECTS.fetch_add(1, Ordering::AcqRel);
        Self
    }
}
impl Drop for ObjectCount {
    fn drop(&mut self) {
        OBJECTS.fetch_sub(1, Ordering::AcqRel);
    }
}

pub(crate) fn module() -> HINSTANCE {
    HINSTANCE(MODULE.load(Ordering::Acquire))
}

/// Wrapper for Media Foundation interface pointers held by our COM objects.
///
/// `#[implement]` requires `Send + Sync`. Every MF object we store (attribute
/// stores, event queues, descriptors, our own objects) is free-threaded, and the
/// DLL is registered with `ThreadingModel=Both`, so sharing them is sound.
pub struct Agile<T>(pub T);
unsafe impl<T> Send for Agile<T> {}
unsafe impl<T> Sync for Agile<T> {}
impl<T> std::ops::Deref for Agile<T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.0
    }
}
impl<T: Clone> Clone for Agile<T> {
    fn clone(&self) -> Self {
        Agile(self.0.clone())
    }
}

/// `HRESULT_FROM_WIN32(ERROR_SET_NOT_FOUND)` – the standard "no such KS property" answer.
pub(crate) const E_SET_NOT_FOUND: HRESULT = HRESULT(0x8007_0492u32 as i32);

#[no_mangle]
extern "system" fn DllMain(hinst: HINSTANCE, reason: u32, _reserved: *mut core::ffi::c_void) -> BOOL {
    if reason == DLL_PROCESS_ATTACH {
        MODULE.store(hinst.0, Ordering::Release);
        unsafe {
            let _ = DisableThreadLibraryCalls(hinst.into());
        }
    }
    BOOL(1)
}

#[implement(IClassFactory)]
struct ClassFactory;

impl IClassFactory_Impl for ClassFactory_Impl {
    fn CreateInstance(
        &self,
        outer: Ref<windows::core::IUnknown>,
        riid: *const GUID,
        ppv: *mut *mut core::ffi::c_void,
    ) -> windows::core::Result<()> {
        if ppv.is_null() || riid.is_null() {
            return Err(E_POINTER.into());
        }
        unsafe { *ppv = std::ptr::null_mut() };
        if !outer.is_null() {
            return Err(CLASS_E_NOAGGREGATION.into());
        }
        let activator: IMFActivate = activator::Activator::create()?;
        unsafe { activator.query(riid, ppv).ok() }
    }

    fn LockServer(&self, lock: BOOL) -> windows::core::Result<()> {
        if lock.as_bool() {
            LOCKS.fetch_add(1, Ordering::AcqRel);
        } else {
            LOCKS.fetch_sub(1, Ordering::AcqRel);
        }
        Ok(())
    }
}

#[no_mangle]
unsafe extern "system" fn DllGetClassObject(rclsid: *const GUID, riid: *const GUID, ppv: *mut *mut core::ffi::c_void) -> HRESULT {
    if rclsid.is_null() || riid.is_null() || ppv.is_null() {
        return E_POINTER;
    }
    unsafe {
        *ppv = std::ptr::null_mut();
        if *rclsid != CLSID_VCAM {
            return CLASS_E_CLASSNOTAVAILABLE;
        }
        let factory: IClassFactory = ClassFactory.into();
        factory.query(riid, ppv)
    }
}

#[no_mangle]
extern "system" fn DllCanUnloadNow() -> HRESULT {
    if OBJECTS.load(Ordering::Acquire) > 0 || LOCKS.load(Ordering::Acquire) > 0 {
        S_FALSE
    } else {
        S_OK
    }
}

#[no_mangle]
extern "system" fn DllRegisterServer() -> HRESULT {
    match reg::register() {
        Ok(()) => S_OK,
        Err(e) => e.code(),
    }
}

#[no_mangle]
extern "system" fn DllUnregisterServer() -> HRESULT {
    match reg::unregister() {
        Ok(()) => S_OK,
        Err(e) => e.code(),
    }
}
