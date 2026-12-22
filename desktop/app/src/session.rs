//! Host session: signaling server connection, PAKE, encrypted channel, WebRTC.
use crate::{
    rtc::{Peer, PeerEvent},
    video::VideoPipeline,
};
use anyhow::{anyhow, Context, Result};
use futures_util::{SinkExt, StreamExt};
use lb_protocol::{
    channel::SecureChannel,
    codes,
    pake::HostPake,
    signal::{ClientMsg, IceServer, Relay, Secure, ServerMsg, VideoSettings},
    PROTOCOL_VERSION,
};
use parking_lot::Mutex;
use std::{
    sync::{atomic::Ordering, Arc},
    time::Duration,
};
use tokio::{
    sync::mpsc::{unbounded_channel, UnboundedReceiver},
    time::Instant,
};
use tokio_tungstenite::tungstenite::Message;
use webrtc::peer_connection::RTCPeerConnectionState;

/// Wrong PINs tolerated per code before both code and PIN are replaced.
pub const MAX_FAILED_ATTEMPTS: u32 = 3;
const PAKE_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Default, PartialEq)]
pub enum ServerState {
    #[default]
    Connecting,
    Online,
    Offline(String),
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PhoneState {
    #[default]
    Waiting,
    Verifying,
    Connecting,
    Streaming,
}

#[derive(Debug, Clone, Default)]
pub struct RemoteInfo {
    pub device: Option<String>,
    pub camera: Option<String>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub fps: Option<f32>,
    pub route: Option<String>,
    pub rtt_ms: Option<f32>,
    pub orientation: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct UiState {
    pub server_url: String,
    pub phone_url: String,
    pub server: ServerState,
    pub code: Option<String>,
    pub pin: Option<String>,
    pub phone: PhoneState,
    pub failed_attempts: u32,
    pub notice: Option<String>,
    pub remote: RemoteInfo,
}

#[derive(Debug, Clone)]
pub enum Command {
    NewCode,
    Disconnect,
    /// Resolution / frame rate / quality changed in the panel (already stored in [`Shared::settings`]).
    ApplySettings,
    SetServer(String),
    Shutdown,
}

pub struct Shared {
    pub ui: Mutex<UiState>,
    /// Current iVCam-style video settings; sent to the phone on connect and on change.
    pub settings: Mutex<VideoSettings>,
    /// Set by the update check when a newer version is published.
    pub update: Mutex<Option<crate::update::Latest>>,
    repaint: Mutex<Option<Box<dyn Fn() + Send + Sync>>>,
}

impl Shared {
    pub fn new(server_url: &str, phone_url: &str, settings: VideoSettings) -> Arc<Self> {
        Arc::new(Self {
            ui: Mutex::new(UiState {
                server_url: server_url.to_string(),
                phone_url: phone_url.to_string(),
                ..Default::default()
            }),
            settings: Mutex::new(settings),
            update: Mutex::new(None),
            repaint: Mutex::new(None),
        })
    }
    pub fn set_repaint(&self, f: impl Fn() + Send + Sync + 'static) {
        *self.repaint.lock() = Some(Box::new(f));
    }
    pub fn update(&self, f: impl FnOnce(&mut UiState)) {
        f(&mut self.ui.lock());
        if let Some(r) = self.repaint.lock().as_ref() {
            r();
        }
    }
}

/// `wss://host:port/ws` -> `https://host:port/`
pub fn phone_url(server_url: &str) -> String {
    let (scheme, rest) = match server_url.split_once("://") {
        Some(("wss", r)) => ("https", r),
        Some(("ws", r)) => ("http", r),
        Some((s, r)) => (s, r),
        None => ("https", server_url),
    };
    let host = rest.split('/').next().unwrap_or(rest);
    format!("{scheme}://{host}/")
}

use crate::net::Ws;

/// Runs until `Command::Shutdown`. Reconnects automatically.
pub async fn run(mut server_url: String, video: VideoPipeline, shared: Arc<Shared>, mut cmds: UnboundedReceiver<Command>) {
    let mut backoff = Duration::from_secs(1);
    loop {
        shared.update(|u| {
            u.server = ServerState::Connecting;
            u.server_url = server_url.clone();
            u.code = None;
            u.pin = None;
            u.phone = PhoneState::Waiting;
        });
        let connect_url = with_query(&server_url, &lb_protocol::signal::host_query());
        let outcome = match tokio::time::timeout(Duration::from_secs(25), crate::net::connect_ws(&connect_url)).await {
            Ok(Ok(ws)) => {
                backoff = Duration::from_secs(1);
                let mut s = Session::new(ws, video.clone(), shared.clone());
                s.run(&mut cmds).await
            }
            Ok(Err(e)) => Outcome::Disconnected(format!("{e:#}")),
            Err(_) => Outcome::Disconnected("timeout".into()),
        };
        match outcome {
            Outcome::Shutdown => return,
            Outcome::ChangeServer(url) => {
                server_url = url;
                continue;
            }
            // new room code requested (button or too many wrong PINs): reconnect at once
            Outcome::Reconnect => continue,
            Outcome::Disconnected(why) => {
                tracing::warn!("signaling disconnected: {why}");
                shared.update(|u| {
                    u.server = ServerState::Offline(why);
                    u.code = None;
                    u.pin = None;
                    u.phone = PhoneState::Waiting;
                });
                // wait, but stay responsive to commands
                let until = Instant::now() + backoff;
                backoff = (backoff * 2).min(Duration::from_secs(15));
                loop {
                    tokio::select! {
                        _ = tokio::time::sleep_until(until) => break,
                        c = cmds.recv() => match c {
                            None | Some(Command::Shutdown) => return,
                            Some(Command::SetServer(url)) => { server_url = url; break; }
                            Some(_) => {}
                        }
                    }
                }
            }
        }
    }
}

/// Append a query string to the signaling URL (`wss://host/ws` -> `wss://host/ws?role=host&v=1`).
pub fn with_query(url: &str, q: &str) -> String {
    if url.contains('?') {
        format!("{url}&{q}")
    } else {
        format!("{url}?{q}")
    }
}

enum Outcome {
    Shutdown,
    Reconnect,
    ChangeServer(String),
    Disconnected(String),
}

struct Session {
    ws: Ws,
    video: VideoPipeline,
    shared: Arc<Shared>,
    ice: Vec<IceServer>,
    code: Option<String>,
    pin: String,
    failed: u32,
    pake: Option<(HostPake, Instant)>,
    chan: Option<SecureChannel>,
    peer: Option<Arc<Peer>>,
    peer_rx: Option<UnboundedReceiver<PeerEvent>>,
    guest_present: bool,
    /// Set when a fresh room code is needed; the session then reconnects.
    reconnect: bool,
}

async fn recv_peer(rx: &mut Option<UnboundedReceiver<PeerEvent>>) -> Option<PeerEvent> {
    match rx {
        Some(r) => r.recv().await,
        None => std::future::pending().await,
    }
}

async fn pake_deadline(p: &Option<(HostPake, Instant)>) {
    match p {
        Some((_, t)) => tokio::time::sleep_until(*t).await,
        None => std::future::pending().await,
    }
}

impl Session {
    fn new(ws: Ws, video: VideoPipeline, shared: Arc<Shared>) -> Self {
        Self {
            ws,
            video,
            shared,
            ice: Vec::new(),
            code: None,
            pin: codes::generate_pin().expect("rng"),
            failed: 0,
            pake: None,
            chan: None,
            peer: None,
            peer_rx: None,
            guest_present: false,
            reconnect: false,
        }
    }

    async fn send(&mut self, m: &ClientMsg) -> Result<()> {
        let txt = serde_json::to_string(m)?;
        self.ws.send(Message::Text(txt.into())).await.context("websocket send")
    }

    async fn relay(&mut self, r: &Relay) -> Result<()> {
        let d = serde_json::to_value(r)?;
        self.send(&ClientMsg::Relay { d }).await
    }

    async fn send_secure(&mut self, m: &Secure) -> Result<()> {
        let chan = self.chan.as_mut().ok_or_else(|| anyhow!("no secure channel"))?;
        let c = chan.seal(&serde_json::to_vec(m)?)?;
        self.relay(&Relay::Sec { c }).await
    }

    async fn run(&mut self, cmds: &mut UnboundedReceiver<Command>) -> Outcome {
        if let Err(e) = self.send(&ClientMsg::Host { v: PROTOCOL_VERSION }).await {
            return Outcome::Disconnected(e.to_string());
        }
        // JSON keep-alive: Cloudflare answers it without waking the Durable Object.
        let mut ping = tokio::time::interval(Duration::from_secs(25));
        loop {
            let r: Result<Option<Outcome>> = tokio::select! {
                msg = self.ws.next() => match msg {
                    Some(Ok(Message::Text(t))) => self.on_server(t.as_str()).await.map(|_| None),
                    Some(Ok(Message::Close(_))) | None => Ok(Some(Outcome::Disconnected("server closed".into()))),
                    Some(Ok(_)) => Ok(None),
                    Some(Err(e)) => Ok(Some(Outcome::Disconnected(e.to_string()))),
                },
                ev = recv_peer(&mut self.peer_rx) => match ev {
                    Some(ev) => self.on_peer(ev).await.map(|_| None),
                    None => { self.peer_rx = None; Ok(None) }
                },
                c = cmds.recv() => match c {
                    None | Some(Command::Shutdown) => {
                        self.hang_up("host_shutdown").await;
                        let _ = self.ws.close(None).await;
                        Ok(Some(Outcome::Shutdown))
                    }
                    Some(Command::SetServer(url)) => {
                        self.hang_up("host_shutdown").await;
                        let _ = self.ws.close(None).await;
                        Ok(Some(Outcome::ChangeServer(url)))
                    }
                    Some(c) => self.on_command(c).await.map(|_| None),
                },
                _ = pake_deadline(&self.pake) => {
                    tracing::warn!("PAKE timed out");
                    self.pake = None;
                    let r = self.send(&ClientMsg::Kick { reason: "timeout".into() }).await;
                    self.guest_present = false;
                    self.teardown().await;
                    r.map(|_| None)
                },
                _ = ping.tick() => self.ws.send(Message::Text(lb_protocol::signal::PING_JSON.into())).await.map(|_| None).map_err(Into::into),
            };
            if self.reconnect && !matches!(r, Ok(Some(_))) {
                self.hang_up("rotated").await;
                let _ = self.ws.close(None).await;
                return Outcome::Reconnect;
            }
            match r {
                Ok(Some(o)) => {
                    self.teardown().await;
                    return o;
                }
                Ok(None) => {}
                Err(e) => {
                    tracing::warn!("session error: {e:#}");
                    if self.ws.send(Message::Text(lb_protocol::signal::PING_JSON.into())).await.is_err() {
                        self.teardown().await;
                        return Outcome::Disconnected(e.to_string());
                    }
                }
            }
        }
    }

    async fn on_server(&mut self, text: &str) -> Result<()> {
        let msg: ServerMsg = serde_json::from_str(text).context("bad server message")?;
        match msg {
            ServerMsg::Hosted { code, ice } => {
                tracing::info!("room code {code}");
                self.ice = ice;
                self.code = Some(code.clone());
                let pin = self.pin.clone();
                let failed = self.failed;
                self.shared.update(|u| {
                    u.server = ServerState::Online;
                    u.code = Some(code);
                    u.pin = Some(pin);
                    u.failed_attempts = failed;
                });
            }
            ServerMsg::PeerJoined => {
                self.guest_present = true;
                let code = self.code.clone().ok_or_else(|| anyhow!("peer joined before hosted"))?;
                let (pake, m1) = HostPake::start(&code, &self.pin)?;
                self.pake = Some((pake, Instant::now() + PAKE_TIMEOUT));
                self.relay(&Relay::Pake1(m1)).await?;
                self.shared.update(|u| {
                    u.phone = PhoneState::Verifying;
                    u.notice = None;
                });
            }
            ServerMsg::PeerLeft { reason } => {
                tracing::info!("phone left ({reason:?})");
                self.guest_present = false;
                self.teardown().await;
            }
            ServerMsg::Relay { d } => {
                let r: Relay = serde_json::from_value(d).context("bad relay payload")?;
                self.on_relay(r).await?;
            }
            ServerMsg::Error { reason } => {
                tracing::warn!("server error: {reason}");
                if reason == "version" {
                    self.shared.update(|u| u.notice = Some("Versi server tidak cocok dengan aplikasi.".into()));
                }
            }
            ServerMsg::Joined { .. } | ServerMsg::Pong => {}
        }
        Ok(())
    }

    async fn on_relay(&mut self, r: Relay) -> Result<()> {
        match r {
            Relay::Pake2(m2) => {
                let Some((pake, _)) = self.pake.take() else { return Ok(()) };
                match pake.finish(&m2) {
                    Ok((keys, m3)) => {
                        self.relay(&Relay::Pake3(m3)).await?;
                        self.chan = Some(SecureChannel::new(&keys));
                        // apply the panel's resolution / frame rate / quality right away
                        let control = self.shared.settings.lock().to_control();
                        self.send_secure(&control).await?;
                        self.failed = 0;
                        tracing::info!("phone paired, channel secured");
                        self.shared.update(|u| {
                            u.phone = PhoneState::Connecting;
                            u.failed_attempts = 0;
                            u.notice = None;
                        });
                    }
                    Err(e) => {
                        self.failed += 1;
                        tracing::warn!("pairing failed ({e}); attempt {}/{}", self.failed, MAX_FAILED_ATTEMPTS);
                        self.send(&ClientMsg::Kick { reason: "auth_failed".into() }).await?;
                        self.guest_present = false;
                        self.teardown().await;
                        if self.failed >= MAX_FAILED_ATTEMPTS {
                            self.reconnect = true; // new code + new PIN
                            self.shared.update(|u| {
                                u.notice = Some("Terlalu banyak PIN salah. Kode dan PIN baru telah dibuat.".into())
                            });
                        } else {
                            let n = self.failed;
                            self.shared.update(|u| {
                                u.failed_attempts = n;
                                u.notice = Some(format!("PIN salah dimasukkan ({n}/{MAX_FAILED_ATTEMPTS})."));
                            });
                        }
                    }
                }
            }
            Relay::Sec { c } => {
                let Some(chan) = self.chan.as_mut() else { return Ok(()) };
                let plain = match chan.open(&c) {
                    Ok(p) => p,
                    Err(e) => {
                        tracing::warn!("dropping session: undecryptable message ({e})");
                        self.send(&ClientMsg::Kick { reason: "protocol".into() }).await?;
                        self.guest_present = false;
                        self.teardown().await;
                        return Ok(());
                    }
                };
                let m: Secure = serde_json::from_slice(&plain).context("bad secure message")?;
                self.on_secure(m).await?;
            }
            Relay::Pake1(_) | Relay::Pake3(_) => {}
        }
        Ok(())
    }

    async fn on_secure(&mut self, m: Secure) -> Result<()> {
        match m {
            Secure::Offer { sdp } => {
                if self.peer.is_none() {
                    let (tx, rx) = unbounded_channel();
                    let peer = Peer::new(&self.ice, self.video.clone(), tx).await?;
                    self.peer = Some(Arc::new(peer));
                    self.peer_rx = Some(rx);
                }
                let peer = self.peer.clone().unwrap();
                let answer = peer.answer(sdp).await?;
                // ask the phone's encoder to start near the target bitrate (sharp from the first second)
                let kbps = self.shared.settings.lock().bitrate() / 1000;
                let answer = crate::rtc::with_start_bitrate(&answer, kbps);
                self.send_secure(&Secure::Answer { sdp: answer }).await?;
            }
            Secure::Ice { candidate, sdp_mid, sdp_m_line_index } => {
                if let Some(p) = &self.peer {
                    p.add_remote_candidate(candidate, sdp_mid, sdp_m_line_index).await;
                }
            }
            Secure::Status { camera, width, height, fps, device, route, rtt_ms, orientation } => {
                if let Some(rtt) = rtt_ms {
                    self.video.rtt_ms.store(rtt.round() as u32, Ordering::Relaxed);
                }
                {
                    let mut ph = self.video.phone.lock();
                    if let Some(o) = &orientation {
                        ph.0 = crate::look::PhoneOrientation::parse(o);
                    }
                    if let Some(c) = &camera {
                        ph.1 = c == "user";
                    }
                }
                self.shared.update(|u| {
                    let r = &mut u.remote;
                    r.camera = camera.or(r.camera.take());
                    r.width = width.or(r.width);
                    r.height = height.or(r.height);
                    r.fps = fps.or(r.fps);
                    r.device = device.or(r.device.take());
                    r.route = route.or(r.route.take());
                    r.rtt_ms = rtt_ms.or(r.rtt_ms);
                    r.orientation = orientation.or(r.orientation.take());
                });
            }
            Secure::Bye => {
                tracing::info!("phone said bye");
                self.teardown().await;
            }
            Secure::Answer { .. } | Secure::Control { .. } => {}
        }
        Ok(())
    }

    async fn on_peer(&mut self, ev: PeerEvent) -> Result<()> {
        match ev {
            PeerEvent::LocalCandidate(c) => {
                let mid = self.peer.as_ref().and_then(|p| p.mid()).or(c.sdp_mid.filter(|m| !m.is_empty()));
                if self.chan.is_some() {
                    self.send_secure(&Secure::Ice { candidate: c.candidate, sdp_mid: mid, sdp_m_line_index: Some(0) })
                        .await?;
                }
            }
            PeerEvent::State(s) => match s {
                RTCPeerConnectionState::Connected => self.shared.update(|u| u.phone = PhoneState::Streaming),
                RTCPeerConnectionState::Failed => {
                    // the phone triggers an ICE restart; if it gives up it says bye
                    self.shared.update(|u| {
                        u.phone = PhoneState::Connecting;
                        u.notice = Some("Koneksi P2P gagal, mencoba ulang… (pertimbangkan server TURN)".into());
                    });
                }
                _ => {}
            },
            PeerEvent::TrackStarted | PeerEvent::TrackEnded => {}
        }
        Ok(())
    }

    async fn on_command(&mut self, c: Command) -> Result<()> {
        match c {
            Command::NewCode => {
                self.reconnect = true;
                self.shared.update(|u| u.notice = None);
            }
            Command::Disconnect => self.hang_up("host_disconnect").await,
            Command::ApplySettings => {
                if self.chan.is_some() {
                    let control = self.shared.settings.lock().to_control();
                    self.send_secure(&control).await?;
                }
            }
            Command::SetServer(_) | Command::Shutdown => unreachable!("handled by caller"),
        }
        Ok(())
    }

    /// Politely end the current phone session (if any).
    async fn hang_up(&mut self, reason: &str) {
        if self.chan.is_some() {
            let _ = self.send_secure(&Secure::Bye).await;
        }
        if self.guest_present {
            let _ = self.send(&ClientMsg::Kick { reason: reason.into() }).await;
            self.guest_present = false;
        }
        self.teardown().await;
    }

    async fn teardown(&mut self) {
        self.pake = None;
        self.chan = None;
        self.peer_rx = None;
        if let Some(p) = self.peer.take() {
            p.close().await;
        }
        self.video.reset();
        self.shared.update(|u| {
            u.phone = PhoneState::Waiting;
            u.remote = RemoteInfo::default();
        });
    }
}
