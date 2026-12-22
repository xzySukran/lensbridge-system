//! setupinstaller.exe – installs LensBridge (control panel + virtual camera driver) in one step.
//!
//!   setupinstaller.exe              interactive install / upgrade
//!   setupinstaller.exe /S           silent install (no dialogs, no auto-start)
//!   uninstall.exe --uninstall [/S]  remove everything (also from "Apps & features")
//!
//! The installer embeds both binaries, so the download page only serves one file.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

#[cfg(any(windows, feature = "check"))]
mod win;

fn main() {
    #[cfg(any(windows, feature = "check"))]
    std::process::exit(win::run(std::env::args().skip(1).collect()));
    #[cfg(not(any(windows, feature = "check")))]
    {
        eprintln!("setupinstaller only runs on Windows");
        std::process::exit(1);
    }
}
