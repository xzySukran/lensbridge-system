//! Transport-independent room rules, unit-tested natively.
//! `lib.rs` only maps these decisions onto Durable Object WebSockets.
use lb_protocol::{
    signal::{ClientMsg, ServerMsg},
    PROTOCOL_VERSION,
};
use serde::{Deserialize, Serialize};

/// Join attempts allowed per room code (each one is at most one online PIN guess).
pub const MAX_JOINS: u32 = 10;
pub const MAX_MSG_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Host,
    Guest,
}

impl Role {
    pub fn tag(self) -> &'static str {
        match self {
            Role::Host => "host",
            Role::Guest => "guest",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "host" => Some(Role::Host),
            "guest" => Some(Role::Guest),
            _ => None,
        }
    }
}

/// Stored on each WebSocket (survives hibernation).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Attachment {
    pub role: Role,
    pub code: String,
    #[serde(default)]
    pub kicked: bool,
}

/// What the room looks like right now.
#[derive(Debug, Clone, Default)]
pub struct View {
    pub has_host: bool,
    pub active_guests: usize,
    pub joins: u32,
}

/// Can a new connection with this role enter the room?
pub fn admit(role: Role, v: &View) -> Result<(), &'static str> {
    match role {
        Role::Host if v.has_host => Err("server_busy"), // code collision: client reconnects for a new one
        Role::Host => Ok(()),
        Role::Guest if !v.has_host => Err("not_found"),
        Role::Guest if v.active_guests > 0 => Err("busy"),
        Role::Guest if v.joins >= MAX_JOINS => Err("locked"),
        Role::Guest => Ok(()),
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Act {
    ToSelf(ServerMsg),
    ToHost(ServerMsg),
    ToGuests(ServerMsg),
    /// Send `error{reason}` to the guests, mark them kicked and close them.
    KickGuests(String),
    CloseSelf,
    /// Reply `hosted{code, ice}` (needs the async ICE lookup).
    SendHosted,
}

fn err(reason: &str) -> Act {
    Act::ToSelf(ServerMsg::Error { reason: reason.into() })
}

pub fn on_message(role: Role, text: &str) -> Vec<Act> {
    if text.len() > MAX_MSG_BYTES {
        return vec![err("too_large")];
    }
    let Ok(msg) = serde_json::from_str::<ClientMsg>(text) else {
        return vec![err("bad_message")];
    };
    match (role, msg) {
        (_, ClientMsg::Ping) => vec![Act::ToSelf(ServerMsg::Pong)],
        (Role::Host, ClientMsg::Host { v }) if v == PROTOCOL_VERSION => vec![Act::SendHosted],
        // the guest was admitted when it connected; only the version is checked here
        (Role::Guest, ClientMsg::Join { v, .. }) if v == PROTOCOL_VERSION => vec![],
        (Role::Host, ClientMsg::Host { .. }) | (Role::Guest, ClientMsg::Join { .. }) => vec![err("version")],
        (Role::Host, ClientMsg::Relay { d }) => vec![Act::ToGuests(ServerMsg::Relay { d })],
        (Role::Guest, ClientMsg::Relay { d }) => vec![Act::ToHost(ServerMsg::Relay { d })],
        (Role::Host, ClientMsg::Kick { reason }) => vec![Act::KickGuests(reason.chars().take(64).collect())],
        (Role::Host, ClientMsg::Rotate) => vec![Act::KickGuests("rotated".into()), Act::CloseSelf],
        _ => vec![err("state")],
    }
}

/// A socket closed (or errored).
pub fn on_close(a: &Attachment) -> Vec<Act> {
    match a.role {
        Role::Host => vec![
            Act::ToGuests(ServerMsg::PeerLeft { reason: Some("host_left".into()) }),
            Act::KickGuests("host_left".into()),
        ],
        Role::Guest if a.kicked => vec![],
        Role::Guest => vec![Act::ToHost(ServerMsg::PeerLeft { reason: None })],
    }
}

/// `allowed` is a comma separated list of origins; empty allows every origin.
/// The comparison ignores a trailing slash and ASCII case.
pub fn origin_allowed(allowed: &str, origin: &str) -> bool {
    let norm = |s: &str| s.trim().trim_end_matches('/').to_ascii_lowercase();
    let list: Vec<String> = allowed.split(',').map(norm).filter(|s| !s.is_empty()).collect();
    list.is_empty() || list.contains(&norm(origin))
}

/// Keep only TURN/STUN URLs a browser can use quickly (port 53 is often filtered).
pub fn usable_ice_url(u: &str) -> bool {
    !u.contains(":53?") && !u.ends_with(":53")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn admission() {
        let empty = View::default();
        assert_eq!(admit(Role::Guest, &empty), Err("not_found"));
        assert_eq!(admit(Role::Host, &empty), Ok(()));
        let hosted = View { has_host: true, ..Default::default() };
        assert_eq!(admit(Role::Host, &hosted), Err("server_busy"));
        assert_eq!(admit(Role::Guest, &hosted), Ok(()));
        assert_eq!(admit(Role::Guest, &View { active_guests: 1, ..hosted.clone() }), Err("busy"));
        assert_eq!(admit(Role::Guest, &View { joins: MAX_JOINS, ..hosted }), Err("locked"));
    }

    #[test]
    fn routing() {
        assert_eq!(on_message(Role::Host, r#"{"t":"host","v":1}"#), vec![Act::SendHosted]);
        assert_eq!(on_message(Role::Host, r#"{"t":"host","v":2}"#), vec![err("version")]);
        assert_eq!(on_message(Role::Guest, r#"{"t":"join","v":1,"code":"ABCDEF"}"#), vec![]);
        assert_eq!(on_message(Role::Guest, r#"{"t":"join","v":9,"code":"ABCDEF"}"#), vec![err("version")]);
        assert_eq!(on_message(Role::Guest, r#"{"t":"host","v":1}"#), vec![err("state")]);
        assert_eq!(on_message(Role::Guest, lb_protocol::signal::PING_JSON), vec![Act::ToSelf(ServerMsg::Pong)]);
        let d = serde_json::json!({"k":"sec","c":"x"});
        assert_eq!(
            on_message(Role::Guest, &format!(r#"{{"t":"relay","d":{d}}}"#)),
            vec![Act::ToHost(ServerMsg::Relay { d: d.clone() })]
        );
        assert_eq!(on_message(Role::Host, &format!(r#"{{"t":"relay","d":{d}}}"#)), vec![Act::ToGuests(ServerMsg::Relay { d })]);
        assert_eq!(on_message(Role::Guest, r#"{"t":"kick","reason":"x"}"#), vec![err("state")]);
        assert_eq!(on_message(Role::Host, r#"{"t":"kick","reason":"auth_failed"}"#), vec![Act::KickGuests("auth_failed".into())]);
        assert_eq!(on_message(Role::Host, "nope"), vec![err("bad_message")]);
        assert_eq!(on_message(Role::Host, &"x".repeat(MAX_MSG_BYTES + 1)), vec![err("too_large")]);
    }

    #[test]
    fn closing() {
        let host = Attachment { role: Role::Host, code: "ABCDEF".into(), kicked: false };
        assert_eq!(on_close(&host).len(), 2);
        let guest = Attachment { role: Role::Guest, code: "ABCDEF".into(), kicked: false };
        assert_eq!(on_close(&guest), vec![Act::ToHost(ServerMsg::PeerLeft { reason: None })]);
        assert!(on_close(&Attachment { kicked: true, ..guest }).is_empty());
        assert!(!usable_ice_url("turn:turn.cloudflare.com:53?transport=udp"));
        assert!(usable_ice_url("turn:turn.cloudflare.com:3478?transport=udp"));
        assert!(origin_allowed("", "https://evil.example"));
        assert!(origin_allowed("https://cam.a.workers.dev/, https://b.dev", "https://CAM.a.workers.dev"));
        assert!(!origin_allowed("https://cam.a.workers.dev", "https://evil.example"));
    }
}
