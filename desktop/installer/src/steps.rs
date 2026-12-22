//! Install / uninstall as a list of named steps, shared by the window and silent mode.
//! The real work lives in `win.rs`; [`Demo`] only simulates it (window preview on any OS).

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Install,
    Uninstall,
}

#[derive(Debug, Clone)]
pub struct Options {
    pub desktop_shortcut: bool,
    /// Allow LensBridge in Windows Firewall (direct Wi-Fi connection = lowest delay).
    pub firewall: bool,
    pub launch: bool,
    /// Uninstall: also delete settings and logs of every user (%APPDATA%\\LensBridge, %LOCALAPPDATA%\\LensBridge).
    pub remove_data: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self { desktop_shortcut: true, firewall: true, launch: true, remove_data: true }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Check,
    StopApp,
    CopyFiles,
    Driver,
    Firewall,
    Shortcuts,
    Register,
    RemoveFiles,
    RemoveUserData,
}

impl Step {
    pub fn label(self, mode: Mode) -> &'static str {
        match (self, mode) {
            (Step::Check, _) => "Memeriksa sistem",
            (Step::StopApp, _) => "Menutup LensBridge yang sedang berjalan",
            (Step::CopyFiles, _) => "Menyalin aplikasi",
            (Step::Driver, Mode::Install) => "Memasang driver kamera virtual",
            (Step::Driver, Mode::Uninstall) => "Melepas driver kamera virtual",
            (Step::Firewall, Mode::Install) => "Mengizinkan di Windows Firewall",
            (Step::Firewall, Mode::Uninstall) => "Menghapus aturan Windows Firewall",
            (Step::Shortcuts, Mode::Install) => "Membuat shortcut",
            (Step::Shortcuts, Mode::Uninstall) => "Menghapus shortcut",
            (Step::Register, Mode::Install) => "Mendaftarkan di Aplikasi Windows",
            (Step::Register, Mode::Uninstall) => "Menghapus dari Aplikasi Windows",
            (Step::RemoveFiles, _) => "Menghapus file aplikasi",
            (Step::RemoveUserData, _) => "Menghapus data & pengaturan pengguna",
        }
    }
}

pub fn plan(mode: Mode, opts: &Options) -> Vec<Step> {
    match mode {
        Mode::Install => {
            let mut v = vec![Step::Check, Step::StopApp, Step::CopyFiles, Step::Driver];
            if opts.firewall {
                v.push(Step::Firewall);
            }
            v.extend([Step::Shortcuts, Step::Register]);
            v
        }
        Mode::Uninstall => {
            let mut v = vec![Step::StopApp, Step::Driver, Step::Firewall, Step::Shortcuts, Step::Register, Step::RemoveFiles];
            if opts.remove_data {
                v.push(Step::RemoveUserData);
            }
            v
        }
    }
}

pub trait Backend: Send + Sync {
    fn install_dir(&self) -> String;
    /// Version already installed, if any (upgrade).
    fn installed_version(&self) -> Option<String>;
    fn step(&self, mode: Mode, step: Step, opts: &Options) -> Result<(), String>;
    /// Start the installed app as the normal (non-elevated) user.
    fn launch(&self);
}

/// Run every step; `progress(done_fraction, label)` is called before each step.
pub fn run(b: &dyn Backend, mode: Mode, opts: &Options, progress: &mut dyn FnMut(f32, &str)) -> Result<(), String> {
    let steps = plan(mode, opts);
    for (i, s) in steps.iter().enumerate() {
        progress(i as f32 / steps.len() as f32, s.label(mode));
        b.step(mode, *s, opts).map_err(|e| format!("{}: {e}", s.label(mode)))?;
    }
    progress(1.0, "Selesai");
    if mode == Mode::Install && opts.launch {
        b.launch();
    }
    Ok(())
}

/// Simulated backend for `--demo` (screenshots / UI work on any OS). Changes nothing.
pub struct Demo {
    /// Stop forever before this step number (to capture the progress screen).
    pub freeze_at: Option<usize>,
}

impl Backend for Demo {
    fn install_dir(&self) -> String {
        "C:\\Program Files\\LensBridge".into()
    }
    fn installed_version(&self) -> Option<String> {
        None
    }
    fn step(&self, mode: Mode, step: Step, opts: &Options) -> Result<(), String> {
        let idx = plan(mode, opts).iter().position(|s| *s == step).unwrap_or(0);
        if self.freeze_at == Some(idx) {
            loop {
                std::thread::sleep(std::time::Duration::from_secs(60));
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(450));
        Ok(())
    }
    fn launch(&self) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plans() {
        let all = Options::default();
        assert_eq!(plan(Mode::Install, &all).len(), 7);
        let no_fw = Options { firewall: false, ..Options::default() };
        assert!(!plan(Mode::Install, &no_fw).contains(&Step::Firewall));
        // uninstall always cleans the firewall rule
        assert!(plan(Mode::Uninstall, &no_fw).contains(&Step::Firewall));
        let mut seen = Vec::new();
        run(&Demo { freeze_at: None }, Mode::Uninstall, &all, &mut |f, l| seen.push((f, l.to_string()))).unwrap();
        assert_eq!(seen.last().unwrap().0, 1.0);
        assert_eq!(seen.len(), 8); // 7 steps + "Selesai"
        let keep = Options { remove_data: false, ..Options::default() };
        assert!(!plan(Mode::Uninstall, &keep).contains(&Step::RemoveUserData));
    }
}
