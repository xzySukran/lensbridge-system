//! STUN/TURN configuration with TURN REST API credentials
//! (compatible with coturn `use-auth-secret` / `static-auth-secret`).
use base64::{engine::general_purpose::STANDARD, Engine};
use hmac::{Hmac, KeyInit, Mac};
use lb_protocol::signal::IceServer;
use sha1::Sha1;

pub fn servers(stun: &[String], turn: &[String], secret: Option<&str>, ttl: u64, now: u64) -> Vec<IceServer> {
    let mut out = Vec::new();
    let stun: Vec<String> = stun.iter().filter(|s| !s.trim().is_empty()).cloned().collect();
    if !stun.is_empty() {
        out.push(IceServer { urls: stun, username: None, credential: None });
    }
    let turn: Vec<String> = turn.iter().filter(|s| !s.trim().is_empty()).cloned().collect();
    if let (false, Some(secret)) = (turn.is_empty(), secret) {
        let username = format!("{}:lensbridge", now + ttl);
        let mut mac = <Hmac<Sha1> as KeyInit>::new_from_slice(secret.as_bytes()).expect("any key length");
        mac.update(username.as_bytes());
        let credential = STANDARD.encode(mac.finalize().into_bytes());
        out.push(IceServer { urls: turn, username: Some(username), credential: Some(credential) });
    }
    out
}

#[cfg(test)]
mod tests {
    use base64::Engine;
    #[test]
    fn turn_rest_credential() {
        // Reference: echo -n "1700003600:lensbridge" | openssl dgst -sha1 -hmac secret -binary | base64
        let s = super::servers(&["stun:a".into()], &["turn:b".into()], Some("secret"), 3600, 1_700_000_000);
        assert_eq!(s.len(), 2);
        assert_eq!(s[1].username.as_deref(), Some("1700003600:lensbridge"));
        assert_eq!(s[1].credential.as_deref(), Some(super::STANDARD.encode(
            hmac_ref(b"secret", b"1700003600:lensbridge")).as_str()));
    }
    fn hmac_ref(k: &[u8], m: &[u8]) -> Vec<u8> {
        use std::process::Command;
        let out = Command::new("openssl").args(["dgst", "-sha1", "-hmac"]).arg(std::str::from_utf8(k).unwrap())
            .arg("-binary").stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped())
            .spawn().and_then(|mut c| { use std::io::Write; c.stdin.take().unwrap().write_all(m)?; c.wait_with_output() });
        out.map(|o| o.stdout).unwrap_or_default()
    }
}
