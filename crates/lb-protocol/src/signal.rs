//! JSON messages.
//!
//! Three layers:
//! 1. [`ClientMsg`]/[`ServerMsg`] – between an endpoint and the signaling server (field `t`).
//! 2. [`Relay`] – opaque to the server, forwarded verbatim between host and phone (field `k`).
//! 3. [`Secure`] – end-to-end encrypted inside `Relay::Sec` (field `type`).
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct IceServer {
    pub urls: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub username: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub credential: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum ClientMsg {
    /// PC app asks for a new room.
    Host { v: u32 },
    /// Phone joins a room by code.
    Join { v: u32, code: String },
    /// Forward `d` to the other peer.
    Relay { d: serde_json::Value },
    /// Host: disconnect the current guest (e.g. wrong PIN).
    Kick { reason: String },
    /// Host: replace the room code (legacy; clients now simply reconnect).
    Rotate,
    /// Keep-alive. Answered with [`ServerMsg::Pong`] (on Cloudflare without waking the Durable Object).
    Ping,
}

/// Exact keep-alive strings (the Cloudflare auto-response matches them byte for byte).
pub const PING_JSON: &str = r#"{"t":"ping"}"#;
pub const PONG_JSON: &str = r#"{"t":"pong"}"#;

/// Query string a client appends to the WebSocket URL so the edge can route it
/// before any message is exchanged: `?role=host&v=1` or `?code=K7M2QX&v=1`.
pub fn host_query() -> String {
    format!("role=host&v={}", crate::PROTOCOL_VERSION)
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum ServerMsg {
    Hosted { code: String, ice: Vec<IceServer> },
    Joined { ice: Vec<IceServer> },
    PeerJoined,
    PeerLeft { #[serde(default)] reason: Option<String> },
    Relay { d: serde_json::Value },
    Error { reason: String },
    Pong,
}

#[cfg(feature = "crypto")]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "k", rename_all = "snake_case")]
pub enum Relay {
    Pake1(crate::pake::Pake1),
    Pake2(crate::pake::Pake2),
    Pake3(crate::pake::Pake3),
    /// Sealed [`Secure`] message, see [`crate::channel`].
    Sec { c: String },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Secure {
    Offer { sdp: String },
    Answer { sdp: String },
    #[serde(rename_all = "camelCase")]
    Ice {
        candidate: String,
        #[serde(default)]
        sdp_mid: Option<String>,
        #[serde(default)]
        sdp_m_line_index: Option<u16>,
    },
    /// Host -> phone: video settings chosen in the PC control panel (iVCam-style).
    /// Every field is optional; the phone keeps its current value for missing ones.
    Control {
        /// Capture resolution, e.g. `"1920x1080"` (see [`VideoSettings::RESOLUTIONS`]).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        resolution: Option<String>,
        /// Frames per second: 15, 24, 30 or 60.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fps: Option<u32>,
        /// Encoder quality: `low`, `medium`, `high`, `max`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        quality: Option<String>,
        /// Encoder bitrate derived from the three values above (bits/s).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        bitrate: Option<u32>,
        /// `user` (front) or `environment` (back).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        camera: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        torch: Option<bool>,
    },
    /// Phone -> host: informational.
    Status {
        #[serde(default)]
        camera: Option<String>,
        #[serde(default)]
        width: Option<u32>,
        #[serde(default)]
        height: Option<u32>,
        #[serde(default)]
        fps: Option<f32>,
        #[serde(default)]
        device: Option<String>,
        /// Selected ICE route seen by the phone: "host" (LAN), "srflx"/"prflx" (P2P over internet), "relay" (TURN).
        #[serde(default)]
        route: Option<String>,
        #[serde(default)]
        rtt_ms: Option<f32>,
        /// How the phone is physically held (motion sensor): `portrait`,
        /// `landscape-cw` or `landscape-ccw` (top of the phone pointing right/left).
        #[serde(default)]
        orientation: Option<String>,
    },
    Bye,
}

/// The three iVCam-style settings of the PC control panel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VideoSettings {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub quality: Quality,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Quality {
    Low,
    Medium,
    High,
    Max,
}

impl Quality {
    pub const ALL: [Quality; 4] = [Quality::Low, Quality::Medium, Quality::High, Quality::Max];
    pub fn as_str(self) -> &'static str {
        match self {
            Quality::Low => "low",
            Quality::Medium => "medium",
            Quality::High => "high",
            Quality::Max => "max",
        }
    }
    /// Label for the Indonesian UI.
    pub fn label(self) -> &'static str {
        match self {
            Quality::Low => "Rendah",
            Quality::Medium => "Sedang",
            Quality::High => "Tinggi",
            Quality::Max => "Maksimal",
        }
    }
    /// Bits per pixel per frame used to size the H.264 bitrate.
    fn bpp(self) -> f64 {
        match self {
            Quality::Low => 0.05,
            Quality::Medium => 0.08,
            Quality::High => 0.12,
            Quality::Max => 0.18,
        }
    }
}

impl Default for VideoSettings {
    fn default() -> Self {
        Self { width: 1280, height: 720, fps: 30, quality: Quality::High }
    }
}

impl VideoSettings {
    pub const RESOLUTIONS: [(u32, u32); 4] = [(640, 360), (960, 540), (1280, 720), (1920, 1080)];
    pub const FRAME_RATES: [u32; 4] = [15, 24, 30, 60];
    pub const MIN_BITRATE: u32 = 300_000;
    pub const MAX_BITRATE: u32 = 12_000_000;

    /// Target encoder bitrate in bits/s.
    pub fn bitrate(&self) -> u32 {
        let b = self.width as f64 * self.height as f64 * self.fps as f64 * self.quality.bpp();
        (b as u32).clamp(Self::MIN_BITRATE, Self::MAX_BITRATE)
    }

    pub fn resolution(&self) -> String {
        format!("{}x{}", self.width, self.height)
    }

    pub fn to_control(&self) -> Secure {
        Secure::Control {
            resolution: Some(self.resolution()),
            fps: Some(self.fps),
            quality: Some(self.quality.as_str().into()),
            bitrate: Some(self.bitrate()),
            camera: None,
            torch: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn shapes() {
        let s = serde_json::to_string(&ClientMsg::Join { v: 1, code: "ABC".into() }).unwrap();
        assert_eq!(s, r#"{"t":"join","v":1,"code":"ABC"}"#);
        #[cfg(feature = "crypto")]
        {
            let r = serde_json::to_string(&Relay::Sec { c: "x".into() }).unwrap();
            assert_eq!(r, r#"{"k":"sec","c":"x"}"#);
        }
        assert_eq!(serde_json::to_string(&ClientMsg::Ping).unwrap(), PING_JSON);
        assert_eq!(serde_json::to_string(&ServerMsg::Pong).unwrap(), PONG_JSON);
        let i: Secure = serde_json::from_str(r#"{"type":"ice","candidate":"c","sdpMid":"0","sdpMLineIndex":0}"#).unwrap();
        assert_eq!(i, Secure::Ice { candidate: "c".into(), sdp_mid: Some("0".into()), sdp_m_line_index: Some(0) });
        let p: ServerMsg = serde_json::from_str(r#"{"t":"peer_left"}"#).unwrap();
        assert_eq!(p, ServerMsg::PeerLeft { reason: None });
        let c = serde_json::to_string(&VideoSettings::default().to_control()).unwrap();
        assert_eq!(c, r#"{"type":"control","resolution":"1280x720","fps":30,"quality":"high","bitrate":3317760}"#);
        let max = VideoSettings { width: 1920, height: 1080, fps: 60, quality: Quality::Max };
        assert_eq!(max.bitrate(), VideoSettings::MAX_BITRATE);
    }
}
