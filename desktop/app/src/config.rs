use lb_protocol::signal::VideoSettings;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Baked in at build time (see build-windows.ps1 / the release workflow):
///   LB_DEFAULT_SERVER = wss://lensbridge-signal.<akun>.workers.dev/ws   (system/signaling)
///   LB_PHONE_URL      = https://lensbridge-cam.<akun>.workers.dev/      (iphone-web)
///   LB_UPDATE_URL     = https://lensbridge.<akun>.workers.dev/latest.json (download-web)
pub const DEFAULT_SERVER: &str = match option_env!("LB_DEFAULT_SERVER") {
    Some(s) => s,
    None => "wss://lensbridge-signal.example.workers.dev/ws",
};
pub const DEFAULT_PHONE_URL: &str = match option_env!("LB_PHONE_URL") {
    Some(s) => s,
    None => "",
};
pub const DEFAULT_UPDATE_URL: &str = match option_env!("LB_UPDATE_URL") {
    Some(s) => s,
    None => "",
};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Signaling WebSocket (`system/signaling`).
    pub server_url: String,
    /// Phone page shown as text + QR (`iphone-web`). Empty = same host as the server.
    pub phone_url: String,
    /// `latest.json` of the download page (`download-web`). Empty = no update check.
    pub update_url: String,
    /// Resolution / frame rate / quality sent to the phone.
    pub video: VideoSettings,
    /// Orientation and beauty effects applied on the PC.
    pub look: crate::look::Look,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            server_url: DEFAULT_SERVER.to_string(),
            phone_url: DEFAULT_PHONE_URL.to_string(),
            update_url: DEFAULT_UPDATE_URL.to_string(),
            video: VideoSettings::default(),
            look: crate::look::Look::default(),
        }
    }
}

pub fn dir() -> Option<PathBuf> {
    dirs::config_dir().map(|d| d.join("LensBridge"))
}

impl Config {
    pub fn load() -> Self {
        let mut c: Config = dir()
            .and_then(|d| std::fs::read_to_string(d.join("config.json")).ok())
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        // values that were never customised follow new builds
        if c.update_url.is_empty() {
            c.update_url = DEFAULT_UPDATE_URL.to_string();
        }
        if c.phone_url.is_empty() {
            c.phone_url = DEFAULT_PHONE_URL.to_string();
        }
        c
    }

    pub fn save(&self) {
        if let Some(d) = dir() {
            let _ = std::fs::create_dir_all(&d);
            if let Ok(s) = serde_json::to_string_pretty(self) {
                let _ = std::fs::write(d.join("config.json"), s);
            }
        }
    }

    /// Address shown to the user for the phone page.
    pub fn effective_phone_url(&self) -> String {
        if self.phone_url.trim().is_empty() {
            crate::session::phone_url(&self.server_url)
        } else {
            let u = self.phone_url.trim().to_string();
            if u.ends_with('/') { u } else { format!("{u}/") }
        }
    }
}

/// Accepts `cam.example.com`, `https://cam.example.com`, `wss://cam.example.com/ws`.
pub fn normalize_server_url(input: &str) -> Option<String> {
    let s = input.trim().trim_end_matches('/');
    if s.is_empty() {
        return None;
    }
    let (scheme, rest) = match s.split_once("://") {
        Some(("https", r)) | Some(("wss", r)) => ("wss", r),
        Some(("http", r)) | Some(("ws", r)) => ("ws", r),
        Some(_) => return None,
        None => ("wss", s),
    };
    let host = rest.split('/').next()?;
    if host.is_empty() || host.contains(char::is_whitespace) {
        return None;
    }
    Some(format!("{scheme}://{host}/ws"))
}

/// Accepts `cam.example.com` or `https://cam.example.com/`; empty stays empty.
pub fn normalize_page_url(input: &str) -> Option<String> {
    let s = input.trim();
    if s.is_empty() {
        return Some(String::new());
    }
    let s = if s.contains("://") { s.to_string() } else { format!("https://{s}") };
    let (scheme, rest) = s.split_once("://")?;
    if !matches!(scheme, "http" | "https") || rest.is_empty() || rest.contains(char::is_whitespace) {
        return None;
    }
    Some(if s.ends_with('/') { s } else { format!("{s}/") })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn urls() {
        assert_eq!(normalize_server_url("cam.example.com").unwrap(), "wss://cam.example.com/ws");
        assert_eq!(normalize_server_url("https://cam.example.com/").unwrap(), "wss://cam.example.com/ws");
        assert_eq!(normalize_server_url("ws://127.0.0.1:8080/ws").unwrap(), "ws://127.0.0.1:8080/ws");
        assert!(normalize_server_url("ftp://x").is_none());
        assert_eq!(crate::session::phone_url("wss://cam.example.com/ws"), "https://cam.example.com/");
        assert_eq!(normalize_page_url("cam.example.com").unwrap(), "https://cam.example.com/");
        assert_eq!(normalize_page_url("").unwrap(), "");
        let c = Config { phone_url: "https://a.workers.dev".into(), ..Default::default() };
        assert_eq!(c.effective_phone_url(), "https://a.workers.dev/");
        let c = Config { phone_url: "".into(), server_url: "wss://s.example/ws".into(), ..Default::default() };
        assert_eq!(c.effective_phone_url(), "https://s.example/");
    }
}
