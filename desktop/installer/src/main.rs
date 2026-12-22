//! LensBridge-Setup.exe – installs LensBridge (control panel + virtual camera driver).
//!
//!   LensBridge-Setup.exe              modern installer window
//!   LensBridge-Setup.exe /S           silent install (no window, no auto-start)
//!   uninstall.exe [/S] [/KEEPDATA]    remove app, driver, firewall rule, shortcuts and (unless
//!                                     /KEEPDATA) every user's settings – run by "Apps & features"
//!   setupinstaller --demo [--uninstall] [--step N]   preview the window on any OS (no changes)
//!
//! The installer embeds both binaries, so the download page only serves one file.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod steps;
mod ui;
#[cfg(any(windows, feature = "check"))]
mod win;

pub const APP_NAME: &str = "LensBridge";
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let has = |a: &str| args.iter().any(|x| x.eq_ignore_ascii_case(a));
    let silent = has("/S") || has("--silent");
    // "uninstall.exe" in the install folder (what Windows runs from "Apps & features")
    // always uninstalls, even when started by double-click.
    let named_uninstall = std::env::current_exe()
        .ok()
        .and_then(|p| p.file_stem().map(|s| s.to_string_lossy().to_ascii_lowercase()))
        .is_some_and(|s| s.starts_with("uninstall"));
    let uninstall = has("--uninstall") || named_uninstall;
    let demo = has("--demo");

    let backend: Box<dyn steps::Backend> = if demo {
        let step = args.iter().position(|a| a == "--step").and_then(|i| args.get(i + 1)).and_then(|s| s.parse().ok());
        Box::new(steps::Demo { freeze_at: step })
    } else {
        #[cfg(any(windows, feature = "check"))]
        {
            Box::new(win::Windows)
        }
        #[cfg(not(any(windows, feature = "check")))]
        {
            eprintln!("setupinstaller only runs on Windows (use --demo to preview the window)");
            std::process::exit(1);
        }
    };

    let mode = if uninstall { steps::Mode::Uninstall } else { steps::Mode::Install };
    if silent {
        let opts = steps::Options { desktop_shortcut: false, firewall: true, launch: false, remove_data: !has("/KEEPDATA") };
        let r = steps::run(backend.as_ref(), mode, &opts, &mut |_, _| {});
        std::process::exit(if r.is_ok() { 0 } else { 1 });
    }
    let backend: std::sync::Arc<dyn steps::Backend> = std::sync::Arc::from(backend);
    if let Err(e) = ui::run(backend.clone(), mode) {
        // No usable OpenGL (some VMs / remote desktop): fall back to plain Windows dialogs.
        eprintln!("ui: {e}");
        #[cfg(any(windows, feature = "check"))]
        if !demo {
            std::process::exit(win::fallback(backend.as_ref(), mode));
        }
        std::process::exit(1);
    }
}
