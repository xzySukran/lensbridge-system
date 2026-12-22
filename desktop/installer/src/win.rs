use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};
use windows::{
    core::{Interface, HSTRING, PCWSTR},
    Win32::{
        Foundation::{ERROR_SUCCESS, WIN32_ERROR},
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

const APP_NAME: &str = "LensBridge";
const VERSION: &str = env!("CARGO_PKG_VERSION");
const PUBLISHER: &str = "LensBridge";
const APP_EXE: &str = "lensbridge.exe";
const VCAM_DLL: &str = "lensbridge_vcam.dll";
const UNINSTALLER: &str = "uninstall.exe";
const UNINSTALL_KEY: &str = "SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\LensBridge";
/// Windows 11 – required by MFCreateVirtualCamera.
const MIN_BUILD: u32 = 22000;

static APP_BYTES: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/lensbridge.exe"));
static DLL_BYTES: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/lensbridge_vcam.dll"));

struct Ui {
    silent: bool,
}

impl Ui {
    fn msg(&self, text: &str, flags: windows::Win32::UI::WindowsAndMessaging::MESSAGEBOX_STYLE) -> bool {
        if self.silent {
            return true;
        }
        let title = HSTRING::from(format!("{APP_NAME} {VERSION}"));
        unsafe { MessageBoxW(None, &HSTRING::from(text), &title, flags) == IDYES }
    }
    fn ask(&self, text: &str) -> bool {
        self.msg(text, MB_YESNO | MB_ICONQUESTION)
    }
    fn info(&self, text: &str) {
        self.msg(text, MB_OK | MB_ICONINFORMATION);
    }
    fn error(&self, text: &str) {
        self.msg(text, MB_OK | MB_ICONERROR);
    }
}

pub fn run(args: Vec<String>) -> i32 {
    let silent = args.iter().any(|a| a.eq_ignore_ascii_case("/S") || a == "--silent");
    let ui = Ui { silent };
    let result = if args.iter().any(|a| a == "--uninstall") { uninstall(&ui) } else { install(&ui) };
    match result {
        Ok(()) => 0,
        Err(e) => {
            ui.error(&format!("Gagal: {e}"));
            1
        }
    }
}

// ---------------------------------------------------------------------------
// helpers
// ---------------------------------------------------------------------------

fn install_dir() -> PathBuf {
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

// ---------------------------------------------------------------------------
// install / uninstall
// ---------------------------------------------------------------------------

fn install(ui: &Ui) -> Result<(), String> {
    if cfg!(payload_missing) || APP_BYTES.is_empty() || DLL_BYTES.is_empty() {
        return Err("installer ini dibuat tanpa file aplikasi (build tidak lengkap).".into());
    }
    let build = windows_build();
    if build != 0 && build < MIN_BUILD {
        return Err(format!(
            "{APP_NAME} membutuhkan Windows 11 (build {MIN_BUILD}+) untuk kamera virtual. PC ini: build {build}."
        ));
    }
    let dir = install_dir();
    let upgrading = dir.join(APP_EXE).exists();
    let question = if upgrading {
        format!("Perbarui {APP_NAME} ke versi {VERSION}?\n\nAplikasi yang sedang berjalan akan ditutup.")
    } else {
        format!(
            "Instal {APP_NAME} {VERSION}?\n\n• Aplikasi Control Panel\n• Driver kamera virtual \"LensBridge Camera\"\n\nLokasi: {}",
            dir.display()
        )
    };
    if !ui.ask(&question) {
        return Ok(());
    }

    stop_app();
    fs::create_dir_all(&dir).map_err(|e| format!("membuat {}: {e}", dir.display()))?;
    let dll = dir.join(VCAM_DLL);
    if dll.exists() {
        let _ = regsvr32(&dll, true);
    }
    write_replace(&dir.join(APP_EXE), APP_BYTES)?;
    write_replace(&dll, DLL_BYTES)?;
    // keep a copy of ourselves as the uninstaller
    if let Ok(me) = std::env::current_exe() {
        let un = dir.join(UNINSTALLER);
        if me != un {
            let bytes = fs::read(&me).map_err(|e| format!("menyalin uninstaller: {e}"))?;
            write_replace(&un, &bytes)?;
        }
    }
    regsvr32(&dll, false)?;

    let app = dir.join(APP_EXE);
    if let Err(e) = create_shortcut(&app, &start_menu_link()) {
        eprintln!("shortcut: {e}"); // not fatal
    }

    let key = reg_key(UNINSTALL_KEY)?;
    let un = dir.join(UNINSTALLER);
    let size_kb = ((APP_BYTES.len() + DLL_BYTES.len() * 2) / 1024) as u32;
    let r = (|| {
        reg_str(key, "DisplayName", APP_NAME)?;
        reg_str(key, "DisplayVersion", VERSION)?;
        reg_str(key, "Publisher", PUBLISHER)?;
        reg_str(key, "DisplayIcon", &app.display().to_string())?;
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
    r?;

    if !ui.silent && ui.ask(&format!("{APP_NAME} {VERSION} berhasil dipasang.\n\nBuka sekarang?")) {
        launch_unelevated(&app);
    }
    Ok(())
}

fn uninstall(ui: &Ui) -> Result<(), String> {
    if !ui.ask(&format!("Hapus {APP_NAME} beserta driver kamera virtualnya?")) {
        return Ok(());
    }
    let dir = install_dir();
    stop_app();
    let dll = dir.join(VCAM_DLL);
    if dll.exists() {
        let _ = regsvr32(&dll, true);
    }
    let _ = fs::remove_file(start_menu_link());
    unsafe {
        let _ = RegDeleteTreeW(HKEY_LOCAL_MACHINE, &HSTRING::from(UNINSTALL_KEY));
    }
    for f in [APP_EXE, VCAM_DLL] {
        let p = dir.join(f);
        if fs::remove_file(&p).is_err() {
            unsafe {
                let _ = MoveFileExW(&hs(&p), PCWSTR::null(), MOVEFILE_DELAY_UNTIL_REBOOT);
            }
        }
    }
    // the running uninstall.exe cannot delete itself: let cmd remove the folder after we exit
    let script = format!("timeout /T 2 /NOBREAK >NUL & rmdir /S /Q \"{}\"", dir.display());
    let _ = hidden(Command::new(system32("cmd.exe")).args(["/C", &script])).spawn();
    ui.info(&format!("{APP_NAME} telah dihapus.\nPengaturan pengguna tetap ada di %APPDATA%\\LensBridge."));
    Ok(())
}
