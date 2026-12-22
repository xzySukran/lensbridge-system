//! Update check against `latest.json` published by the download page (download-web).
use serde::Deserialize;

#[derive(Debug, Clone, Deserialize)]
pub struct Latest {
    pub version: String,
    /// Page the user is sent to (the download page itself).
    #[serde(default)]
    pub page: Option<String>,
    #[serde(default)]
    pub url: Option<String>,
}

/// `1.2.10` > `1.2.9`; non-numeric parts compare as 0.
pub fn is_newer(candidate: &str, current: &str) -> bool {
    let parse = |v: &str| -> Vec<u64> {
        v.trim_start_matches('v').split(['.', '-', '+']).take(3).map(|p| p.parse().unwrap_or(0)).collect()
    };
    let (a, b) = (parse(candidate), parse(current));
    for i in 0..3 {
        let (x, y) = (a.get(i).copied().unwrap_or(0), b.get(i).copied().unwrap_or(0));
        if x != y {
            return x > y;
        }
    }
    false
}

/// Blocking; run it on a background thread.
pub fn check(url: &str) -> Option<Latest> {
    if url.trim().is_empty() {
        return None;
    }
    let body = ureq::get(url).call().ok()?.body_mut().read_to_string().ok()?;
    let latest: Latest = serde_json::from_str(&body).ok()?;
    is_newer(&latest.version, env!("CARGO_PKG_VERSION")).then_some(latest)
}

#[cfg(test)]
mod tests {
    #[test]
    fn versions() {
        use super::is_newer;
        assert!(is_newer("1.0.1", "1.0.0"));
        assert!(is_newer("v1.10.0", "1.9.9"));
        assert!(!is_newer("1.0.0", "1.0.0"));
        assert!(!is_newer("0.9.0", "1.0.0"));
    }
}
