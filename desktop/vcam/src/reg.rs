//! COM registration under HKLM (the Frame Server runs as LocalService and
//! cannot see per-user HKCU registrations). Called by `regsvr32`.
use windows::{
    core::{Result, HSTRING, PCWSTR},
    Win32::{
        Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS, MAX_PATH, WIN32_ERROR},
        System::{
            LibraryLoader::GetModuleFileNameW,
            Registry::{
                RegCloseKey, RegCreateKeyExW, RegDeleteTreeW, RegSetValueExW, HKEY, HKEY_LOCAL_MACHINE, KEY_WRITE,
                REG_OPTION_NON_VOLATILE, REG_SZ,
            },
        },
    },
};

fn clsid_key() -> String {
    format!("SOFTWARE\\Classes\\CLSID\\{}", lb_frame::VCAM_CLSID_STR)
}

fn check(e: WIN32_ERROR) -> Result<()> {
    if e == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(e.to_hresult().into())
    }
}

fn set_string(key: HKEY, name: Option<&str>, value: &str) -> Result<()> {
    let wide: Vec<u16> = value.encode_utf16().chain(std::iter::once(0)).collect();
    let bytes = unsafe { std::slice::from_raw_parts(wide.as_ptr() as *const u8, wide.len() * 2) };
    let name_h = name.map(HSTRING::from);
    let name_p = name_h.as_ref().map(|h| PCWSTR(h.as_ptr())).unwrap_or(PCWSTR::null());
    check(unsafe { RegSetValueExW(key, name_p, None, REG_SZ, Some(bytes)) })
}

fn create_key(path: &str) -> Result<HKEY> {
    let mut key = HKEY::default();
    check(unsafe {
        RegCreateKeyExW(
            HKEY_LOCAL_MACHINE,
            &HSTRING::from(path),
            None,
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_WRITE,
            None,
            &mut key,
            None,
        )
    })?;
    Ok(key)
}

pub fn register() -> Result<()> {
    let mut buf = [0u16; MAX_PATH as usize * 4];
    let n = unsafe { GetModuleFileNameW(Some(crate::module().into()), &mut buf) } as usize;
    if n == 0 {
        return Err(windows::core::Error::from_thread());
    }
    let path = String::from_utf16_lossy(&buf[..n]);

    let root = create_key(&clsid_key())?;
    let r = set_string(root, None, "LensBridge Camera Source");
    unsafe {
        let _ = RegCloseKey(root);
    }
    r?;
    let inproc = create_key(&format!("{}\\InprocServer32", clsid_key()))?;
    let r = set_string(inproc, None, &path).and_then(|_| set_string(inproc, Some("ThreadingModel"), "Both"));
    unsafe {
        let _ = RegCloseKey(inproc);
    }
    r
}

pub fn unregister() -> Result<()> {
    let e = unsafe { RegDeleteTreeW(HKEY_LOCAL_MACHINE, &HSTRING::from(clsid_key())) };
    if e == ERROR_FILE_NOT_FOUND {
        return Ok(());
    }
    check(e)
}
