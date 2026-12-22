//! Windows backend of the installer: files, camera driver, firewall rule, shortcuts,
//! "Apps & features" entry.
use crate::{
    steps::{Backend, Mode, Options, Step},
    APP_NAME, VERSION,
};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};
use windows::{
    core::{Interface, BSTR, HSTRING, PCWSTR},
    Win32::{
        Foundation::{ERROR_SUCCESS, VARIANT_TRUE, WIN32_ERROR},
        NetworkManagement::WindowsFirewall::{
            INetFwPolicy2, INetFwRule, NetFwPolicy2, NetFwRule, NET_FW_ACTION_ALLOW, NET_FW_IP_PROTOCOL_ANY,
            NET_FW_PROFILE2_ALL, NET_FW_RULE_DIR_IN,
        },
        Storage::FileSystem::{MoveFileExW, MOVEFILE_DELAY_UNTIL_REBOOT},
        System::{
            Com::{CoCreateInstance, CoInitializeEx, IPersistFile, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED},
            Registry::{
                RegCloseKey, RegCreateKeyExW, RegDeleteTreeW, RegGetValueW, RegSetValueExW, HKEY, HKEY_LOCAL_MACHINE,
                KEY_WRITE, REG_DWORD, REG_OPTION_NON_VOLATILE, REG_SZ, RRF_RT_REG_SZ,
            },
        },
        UI::{
            Shell::{IShellLinkW, ShellLink},
            WindowsAndMessaging::{MessageBoxW, IDYES, MB_ICONERROR, MB_ICONINFORMATION, MB_ICONQUESTION, MB_OK, MB_YESNO},
        },
    },
};

const PUBLISHER: &str = "LensBridge";
const APP_EXE: &str = "lensbridge.exe";
const VCAM_DLL: &str = "lensbridge_vcam.dll";
const UNINSTALLER: &str = "uninstall.exe";
const UNINSTALL_KEY: &str = "SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\LensBridge";
const FIREWALL_RULE: &str = "LensBridge";
/// Windows 11 – required by MFCreateVirtualCamera.
const MIN_BUILD: u32 = 22000;

static APP_Z: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/lensbridge.exe.z"));
static DLL_Z: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/lensbridge_vcam.dll.z"));

fn unpack(z: &[u8], what: &str) -> Result<Vec<u8>, String> {
    miniz_oxide::inflate::decompress_to_vec(z).map_err(|e| format!("{what} rusak di dalam installer: {e:?}"))
}

// ---------------------------------------------------------------------------
// helpers
// ---------------------------------------------------------------------------

fn install_path() -> PathBuf {
    let pf = std::env::var("ProgramW6432").or_else(|_| std::env::var("ProgramFiles")).unwrap_or_else(|_| "C:\\Program Files".into());
    PathBuf::from(pf).join(APP_NAME)
}

fn system32(exe: &str) -> PathBuf {
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
    PathBuf::from(root).join("System32").join(exe)
}

fn start_menu_link() -> PathBuf {
    let pd = std::env::var("ProgramData").unwrap_or_else(|_| "C:\\ProgramData".into());
    PathBuf::from(pd).join("Microsoft\\Windows\\Start Menu\\Programs").join(format!("{APP_NAME}.lnk"))
}

fn hidden(cmd: &mut Command) -> &mut Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    cmd
}

fn regsvr32(dll: &Path, unregister: bool) -> Result<(), String> {
    let mut cmd = Command::new(system32("regsvr32.exe"));
    cmd.arg("/s");
    if unregister {
        cmd.arg("/u");
    }
    let status = hidden(cmd.arg(dll)).status().map_err(|e| format!("regsvr32: {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("pendaftaran driver kamera gagal (regsvr32 kode {:?})", status.code()))
    }
}

fn stop_app() {
    let _ = hidden(Command::new(system32("taskkill.exe")).args(["/F", "/IM", APP_EXE])).status();
}

fn hs(p: &Path) -> HSTRING {
    HSTRING::from(p.to_string_lossy().as_ref())
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn check(e: WIN32_ERROR, what: &str) -> Result<(), String> {
    if e == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(format!("{what}: kode {}", e.0))
    }
}

/// Write a file even if an old copy is still loaded (e.g. the camera DLL held by the
/// Frame Server): the old file is renamed and deleted at the next reboot.
fn write_replace(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if fs::write(path, bytes).is_ok() {
        return Ok(());
    }
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let old = path.with_extension(format!("old{stamp}"));
    fs::rename(path, &old).map_err(|e| format!("{} sedang dipakai: {e}", path.display()))?;
    unsafe {
        let _ = MoveFileExW(&hs(&old), PCWSTR::null(), MOVEFILE_DELAY_UNTIL_REBOOT);
    }
    fs::write(path, bytes).map_err(|e| format!("menulis {}: {e}", path.display()))
}

fn windows_build() -> u32 {
    let mut buf = [0u16; 32];
    let mut len = (buf.len() * 2) as u32;
    let r = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            &HSTRING::from("SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion"),
            &HSTRING::from("CurrentBuildNumber"),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut len),
        )
    };
    if r != ERROR_SUCCESS {
        return 0;
    }
    String::from_utf16_lossy(&buf[..(len as usize / 2).saturating_sub(1)]).trim().parse().unwrap_or(0)
}

fn reg_key(path: &str) -> Result<HKEY, String> {
    let mut key = HKEY::default();
    check(
        unsafe {
            RegCreateKeyExW(HKEY_LOCAL_MACHINE, &HSTRING::from(path), None, PCWSTR::null(), REG_OPTION_NON_VOLATILE, KEY_WRITE, None, &mut key, None)
        },
        "registry",
    )?;
    Ok(key)
}

fn reg_str(key: HKEY, name: &str, value: &str) -> Result<(), String> {
    let w = wide(value);
    let bytes = unsafe { std::slice::from_raw_parts(w.as_ptr().cast::<u8>(), w.len() * 2) };
    check(unsafe { RegSetValueExW(key, &HSTRING::from(name), None, REG_SZ, Some(bytes)) }, "registry")
}

fn reg_dword(key: HKEY, name: &str, value: u32) -> Result<(), String> {
    check(unsafe { RegSetValueExW(key, &HSTRING::from(name), None, REG_DWORD, Some(&value.to_le_bytes())) }, "registry")
}

fn create_shortcut(target: &Path, link: &Path) -> Result<(), String> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok();
        let sl: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).map_err(|e| e.to_string())?;
        sl.SetPath(&hs(target)).map_err(|e| e.to_string())?;
        if let Some(dir) = target.parent() {
            sl.SetWorkingDirectory(&hs(dir)).map_err(|e| e.to_string())?;
        }
        sl.SetDescription(&HSTRING::from("Kamera iPhone/iPad sebagai webcam")).map_err(|e| e.to_string())?;
        let pf: IPersistFile = sl.cast().map_err(|e| e.to_string())?;
        pf.Save(&hs(link), true).map_err(|e| e.to_string())
    }
}

/// Start the app as the logged-in user (not elevated) via Explorer.
fn launch_unelevated(exe: &Path) {
    let _ = Command::new(std::env::var("SystemRoot").map(|r| format!("{r}\\explorer.exe")).unwrap_or("explorer.exe".into()))
        .arg(exe)
        .spawn();
}


fn desktop_link() -> PathBuf {
    let public = std::env::var("PUBLIC").unwrap_or_else(|_| "C:\\Users\\Public".into());
    PathBuf::from(public).join("Desktop").join(format!("{APP_NAME}.lnk"))
}

fn com_init() {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok();
    }
}

/// Inbound allow rule for lensbridge.exe (all profiles, UDP+TCP), so the iPhone can reach
/// the PC directly over Wi-Fi and Windows never shows the "allow access" prompt.
fn firewall_add(app: &Path) -> Result<(), String> {
    com_init();
    unsafe {
        let policy: INetFwPolicy2 = CoCreateInstance(&NetFwPolicy2, None, CLSCTX_INPROC_SERVER).map_err(|e| e.to_string())?;
        let rules = policy.Rules().map_err(|e| e.to_string())?;
        while rules.Item(&BSTR::from(FIREWALL_RULE)).is_ok() {
            rules.Remove(&BSTR::from(FIREWALL_RULE)).map_err(|e| e.to_string())?;
        }
        let rule: INetFwRule = CoCreateInstance(&NetFwRule, None, CLSCTX_INPROC_SERVER).map_err(|e| e.to_string())?;
        rule.SetName(&BSTR::from(FIREWALL_RULE)).map_err(|e| e.to_string())?;
        rule.SetDescription(&BSTR::from("Koneksi video langsung dari iPhone/iPad (WebRTC)")).map_err(|e| e.to_string())?;
        rule.SetApplicationName(&BSTR::from(app.to_string_lossy().as_ref())).map_err(|e| e.to_string())?;
        rule.SetProtocol(NET_FW_IP_PROTOCOL_ANY.0).map_err(|e| e.to_string())?;
        rule.SetDirection(NET_FW_RULE_DIR_IN).map_err(|e| e.to_string())?;
        rule.SetAction(NET_FW_ACTION_ALLOW).map_err(|e| e.to_string())?;
        rule.SetProfiles(NET_FW_PROFILE2_ALL.0).map_err(|e| e.to_string())?;
        rule.SetGrouping(&BSTR::from(APP_NAME)).map_err(|e| e.to_string())?;
        rule.SetEdgeTraversal(VARIANT_TRUE).map_err(|e| e.to_string())?;
        rule.SetEnabled(VARIANT_TRUE).map_err(|e| e.to_string())?;
        rules.Add(&rule).map_err(|e| e.to_string())
    }
}

fn firewall_remove() {
    com_init();
    unsafe {
        if let Ok(policy) = CoCreateInstance::<_, INetFwPolicy2>(&NetFwPolicy2, None, CLSCTX_INPROC_SERVER) {
            if let Ok(rules) = policy.Rules() {
                for _ in 0..8 {
                    if rules.Remove(&BSTR::from(FIREWALL_RULE)).is_err() || rules.Item(&BSTR::from(FIREWALL_RULE)).is_err() {
                        break;
                    }
                }
            }
        }
    }
}

fn register(dir: &Path) -> Result<(), String> {
    let app = dir.join(APP_EXE);
    let un = dir.join(UNINSTALLER);
    let key = reg_key(UNINSTALL_KEY)?;
    let size_kb = ((APP_Z.len() + DLL_Z.len()) * 3 / 1024) as u32;
    let r = (|| {
        reg_str(key, "DisplayName", APP_NAME)?;
        reg_str(key, "DisplayVersion", VERSION)?;
        reg_str(key, "Publisher", PUBLISHER)?;
        reg_str(key, "DisplayIcon", &format!("{},0", app.display()))?;
        reg_str(key, "InstallLocation", &dir.display().to_string())?;
        reg_str(key, "UninstallString", &format!("\"{}\" --uninstall", un.display()))?;
        reg_str(key, "QuietUninstallString", &format!("\"{}\" --uninstall /S", un.display()))?;
        reg_dword(key, "NoModify", 1)?;
        reg_dword(key, "NoRepair", 1)?;
        reg_dword(key, "EstimatedSize", size_kb)
    })();
    unsafe {
        let _ = RegCloseKey(key);
    }
    r
}

fn read_installed_version() -> Option<String> {
    let mut buf = [0u16; 64];
    let mut len = (buf.len() * 2) as u32;
    let r = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            &HSTRING::from(UNINSTALL_KEY),
            &HSTRING::from("DisplayVersion"),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut len),
        )
    };
    (r == ERROR_SUCCESS).then(|| String::from_utf16_lossy(&buf[..(len as usize / 2).saturating_sub(1)]))
}

/// `%APPDATA%\\LensBridge` and `%LOCALAPPDATA%\\LensBridge` of every profile on this PC
/// (the uninstaller runs elevated, possibly as another administrator account).
fn user_data_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    for var in ["APPDATA", "LOCALAPPDATA"] {
        if let Ok(v) = std::env::var(var) {
            dirs.push(PathBuf::from(v).join(APP_NAME));
        }
    }
    let users = std::env::var("PUBLIC")
        .ok()
        .and_then(|p| PathBuf::from(p).parent().map(Path::to_path_buf))
        .unwrap_or_else(|| PathBuf::from("C:\\Users"));
    if let Ok(rd) = fs::read_dir(users) {
        for e in rd.flatten() {
            let base = e.path().join("AppData");
            dirs.push(base.join("Roaming").join(APP_NAME));
            dirs.push(base.join("Local").join(APP_NAME));
        }
    }
    dirs.sort();
    dirs.dedup();
    dirs
}

pub struct Windows;

impl Backend for Windows {
    fn install_dir(&self) -> String {
        install_path().display().to_string()
    }

    fn installed_version(&self) -> Option<String> {
        install_path().join(APP_EXE).exists().then(read_installed_version).flatten()
    }

    fn step(&self, mode: Mode, step: Step, opts: &Options) -> Result<(), String> {
        let dir = install_path();
        let dll = dir.join(VCAM_DLL);
        match (mode, step) {
            (_, Step::Check) => {
                if cfg!(payload_missing) || APP_Z.is_empty() || DLL_Z.is_empty() {
                    return Err("installer ini dibuat tanpa file aplikasi (build tidak lengkap).".into());
                }
                let build = windows_build();
                if build != 0 && build < MIN_BUILD {
                    return Err(format!("{APP_NAME} membutuhkan Windows 11 (build {MIN_BUILD}+) untuk kamera virtual. PC ini: build {build}."));
                }
                Ok(())
            }
            (_, Step::StopApp) => {
                stop_app();
                Ok(())
            }
            (Mode::Install, Step::CopyFiles) => {
                fs::create_dir_all(&dir).map_err(|e| format!("membuat {}: {e}", dir.display()))?;
                if dll.exists() {
                    let _ = regsvr32(&dll, true);
                }
                write_replace(&dir.join(APP_EXE), &unpack(APP_Z, APP_EXE)?)?;
                write_replace(&dll, &unpack(DLL_Z, VCAM_DLL)?)?;
                // keep a copy of ourselves as the uninstaller
                if let Ok(me) = std::env::current_exe() {
                    let un = dir.join(UNINSTALLER);
                    if me != un {
                        let bytes = fs::read(&me).map_err(|e| format!("menyalin uninstaller: {e}"))?;
                        write_replace(&un, &bytes)?;
                    }
                }
                Ok(())
            }
            (Mode::Install, Step::Driver) => regsvr32(&dll, false),
            (Mode::Uninstall, Step::Driver) => {
                if dll.exists() {
                    let _ = regsvr32(&dll, true);
                }
                Ok(())
            }
            (Mode::Install, Step::Firewall) => firewall_add(&dir.join(APP_EXE)),
            (Mode::Uninstall, Step::Firewall) => {
                firewall_remove();
                Ok(())
            }
            (Mode::Install, Step::Shortcuts) => {
                let app = dir.join(APP_EXE);
                create_shortcut(&app, &start_menu_link())?;
                if opts.desktop_shortcut {
                    let _ = create_shortcut(&app, &desktop_link()); // not fatal
                } else {
                    let _ = fs::remove_file(desktop_link());
                }
                Ok(())
            }
            (Mode::Uninstall, Step::Shortcuts) => {
                let _ = fs::remove_file(start_menu_link());
                let _ = fs::remove_file(desktop_link());
                Ok(())
            }
            (Mode::Install, Step::Register) => register(&dir),
            (Mode::Uninstall, Step::Register) => {
                unsafe {
                    let _ = RegDeleteTreeW(HKEY_LOCAL_MACHINE, &HSTRING::from(UNINSTALL_KEY));
                }
                Ok(())
            }
            (Mode::Uninstall, Step::RemoveFiles) => {
                for f in [APP_EXE, VCAM_DLL] {
                    let p = dir.join(f);
                    if fs::remove_file(&p).is_err() {
                        unsafe {
                            let _ = MoveFileExW(&hs(&p), PCWSTR::null(), MOVEFILE_DELAY_UNTIL_REBOOT);
                        }
                    }
                }
                // the running uninstall.exe cannot delete itself: let cmd remove the folder after we exit
                let script = format!("timeout /T 3 /NOBREAK >NUL & rmdir /S /Q \"{}\"", dir.display());
                let _ = hidden(Command::new(system32("cmd.exe")).args(["/C", &script])).spawn();
                Ok(())
            }
            (Mode::Uninstall, Step::RemoveUserData) => {
                for d in user_data_dirs() {
                    if d.exists() {
                        let _ = fs::remove_dir_all(&d);
                    }
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }

    fn launch(&self) {
        launch_unelevated(&install_path().join(APP_EXE));
    }
}

/// Installer without the graphical window (used when OpenGL is unavailable).
pub fn fallback(b: &dyn Backend, mode: Mode) -> i32 {
    let title = HSTRING::from(format!("{APP_NAME} {VERSION}"));
    let ask = |t: &str| unsafe { MessageBoxW(None, &HSTRING::from(t), &title, MB_YESNO | MB_ICONQUESTION) == IDYES };
    let say = |t: &str, err: bool| unsafe {
        MessageBoxW(None, &HSTRING::from(t), &title, MB_OK | if err { MB_ICONERROR } else { MB_ICONINFORMATION });
    };
    let q = match mode {
        Mode::Install => format!("Pasang {APP_NAME} {VERSION}?\n\n• Aplikasi Control Panel\n• Kamera virtual \"LensBridge Camera\"\n• Izin Windows Firewall"),
        Mode::Uninstall => format!("Hapus {APP_NAME} beserta kamera virtual dan semua datanya?"),
    };
    if !ask(&q) {
        return 0;
    }
    let opts = Options { desktop_shortcut: true, firewall: true, launch: false, remove_data: true };
    match crate::steps::run(b, mode, &opts, &mut |_, _| {}) {
        Ok(()) => {
            if mode == Mode::Install {
                if ask(&format!("{APP_NAME} berhasil dipasang.\n\nBuka sekarang?")) {
                    b.launch();
                }
            } else {
                say(&format!("{APP_NAME} telah dihapus."), false);
            }
            0
        }
        Err(e) => {
            say(&format!("Gagal: {e}"), true);
            1
        }
    }
}
